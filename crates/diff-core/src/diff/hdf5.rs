//! Bounded parser for HDF5 superblocks and object header metadata.
//!
//! Scope: superblock versions 0-3 (including lookup3 checksum validation for
//! versions 2/3), root/child object headers (version 1 and 2 prefixes),
//! dataspace/datatype metadata, compact links, link-info messages, symbol
//! table message addresses, attributes, bounded object header continuation
//! chunks, bounded chunked dataset storage decoding (v1 B-tree, single chunk,
//! implicit, fixed array and v2 B-tree indexes; shuffle/deflate/fletcher32/
//! snappy/zstd/lz4 filters), old-style symbol-table/group B-tree/local heap
//! traversal, and bounded dense-link fractal heap/v2 B-tree traversal.

use flate2::read::ZlibDecoder;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt::Write as _;
use std::io::Read as _;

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
const MAX_CHUNKS: usize = 1024;
const MAX_CHUNK_ELEMENTS: u64 = 65_536;
const MAX_CHUNK_BYTES: usize = 4 * 1024 * 1024;
const MAX_INDEX_NODES: usize = 1024;
const MAX_INDEX_ENTRIES: usize = 4096;
const MAX_INDEX_DEPTH: usize = 12;
const MAX_INDEX_METADATA_BYTES: usize = 8 * 1024 * 1024;
const MAX_GROUP_BTREE_DEPTH: usize = 8;
const MAX_HEAP_OBJECT_BYTES: usize = 256 * 1024;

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
    dense_links_decoded: bool,
    old_style_group_entries_decoded: bool,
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

#[derive(Clone)]
struct ChunkLayout {
    version: u8,
    address: u64,
    dimensionality: u32,
    chunk_dims: Vec<u64>,
    element_size: u32,
    indexing_type: u8,
    single_nbytes: Option<u64>,
    single_filter_mask: Option<u32>,
    raw_index_metadata: Vec<u8>,
}

enum LayoutStorage {
    Compact(Vec<u8>),
    Contiguous { address: u64, size: u64 },
    Chunked(ChunkLayout),
    None,
}

struct LayoutInfo {
    json: Value,
    storage: LayoutStorage,
}

#[derive(Clone)]
struct FilterSpec {
    id: u16,
    name: String,
    client_data: Vec<u32>,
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
    filter_specs: Option<Vec<FilterSpec>>,
    link_info: Option<Value>,
    symbol_table: Option<Value>,
    links_decode_error: Option<String>,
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
            let chunk_layout = parse_chunk_layout(h5, data, version, &mut object)?;
            Ok(LayoutInfo {
                json: Value::Object(object),
                storage: LayoutStorage::Chunked(chunk_layout),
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

fn parse_chunk_layout(
    h5: &Hdf5<'_>,
    data: &[u8],
    version: u8,
    object: &mut Map<String, Value>,
) -> Result<ChunkLayout, String> {
    object.insert("data_decoded".to_string(), Value::Bool(false));
    if version == 3 {
        let dimensionality = *data
            .get(2)
            .ok_or_else(|| "HDF5: truncated chunked layout".to_string())?
            as usize;
        if dimensionality == 0 || dimensionality > MAX_RANK + 1 {
            return Err(format!(
                "HDF5: chunk dimensionality {dimensionality} exceeds limit {}",
                MAX_RANK + 1
            ));
        }
        let address = h5.offset_at(data, 3)?;
        let mut cursor = 3usize
            .checked_add(h5.offset_size)
            .ok_or_else(|| "HDF5: chunk layout cursor overflow".to_string())?;
        let mut raw_dims = Vec::with_capacity(dimensionality);
        for _ in 0..dimensionality {
            let dim = u64::from(read_u32_le(data, cursor)?);
            cursor = cursor
                .checked_add(4)
                .ok_or_else(|| "HDF5: chunk layout cursor overflow".to_string())?;
            raw_dims.push(dim);
        }
        let remaining = data.get(cursor..).unwrap_or(&[]);
        let hybrid_documented = remaining.len() >= 5 && remaining.iter().any(|byte| *byte != 0);
        let (chunk_dims, element_size, indexing_type, raw_index_metadata) = if hybrid_documented {
            let element_size = read_u32_le(data, cursor)?;
            let index_cursor = cursor
                .checked_add(4)
                .ok_or_else(|| "HDF5: chunk layout cursor overflow".to_string())?;
            let indexing_type = *data
                .get(index_cursor)
                .ok_or_else(|| "HDF5: truncated chunk index type".to_string())?;
            let metadata_start = index_cursor
                .checked_add(1)
                .ok_or_else(|| "HDF5: chunk layout cursor overflow".to_string())?;
            (
                raw_dims.clone(),
                element_size,
                indexing_type,
                data.get(metadata_start..).unwrap_or(&[]).to_vec(),
            )
        } else {
            // Real HDF5 v3 chunked layouts store rank+1 dimensions where the
            // trailing dimension is the dataset element size.
            if raw_dims.len() >= 2 {
                let element = raw_dims.pop().unwrap_or(0);
                let element_size = u32::try_from(element)
                    .map_err(|_| "HDF5: chunk element size exceeds u32".to_string())?;
                (raw_dims, element_size, 0u8, Vec::new())
            } else {
                let element = raw_dims.pop().unwrap_or(0);
                let element_size = u32::try_from(element)
                    .map_err(|_| "HDF5: chunk element size exceeds u32".to_string())?;
                (Vec::new(), element_size, 0u8, Vec::new())
            }
        };
        object.insert(
            "dimensionality".to_string(),
            Value::from(dimensionality as u64),
        );
        object.insert("address".to_string(), h5.address_json(address));
        object.insert(
            "chunk_dimensions".to_string(),
            Value::Array(chunk_dims.iter().map(|dim| Value::from(*dim)).collect()),
        );
        object.insert("element_size".to_string(), Value::from(element_size));
        object.insert("indexing_type".to_string(), Value::from(indexing_type));
        object.insert(
            "indexing_type_name".to_string(),
            Value::String(chunk_index_name(indexing_type).to_string()),
        );
        object.insert(
            "note".to_string(),
            Value::String("chunked dataset storage is decoded within bounds".to_string()),
        );
        if !raw_index_metadata.is_empty() {
            object.insert(
                "index_metadata_bytes".to_string(),
                Value::from(raw_index_metadata.len() as u64),
            );
            let prefix = &raw_index_metadata[..raw_index_metadata.len().min(32)];
            object.insert(
                "index_metadata_hex".to_string(),
                Value::String(hex_lower(prefix)),
            );
        }
        return Ok(ChunkLayout {
            version,
            address,
            dimensionality: dimensionality as u32,
            chunk_dims,
            element_size,
            indexing_type,
            single_nbytes: None,
            single_filter_mask: None,
            raw_index_metadata,
        });
    }
    if version != 4 {
        return Err(format!(
            "HDF5: unsupported chunked layout version {version}"
        ));
    }
    let flags = *data
        .get(2)
        .ok_or_else(|| "HDF5: truncated chunked layout flags".to_string())?;
    let dimensionality = *data
        .get(3)
        .ok_or_else(|| "HDF5: truncated chunked layout dimensionality".to_string())?
        as usize;
    if dimensionality == 0 || dimensionality > MAX_RANK + 1 {
        return Err(format!(
            "HDF5: chunk dimensionality {dimensionality} exceeds limit {}",
            MAX_RANK + 1
        ));
    }
    let encoded_dim_bytes = *data
        .get(4)
        .ok_or_else(|| "HDF5: truncated chunk dimension encoding".to_string())?
        as usize;
    if !(1..=8).contains(&encoded_dim_bytes) {
        return Err(format!(
            "HDF5: invalid chunk dimension byte width {encoded_dim_bytes}"
        ));
    }
    let mut cursor = 5usize;
    let mut raw_dims = Vec::with_capacity(dimensionality);
    for _ in 0..dimensionality {
        let dim = read_uint_le(data, cursor, encoded_dim_bytes)?;
        cursor = cursor
            .checked_add(encoded_dim_bytes)
            .ok_or_else(|| "HDF5: chunk layout cursor overflow".to_string())?;
        raw_dims.push(dim);
    }
    let element_size_raw = raw_dims.pop().unwrap_or(0);
    let element_size = u32::try_from(element_size_raw)
        .map_err(|_| "HDF5: chunk element size exceeds u32".to_string())?;
    let chunk_dims = raw_dims;
    let indexing_type = *data
        .get(cursor)
        .ok_or_else(|| "HDF5: truncated chunk index type".to_string())?;
    cursor = cursor
        .checked_add(1)
        .ok_or_else(|| "HDF5: chunk layout cursor overflow".to_string())?;
    let mut single_nbytes = None;
    let mut single_filter_mask = None;
    let mut max_dblk_page_nelmts_bits = None;
    let mut earray_params = None;
    let mut bt2_params = None;
    match indexing_type {
        0 | 2 => {}
        1 => {
            if flags & 0x02 != 0 {
                let nbytes = h5.length_at(data, cursor)?;
                cursor = cursor
                    .checked_add(h5.length_size)
                    .ok_or_else(|| "HDF5: single chunk metadata overflow".to_string())?;
                let mask = read_u32_le(data, cursor)?;
                cursor = cursor
                    .checked_add(4)
                    .ok_or_else(|| "HDF5: single chunk metadata overflow".to_string())?;
                single_nbytes = Some(nbytes);
                single_filter_mask = Some(mask);
            }
        }
        3 => {
            let bits = *data
                .get(cursor)
                .ok_or_else(|| "HDF5: truncated fixed array layout metadata".to_string())?;
            cursor = cursor
                .checked_add(1)
                .ok_or_else(|| "HDF5: fixed array layout cursor overflow".to_string())?;
            if !(1..=30).contains(&bits) {
                return Err(format!("HDF5: invalid fixed array page bits {bits}"));
            }
            max_dblk_page_nelmts_bits = Some(bits);
        }
        4 => {
            let params = data
                .get(cursor..cursor.saturating_add(5))
                .ok_or_else(|| "HDF5: truncated extensible array layout metadata".to_string())?;
            if params.contains(&0) {
                return Err("HDF5: invalid extensible array layout metadata".to_string());
            }
            let mut array = [0u8; 5];
            array.copy_from_slice(params);
            earray_params = Some(array);
            cursor = cursor
                .checked_add(5)
                .ok_or_else(|| "HDF5: extensible array layout cursor overflow".to_string())?;
        }
        5 => {
            let node_size = read_u32_le(data, cursor)?;
            cursor = cursor
                .checked_add(4)
                .ok_or_else(|| "HDF5: btree v2 layout cursor overflow".to_string())?;
            let split = *data
                .get(cursor)
                .ok_or_else(|| "HDF5: truncated btree v2 layout metadata".to_string())?;
            let merge = *data
                .get(cursor.saturating_add(1))
                .ok_or_else(|| "HDF5: truncated btree v2 layout metadata".to_string())?;
            cursor = cursor
                .checked_add(2)
                .ok_or_else(|| "HDF5: btree v2 layout cursor overflow".to_string())?;
            if node_size == 0 || node_size as usize > MAX_INDEX_METADATA_BYTES {
                return Err(format!("HDF5: invalid btree v2 node size {node_size}"));
            }
            bt2_params = Some((node_size, split, merge));
        }
        _ => {}
    }
    let address = h5.offset_at(data, cursor)?;
    cursor = cursor
        .checked_add(h5.offset_size)
        .ok_or_else(|| "HDF5: chunk layout cursor overflow".to_string())?;
    let raw_index_metadata = data.get(cursor..).unwrap_or(&[]).to_vec();
    object.insert("flags".to_string(), Value::from(flags));
    object.insert(
        "dimensionality".to_string(),
        Value::from(dimensionality as u64),
    );
    object.insert(
        "encoded_dimension_bytes".to_string(),
        Value::from(encoded_dim_bytes as u64),
    );
    object.insert("address".to_string(), h5.address_json(address));
    object.insert(
        "chunk_dimensions".to_string(),
        Value::Array(chunk_dims.iter().map(|dim| Value::from(*dim)).collect()),
    );
    object.insert("element_size".to_string(), Value::from(element_size));
    object.insert("indexing_type".to_string(), Value::from(indexing_type));
    object.insert(
        "indexing_type_name".to_string(),
        Value::String(chunk_index_name(indexing_type).to_string()),
    );
    if let Some(nbytes) = single_nbytes {
        object.insert("single_chunk_nbytes".to_string(), Value::from(nbytes));
    }
    if let Some(mask) = single_filter_mask {
        object.insert("single_chunk_filter_mask".to_string(), Value::from(mask));
    }
    if let Some(bits) = max_dblk_page_nelmts_bits {
        object.insert(
            "fixed_array_max_page_elements_bits".to_string(),
            Value::from(bits),
        );
    }
    if let Some(params) = earray_params {
        object.insert(
            "extensible_array_params".to_string(),
            Value::Array(params.iter().map(|value| Value::from(*value)).collect()),
        );
    }
    if let Some((node_size, split, merge)) = bt2_params {
        object.insert("btree_v2_node_size".to_string(), Value::from(node_size));
        object.insert("btree_v2_split_percent".to_string(), Value::from(split));
        object.insert("btree_v2_merge_percent".to_string(), Value::from(merge));
    }
    object.insert(
        "note".to_string(),
        Value::String("chunked dataset storage is decoded within bounds".to_string()),
    );
    if !raw_index_metadata.is_empty() {
        object.insert(
            "index_metadata_bytes".to_string(),
            Value::from(raw_index_metadata.len() as u64),
        );
        let prefix = &raw_index_metadata[..raw_index_metadata.len().min(32)];
        object.insert(
            "index_metadata_hex".to_string(),
            Value::String(hex_lower(prefix)),
        );
    }
    Ok(ChunkLayout {
        version,
        address,
        dimensionality: dimensionality as u32,
        chunk_dims,
        element_size,
        indexing_type,
        single_nbytes,
        single_filter_mask,
        raw_index_metadata,
    })
}

fn parse_filter_pipeline(data: &[u8]) -> Result<(Value, Vec<FilterSpec>), String> {
    if data.len() < 2 {
        return Err("HDF5: truncated filter pipeline message".to_string());
    }
    let version = data[0];
    let declared_count = data[1] as usize;
    let mut object = Map::new();
    let mut specs = Vec::new();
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
        return Ok((Value::Object(object), specs));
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
        let mut numeric_client = Vec::with_capacity(client_count.min(MAX_FILTER_CLIENT_VALUES));
        for index in 0..client_count.min(MAX_FILTER_CLIENT_VALUES) {
            let value_pos = client_start
                .checked_add(index.saturating_mul(4))
                .ok_or_else(|| "HDF5: filter client offset overflow".to_string())?;
            numeric_client.push(read_u32_le(data, value_pos)?);
        }
        specs.push(FilterSpec {
            id: filter_id,
            name: name.clone(),
            client_data: numeric_client,
        });
        filters.push(json!({
            "id": filter_id,
            "name": name,
            "flags": flags,
            "client_data_count": client_count,
            "client_data": client_data,
        }));
    }
    object.insert("filters".to_string(), Value::Array(filters));
    Ok((Value::Object(object), specs))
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

fn fletcher32_checksum(data: &[u8]) -> u32 {
    let mut sum1 = 0u32;
    let mut sum2 = 0u32;
    let (words, tail) = data.as_chunks::<2>();
    let mut remaining = 0usize;
    for chunk in words {
        sum1 = sum1.wrapping_add((u32::from(chunk[0]) << 8) | u32::from(chunk[1]));
        sum2 = sum2.wrapping_add(sum1);
        remaining += 2;
        if remaining.is_multiple_of(360 * 2) {
            sum1 = (sum1 & 0xffff) + (sum1 >> 16);
            sum2 = (sum2 & 0xffff) + (sum2 >> 16);
        }
    }
    if let Some(byte) = tail.first() {
        sum1 = sum1.wrapping_add(u32::from(*byte) << 8);
        sum2 = sum2.wrapping_add(sum1);
        sum1 = (sum1 & 0xffff) + (sum1 >> 16);
        sum2 = (sum2 & 0xffff) + (sum2 >> 16);
    }
    sum1 = (sum1 & 0xffff) + (sum1 >> 16);
    sum2 = (sum2 & 0xffff) + (sum2 >> 16);
    (sum2 << 16) | sum1
}

#[derive(Debug)]
enum ChunkFilterError {
    Unsupported { id: u16, name: String },
    Failed(String),
}

fn decode_snappy_hdf5_frames(data: &[u8], limit: usize) -> Result<Vec<u8>, String> {
    let mut cursor = 0usize;
    let read_varint = |data: &[u8], cursor: &mut usize| -> Result<u64, String> {
        let mut value = 0u64;
        let mut shift = 0u32;
        for _ in 0..10 {
            let byte = *data
                .get(*cursor)
                .ok_or_else(|| "truncated snappy varint".to_string())?;
            *cursor += 1;
            value |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Ok(value);
            }
            shift += 7;
        }
        Err("oversized snappy varint".to_string())
    };
    let total = read_varint(data, &mut cursor)?;
    let total_usize =
        usize::try_from(total).map_err(|_| "snappy output size overflow".to_string())?;
    if total_usize > limit {
        return Err("snappy output exceeds limit".to_string());
    }
    let block_size = read_varint(data, &mut cursor)?;
    let block_usize =
        usize::try_from(block_size).map_err(|_| "snappy block size overflow".to_string())?;
    if block_usize == 0 || block_usize > limit {
        return Err("invalid snappy block size".to_string());
    }
    let mut output = Vec::with_capacity(total_usize.min(limit));
    let mut decoder = snap::raw::Decoder::new();
    while output.len() < total_usize {
        let size_bytes = data
            .get(cursor..cursor.saturating_add(4))
            .ok_or_else(|| "truncated snappy block header".to_string())?;
        let compressed_size =
            u32::from_le_bytes([size_bytes[0], size_bytes[1], size_bytes[2], size_bytes[3]])
                as usize;
        cursor = cursor
            .checked_add(4)
            .ok_or_else(|| "snappy block cursor overflow".to_string())?;
        let block = data
            .get(cursor..cursor.saturating_add(compressed_size))
            .ok_or_else(|| "truncated snappy block".to_string())?;
        cursor = cursor
            .checked_add(compressed_size)
            .ok_or_else(|| "snappy block cursor overflow".to_string())?;
        let remaining = total_usize.saturating_sub(output.len());
        let expected = remaining.min(block_usize);
        let decompressed = decoder
            .decompress_vec(block)
            .map_err(|error| format!("snappy block decode failed: {error}"))?;
        if decompressed.len() != expected {
            return Err("snappy block length mismatch".to_string());
        }
        if output.len().saturating_add(decompressed.len()) > limit {
            return Err("snappy output exceeds limit".to_string());
        }
        output.extend_from_slice(&decompressed);
    }
    Ok(output)
}

fn decode_lz4_hdf5_filter(data: &[u8], limit: usize) -> Result<Vec<u8>, String> {
    if data.len() < 12 {
        return Err("truncated lz4 header".to_string());
    }
    let orig_size = i64::from_be_bytes([
        data[0], data[1], data[2], data[3], data[4], data[5], data[6], data[7],
    ]);
    let block_size = i32::from_be_bytes([data[8], data[9], data[10], data[11]]);
    if orig_size < 0 || block_size <= 0 {
        return Err("invalid lz4 header sizes".to_string());
    }
    let orig_size = usize::try_from(orig_size).map_err(|_| "lz4 size overflow".to_string())?;
    if orig_size > limit {
        return Err("lz4 output exceeds limit".to_string());
    }
    let block_size =
        usize::try_from(block_size).map_err(|_| "lz4 block size overflow".to_string())?;
    if block_size == 0 || block_size > limit {
        return Err("invalid lz4 block size".to_string());
    }
    let mut cursor = 12usize;
    let mut output = Vec::with_capacity(orig_size);
    while output.len() < orig_size {
        let header = data
            .get(cursor..cursor.saturating_add(4))
            .ok_or_else(|| "truncated lz4 block size".to_string())?;
        let compressed_size =
            u32::from_be_bytes([header[0], header[1], header[2], header[3]]) as usize;
        cursor = cursor
            .checked_add(4)
            .ok_or_else(|| "lz4 cursor overflow".to_string())?;
        if compressed_size > limit || compressed_size > data.len().saturating_sub(cursor) {
            return Err("invalid lz4 compressed block size".to_string());
        }
        let block = data
            .get(cursor..cursor + compressed_size)
            .ok_or_else(|| "truncated lz4 block".to_string())?;
        cursor += compressed_size;
        let expected = block_size.min(orig_size.saturating_sub(output.len()));
        let decoded = if compressed_size == expected {
            block.to_vec()
        } else {
            lz4_flex::block::decompress(block, expected)
                .map_err(|error| format!("lz4 block decode failed: {error}"))?
        };
        if decoded.len() != expected {
            return Err("lz4 block length mismatch".to_string());
        }
        output.extend_from_slice(&decoded);
    }
    if cursor != data.len() {
        return Err("trailing lz4 filter data".to_string());
    }
    Ok(output)
}

fn apply_filter_pipeline(
    specs: &[FilterSpec],
    filter_mask: u32,
    mut data: Vec<u8>,
    element_size: usize,
    expected_bytes: usize,
) -> Result<Vec<u8>, ChunkFilterError> {
    let decompress_limit = if expected_bytes > 0 {
        expected_bytes.min(MAX_CHUNK_BYTES)
    } else {
        MAX_CHUNK_BYTES
    };
    let intermediate_limit = MAX_CHUNK_BYTES;
    for (index, spec) in specs.iter().enumerate().rev() {
        if spec.id == 0 {
            continue;
        }
        if index < 32 && filter_mask & (1u32 << index) != 0 {
            continue;
        }
        data = match spec.id {
            1 => {
                let mut decoder = ZlibDecoder::new(data.as_slice());
                let mut output = Vec::new();
                let mut limited = (&mut decoder).take((decompress_limit as u64).saturating_add(1));
                limited.read_to_end(&mut output).map_err(|error| {
                    ChunkFilterError::Failed(format!("deflate failed: {error}"))
                })?;
                if output.len() > decompress_limit {
                    return Err(ChunkFilterError::Failed(
                        "deflate output exceeds limit".to_string(),
                    ));
                }
                output
            }
            2 => {
                let shuffle_size = spec
                    .client_data
                    .first()
                    .map(|value| *value as usize)
                    .filter(|value| *value > 0)
                    .unwrap_or(element_size);
                if shuffle_size == 0 || !data.len().is_multiple_of(shuffle_size) {
                    return Err(ChunkFilterError::Failed(
                        "shuffle data length is not divisible by element size".to_string(),
                    ));
                }
                let elements = data.len() / shuffle_size;
                let mut output = vec![0u8; data.len()];
                for byte_index in 0..shuffle_size {
                    for element_index in 0..elements {
                        let source = byte_index
                            .checked_mul(elements)
                            .and_then(|base| base.checked_add(element_index))
                            .ok_or_else(|| {
                                ChunkFilterError::Failed("shuffle index overflow".to_string())
                            })?;
                        let target = element_index
                            .checked_mul(shuffle_size)
                            .and_then(|base| base.checked_add(byte_index))
                            .ok_or_else(|| {
                                ChunkFilterError::Failed("shuffle index overflow".to_string())
                            })?;
                        let value = *data.get(source).ok_or_else(|| {
                            ChunkFilterError::Failed("shuffle source out of bounds".to_string())
                        })?;
                        if let Some(slot) = output.get_mut(target) {
                            *slot = value;
                        }
                    }
                }
                output
            }
            3 => {
                if data.len() < 4 {
                    return Err(ChunkFilterError::Failed(
                        "fletcher32 buffer is too short".to_string(),
                    ));
                }
                let split = data.len() - 4;
                let stored = u32::from_le_bytes([
                    data[split],
                    data[split + 1],
                    data[split + 2],
                    data[split + 3],
                ]);
                let computed = fletcher32_checksum(&data[..split]);
                if stored != computed && stored.swap_bytes() != computed {
                    return Err(ChunkFilterError::Failed(
                        "fletcher32 checksum mismatch".to_string(),
                    ));
                }
                data.truncate(split);
                data
            }
            32003 => {
                let mut decoder = snap::raw::Decoder::new();
                match decoder.decompress_vec(&data) {
                    Ok(output) if output.len() <= decompress_limit => output,
                    _ => decode_snappy_hdf5_frames(&data, decompress_limit).map_err(|error| {
                        ChunkFilterError::Failed(format!("snappy decode failed: {error}"))
                    })?,
                }
            }
            32004 => {
                decode_lz4_hdf5_filter(&data, decompress_limit).map_err(ChunkFilterError::Failed)?
            }
            32015 => {
                let mut decoder =
                    zstd::stream::read::Decoder::new(data.as_slice()).map_err(|error| {
                        ChunkFilterError::Failed(format!("zstd init failed: {error}"))
                    })?;
                let mut output = Vec::new();
                let mut limited = (&mut decoder).take((decompress_limit as u64).saturating_add(1));
                limited
                    .read_to_end(&mut output)
                    .map_err(|error| ChunkFilterError::Failed(format!("zstd failed: {error}")))?;
                if output.len() > decompress_limit {
                    return Err(ChunkFilterError::Failed(
                        "zstd output exceeds limit".to_string(),
                    ));
                }
                output
            }
            other => {
                return Err(ChunkFilterError::Unsupported {
                    id: other,
                    name: spec.name.clone(),
                });
            }
        };
        if data.len() > intermediate_limit {
            return Err(ChunkFilterError::Failed(
                "filter output exceeds chunk limit".to_string(),
            ));
        }
    }
    Ok(data)
}

#[derive(Clone)]
struct ChunkEntry {
    scaled: Vec<u64>,
    address: u64,
    nbytes: u64,
    filter_mask: u32,
}

struct ChunkIndexResult {
    entries: Vec<ChunkEntry>,
    truncated: bool,
    unsupported: Option<String>,
}

fn linear_to_scaled(mut index: u64, grid_dims: &[u64]) -> Vec<u64> {
    let mut scaled = vec![0u64; grid_dims.len()];
    for position in (0..grid_dims.len()).rev() {
        let dim = grid_dims[position];
        if dim > 0 {
            scaled[position] = index % dim;
            index /= dim;
        }
    }
    scaled
}

fn v2_bytes_needed(value: u64) -> u8 {
    let mut bytes = 1u8;
    let mut remaining = value;
    while remaining > 0xff {
        remaining >>= 8;
        bytes = bytes.saturating_add(1);
    }
    bytes
}

fn compute_v2_capacities(
    node_size: u32,
    rrec_size: usize,
    depth: u16,
    offset_size: usize,
) -> Result<(u8, Vec<u8>, Vec<u64>), String> {
    let depth_usize = usize::from(depth);
    if depth_usize > MAX_INDEX_DEPTH || rrec_size == 0 {
        return Err("HDF5: invalid v2 B-tree depth or record size".to_string());
    }
    let node_size_usize = usize::try_from(node_size)
        .map_err(|_| "HDF5: v2 B-tree node size exceeds address space".to_string())?;
    if node_size_usize <= 10 {
        return Err("HDF5: v2 B-tree node size is too small".to_string());
    }
    let leaf_prefix = 10usize;
    let max_nrec_leaf = ((node_size_usize - leaf_prefix) / rrec_size) as u64;
    if max_nrec_leaf == 0 {
        return Err("HDF5: v2 B-tree node cannot hold a record".to_string());
    }
    for candidate in 1..=8u8 {
        let mut max_nrec = vec![0u64; depth_usize + 1];
        let mut cum_max = vec![0u64; depth_usize + 1];
        let mut cum_size = vec![0u8; depth_usize + 1];
        max_nrec[0] = max_nrec_leaf;
        cum_max[0] = max_nrec_leaf;
        cum_size[0] = 0;
        let mut valid = true;
        for level in 1..=depth_usize {
            let pointer_size = offset_size
                .checked_add(candidate as usize)
                .and_then(|value| {
                    if level > 1 {
                        value.checked_add(cum_size[level - 1] as usize)
                    } else {
                        Some(value)
                    }
                })
                .ok_or_else(|| "HDF5: v2 B-tree pointer size overflow".to_string())?;
            let prefix_and_pointer = leaf_prefix
                .checked_add(pointer_size)
                .ok_or_else(|| "HDF5: v2 B-tree node size overflow".to_string())?;
            if node_size_usize <= prefix_and_pointer {
                valid = false;
                break;
            }
            let per_record = rrec_size
                .checked_add(pointer_size)
                .ok_or_else(|| "HDF5: v2 B-tree record size overflow".to_string())?;
            let max = ((node_size_usize - prefix_and_pointer) / per_record) as u64;
            if max == 0 {
                valid = false;
                break;
            }
            max_nrec[level] = max;
            let capacity = max
                .checked_add(1)
                .and_then(|children| children.checked_mul(cum_max[level - 1]))
                .and_then(|value| value.checked_add(max))
                .unwrap_or(u64::MAX);
            cum_max[level] = capacity;
            cum_size[level] = v2_bytes_needed(capacity);
        }
        if !valid {
            continue;
        }
        let max_over = max_nrec.iter().copied().max().unwrap_or(0);
        if v2_bytes_needed(max_over) == candidate {
            return Ok((candidate, cum_size, max_nrec));
        }
    }
    // Fall back to a conservative width for malformed or unusual headers.
    let mut cum_size = vec![0u8; depth_usize + 1];
    let mut max_nrec = vec![max_nrec_leaf; depth_usize + 1];
    for level in 1..=depth_usize {
        let pointer_size = offset_size
            + 8
            + if level > 1 {
                cum_size[level - 1] as usize
            } else {
                0
            };
        if node_size_usize <= leaf_prefix + pointer_size {
            break;
        }
        let per_record = rrec_size + pointer_size;
        let max = ((node_size_usize - leaf_prefix - pointer_size) / per_record) as u64;
        max_nrec[level] = max;
        let capacity = max
            .checked_add(1)
            .and_then(|children| children.checked_mul(cum_size[level - 1] as u64))
            .and_then(|value| value.checked_add(max))
            .unwrap_or(u64::MAX);
        cum_size[level] = v2_bytes_needed(capacity);
    }
    Ok((8, cum_size, max_nrec))
}

struct V2BtreeHeader {
    type_id: u8,
    rrec_size: usize,
    depth: u16,
    root_addr: u64,
    root_nrec: u16,
    max_nrec_size: u8,
    cum_max_nrec_size: Vec<u8>,
    max_nrec: Vec<u64>,
}

fn parse_v2_btree_header(h5: &Hdf5<'_>, address: u64) -> Result<V2BtreeHeader, String> {
    if h5.is_undefined(address) {
        return Err("HDF5: v2 B-tree address is undefined".to_string());
    }
    let total = 22usize
        .checked_add(h5.offset_size)
        .and_then(|value| value.checked_add(h5.length_size))
        .ok_or_else(|| "HDF5: v2 B-tree header size overflow".to_string())?;
    let (position, length) = h5.to_position_allow_end(address, total as u64)?;
    let header = h5
        .data
        .get(position..position + length)
        .ok_or_else(|| "HDF5: truncated v2 B-tree header".to_string())?;
    if header.get(0..4) != Some(b"BTHD".as_slice()) {
        return Err("HDF5: invalid v2 B-tree header signature".to_string());
    }
    if header.get(4) != Some(&0) {
        return Err("HDF5: unsupported v2 B-tree header version".to_string());
    }
    let type_id = *header
        .get(5)
        .ok_or_else(|| "HDF5: truncated v2 B-tree type".to_string())?;
    let node_size = read_u32_le(header, 6)?;
    let rrec_size = read_u16_le(header, 10)? as usize;
    let depth = read_u16_le(header, 12)?;
    if rrec_size == 0 {
        return Err("HDF5: v2 B-tree record size is zero".to_string());
    }
    let root_pos = 16usize;
    let root_addr = h5.offset_at(header, root_pos)?;
    let root_nrec = read_u16_le(header, root_pos + h5.offset_size)?;
    let all_pos = root_pos
        .checked_add(h5.offset_size)
        .and_then(|value| value.checked_add(2))
        .ok_or_else(|| "HDF5: v2 B-tree header cursor overflow".to_string())?;
    let root_all_nrec = h5.length_at(header, all_pos)?;
    let checksum_pos = all_pos
        .checked_add(h5.length_size)
        .ok_or_else(|| "HDF5: v2 B-tree header cursor overflow".to_string())?;
    let stored = read_u32_le(header, checksum_pos)?;
    let computed = checksum_lookup3(&header[..checksum_pos], 0);
    if stored != computed {
        return Err("HDF5: v2 B-tree header checksum mismatch".to_string());
    }
    let (max_nrec_size, cum_max_nrec_size, max_nrec) =
        compute_v2_capacities(node_size, rrec_size, depth, h5.offset_size)?;
    let depth_usize = usize::from(depth);
    if !h5.is_undefined(root_addr) {
        if usize::from(root_nrec) > max_nrec[depth_usize] as usize {
            return Err("HDF5: v2 B-tree root record count exceeds capacity".to_string());
        }
        if depth == 0 {
            if root_all_nrec != u64::from(root_nrec) {
                return Err("HDF5: v2 B-tree root leaf count mismatch".to_string());
            }
        } else if root_all_nrec < u64::from(root_nrec) {
            return Err("HDF5: v2 B-tree root total count mismatch".to_string());
        }
    } else if root_nrec != 0 || root_all_nrec != 0 {
        return Err("HDF5: empty v2 B-tree has non-zero record count".to_string());
    }
    Ok(V2BtreeHeader {
        type_id,
        rrec_size,
        depth,
        root_addr,
        root_nrec,
        max_nrec_size,
        cum_max_nrec_size,
        max_nrec,
    })
}

struct V2TraverseState {
    visited: BTreeSet<u64>,
    nodes: usize,
    records: Vec<Vec<u8>>,
    truncated: bool,
    max_records: usize,
}

fn walk_v2_btree_node(
    h5: &Hdf5<'_>,
    header: &V2BtreeHeader,
    address: u64,
    depth: u16,
    nrec: u16,
    state: &mut V2TraverseState,
) -> Result<(), String> {
    if h5.is_undefined(address) {
        return Err("HDF5: v2 B-tree child address is undefined".to_string());
    }
    state.nodes = state.nodes.saturating_add(1);
    if state.nodes > MAX_INDEX_NODES {
        state.truncated = true;
        return Ok(());
    }
    if !state.visited.insert(address) {
        return Err("HDF5: v2 B-tree cycle detected".to_string());
    }
    let depth_usize = usize::from(depth);
    if depth_usize > header.max_nrec.len().saturating_sub(1) {
        return Err("HDF5: v2 B-tree depth exceeds header depth".to_string());
    }
    if usize::from(nrec) > header.max_nrec[depth_usize] as usize
        || usize::from(nrec) > MAX_INDEX_ENTRIES
    {
        return Err("HDF5: v2 B-tree node record count exceeds capacity".to_string());
    }
    let nrec_count = usize::from(nrec);
    if depth == 0 {
        let body = nrec_count
            .checked_mul(header.rrec_size)
            .and_then(|value| value.checked_add(10))
            .ok_or_else(|| "HDF5: v2 B-tree leaf size overflow".to_string())?;
        if body > MAX_INDEX_METADATA_BYTES {
            return Err("HDF5: v2 B-tree leaf exceeds limit".to_string());
        }
        let (position, length) = h5.to_position_allow_end(address, body as u64)?;
        let node = h5
            .data
            .get(position..position + length)
            .ok_or_else(|| "HDF5: truncated v2 B-tree leaf".to_string())?;
        if node.get(0..4) != Some(b"BTLF".as_slice()) {
            return Err("HDF5: invalid v2 B-tree leaf signature".to_string());
        }
        if node.get(4) != Some(&0) || node.get(5) != Some(&header.type_id) {
            return Err("HDF5: invalid v2 B-tree leaf version or type".to_string());
        }
        let checksum_pos = body - 4;
        let stored = read_u32_le(node, checksum_pos)?;
        let computed = checksum_lookup3(&node[..checksum_pos], 0);
        if stored != computed {
            return Err("HDF5: v2 B-tree leaf checksum mismatch".to_string());
        }
        for index in 0..nrec_count {
            let start = 6 + index * header.rrec_size;
            let end = start + header.rrec_size;
            if state.records.len() >= state.max_records {
                state.truncated = true;
                break;
            }
            let record = node
                .get(start..end)
                .ok_or_else(|| "HDF5: truncated v2 B-tree leaf record".to_string())?;
            state.records.push(record.to_vec());
        }
        return Ok(());
    }
    let pointer_size = h5
        .offset_size
        .checked_add(header.max_nrec_size as usize)
        .and_then(|value| {
            if depth > 1 {
                value.checked_add(header.cum_max_nrec_size[depth_usize - 1] as usize)
            } else {
                Some(value)
            }
        })
        .ok_or_else(|| "HDF5: v2 B-tree pointer size overflow".to_string())?;
    let records_size = nrec_count
        .checked_mul(header.rrec_size)
        .ok_or_else(|| "HDF5: v2 B-tree internal size overflow".to_string())?;
    let pointers_size = nrec_count
        .checked_add(1)
        .and_then(|count| count.checked_mul(pointer_size))
        .ok_or_else(|| "HDF5: v2 B-tree internal size overflow".to_string())?;
    let body = 6usize
        .checked_add(records_size)
        .and_then(|value| value.checked_add(pointers_size))
        .and_then(|value| value.checked_add(4))
        .ok_or_else(|| "HDF5: v2 B-tree internal size overflow".to_string())?;
    if body > MAX_INDEX_METADATA_BYTES {
        return Err("HDF5: v2 B-tree internal node exceeds limit".to_string());
    }
    let (position, length) = h5.to_position_allow_end(address, body as u64)?;
    let node = h5
        .data
        .get(position..position + length)
        .ok_or_else(|| "HDF5: truncated v2 B-tree internal node".to_string())?;
    if node.get(0..4) != Some(b"BTIN".as_slice()) {
        return Err("HDF5: invalid v2 B-tree internal signature".to_string());
    }
    if node.get(4) != Some(&0) || node.get(5) != Some(&header.type_id) {
        return Err("HDF5: invalid v2 B-tree internal version or type".to_string());
    }
    let checksum_pos = body - 4;
    let stored = read_u32_le(node, checksum_pos)?;
    let computed = checksum_lookup3(&node[..checksum_pos], 0);
    if stored != computed {
        return Err("HDF5: v2 B-tree internal checksum mismatch".to_string());
    }
    let pointers_start = 6 + records_size;
    let mut children = Vec::with_capacity(nrec_count + 1);
    for index in 0..=nrec_count {
        let base = pointers_start + index * pointer_size;
        let child_addr = h5.offset_at(node, base)?;
        let child_nrec = read_uint_le(node, base + h5.offset_size, header.max_nrec_size as usize)?;
        if child_nrec > header.max_nrec[depth_usize - 1] {
            return Err("HDF5: v2 B-tree child record count exceeds capacity".to_string());
        }
        children.push((child_addr, child_nrec as u16));
    }
    for (index, &(child_addr, child_nrec)) in children.iter().enumerate().take(nrec_count) {
        walk_v2_btree_node(h5, header, child_addr, depth - 1, child_nrec, state)?;
        let record_start = 6 + index * header.rrec_size;
        let record_end = record_start + header.rrec_size;
        if state.records.len() >= state.max_records {
            state.truncated = true;
        } else if let Some(record) = node.get(record_start..record_end) {
            state.records.push(record.to_vec());
        }
    }
    let (last_addr, last_nrec) = children[nrec_count];
    walk_v2_btree_node(h5, header, last_addr, depth - 1, last_nrec, state)?;
    Ok(())
}

fn collect_v2_btree_records(
    h5: &Hdf5<'_>,
    address: u64,
    allowed_types: &[u8],
    max_records: usize,
) -> Result<(V2BtreeHeader, Vec<Vec<u8>>, bool), String> {
    let header = parse_v2_btree_header(h5, address)?;
    if !allowed_types.contains(&header.type_id) {
        return Err(format!(
            "HDF5: unexpected v2 B-tree type {}",
            header.type_id
        ));
    }
    if h5.is_undefined(header.root_addr) {
        return Ok((header, Vec::new(), false));
    }
    let mut state = V2TraverseState {
        visited: BTreeSet::new(),
        nodes: 0,
        records: Vec::new(),
        truncated: false,
        max_records,
    };
    let root_addr = header.root_addr;
    let depth = header.depth;
    let nrec = header.root_nrec;
    walk_v2_btree_node(h5, &header, root_addr, depth, nrec, &mut state)?;
    let records = std::mem::take(&mut state.records);
    Ok((header, records, state.truncated))
}

struct ChunkGridContext {
    chunk_dims: Vec<u64>,
    rank: usize,
    grid_dims: Vec<u64>,
    grid_count: u64,
    chunk_bytes: u64,
}

fn parse_chunk_scaled(offsets: &[u64], grid: &ChunkGridContext) -> Result<Vec<u64>, String> {
    let mut scaled = Vec::with_capacity(grid.rank);
    for dim_index in 0..grid.rank {
        let chunk_dim = *grid
            .chunk_dims
            .get(dim_index)
            .ok_or_else(|| "HDF5: missing chunk dimension".to_string())?;
        let raw_offset = *offsets
            .get(dim_index)
            .ok_or_else(|| "HDF5: missing chunk offset".to_string())?;
        let scaled_value = if chunk_dim > 0 && raw_offset % chunk_dim == 0 {
            raw_offset / chunk_dim
        } else {
            raw_offset
        };
        let grid_dim = *grid
            .grid_dims
            .get(dim_index)
            .ok_or_else(|| "HDF5: missing grid dimension".to_string())?;
        if scaled_value >= grid_dim {
            return Err("HDF5: chunk offset is outside the dataset extent".to_string());
        }
        scaled.push(scaled_value);
    }
    Ok(scaled)
}

struct V1ChunkWalkState<'a> {
    grid: &'a ChunkGridContext,
    visited: BTreeSet<u64>,
    nodes: usize,
    entries: Vec<ChunkEntry>,
    truncated: bool,
}

fn walk_v1_chunk_btree(
    h5: &Hdf5<'_>,
    address: u64,
    key_size: usize,
    ndims_key: usize,
    depth: usize,
    state: &mut V1ChunkWalkState<'_>,
) -> Result<(), String> {
    if h5.is_undefined(address) {
        return Err("HDF5: chunk B-tree child address is undefined".to_string());
    }
    if depth > MAX_INDEX_DEPTH {
        return Err("HDF5: chunk B-tree depth exceeds limit".to_string());
    }
    state.nodes = state.nodes.saturating_add(1);
    if state.nodes > MAX_INDEX_NODES {
        state.truncated = true;
        return Ok(());
    }
    if !state.visited.insert(address) {
        return Err("HDF5: chunk B-tree cycle detected".to_string());
    }
    let position = h5.to_position(address)?;
    let header_len = 8usize
        .checked_add(h5.offset_size.saturating_mul(2))
        .ok_or_else(|| "HDF5: chunk B-tree header size overflow".to_string())?;
    if position
        .checked_add(header_len)
        .is_none_or(|end| end > h5.data.len())
    {
        return Err("HDF5: truncated chunk B-tree node".to_string());
    }
    if h5.data.get(position..position + 4) != Some(b"TREE".as_slice()) {
        return Err("HDF5: invalid chunk B-tree signature".to_string());
    }
    let node_type = *h5
        .data
        .get(position + 4)
        .ok_or_else(|| "HDF5: truncated chunk B-tree type".to_string())?;
    if node_type != 1 {
        return Err(format!(
            "HDF5: unexpected chunk B-tree node type {node_type}"
        ));
    }
    let level = *h5
        .data
        .get(position + 5)
        .ok_or_else(|| "HDF5: truncated chunk B-tree level".to_string())?;
    let entries_used = read_u16_le(h5.data, position + 6)? as usize;
    if entries_used > MAX_INDEX_ENTRIES {
        return Err("HDF5: chunk B-tree entry count exceeds limit".to_string());
    }
    let cursor = position + header_len;
    let per_entry = key_size
        .checked_add(h5.offset_size)
        .ok_or_else(|| "HDF5: chunk B-tree entry size overflow".to_string())?;
    let entries_bytes = entries_used
        .checked_mul(per_entry)
        .and_then(|value| value.checked_add(key_size))
        .ok_or_else(|| "HDF5: chunk B-tree node size overflow".to_string())?;
    let node_end = cursor
        .checked_add(entries_bytes)
        .ok_or_else(|| "HDF5: chunk B-tree node size overflow".to_string())?;
    if node_end > h5.data.len() {
        return Err("HDF5: truncated chunk B-tree entries".to_string());
    }
    if level == 0 {
        for index in 0..entries_used {
            let key_pos = cursor + index * per_entry;
            let child_pos = key_pos + key_size;
            let child_addr = h5.offset_at(h5.data, child_pos)?;
            let nbytes = u64::from(read_u32_le(h5.data, key_pos)?);
            let filter_mask = read_u32_le(h5.data, key_pos + 4)?;
            if nbytes == 0 || h5.is_undefined(child_addr) {
                continue;
            }
            let mut offsets = Vec::with_capacity(ndims_key);
            for dim_index in 0..ndims_key {
                offsets.push(read_u64_le(h5.data, key_pos + 8 + dim_index * 8)?);
            }
            let scaled = parse_chunk_scaled(&offsets, state.grid)?;
            if state.entries.len() >= MAX_CHUNKS {
                state.truncated = true;
                break;
            }
            state.entries.push(ChunkEntry {
                scaled,
                address: child_addr,
                nbytes,
                filter_mask,
            });
        }
    } else {
        for index in 0..entries_used {
            let child_pos = cursor + index * per_entry + key_size;
            let child_addr = h5.offset_at(h5.data, child_pos)?;
            if h5.is_undefined(child_addr) {
                continue;
            }
            walk_v1_chunk_btree(h5, child_addr, key_size, ndims_key, depth + 1, state)?;
            if state.truncated && state.entries.len() >= MAX_CHUNKS {
                break;
            }
        }
    }
    Ok(())
}

fn parse_v1_chunk_index(
    h5: &Hdf5<'_>,
    layout: &ChunkLayout,
    grid: &ChunkGridContext,
) -> Result<ChunkIndexResult, String> {
    if h5.is_undefined(layout.address) {
        return Ok(ChunkIndexResult {
            entries: Vec::new(),
            truncated: false,
            unsupported: None,
        });
    }
    let ndims_key = (layout.dimensionality as usize).max(grid.rank);
    let key_size = 8usize
        .checked_add(ndims_key.saturating_mul(8))
        .ok_or_else(|| "HDF5: chunk B-tree key size overflow".to_string())?;
    let mut state = V1ChunkWalkState {
        grid,
        visited: BTreeSet::new(),
        nodes: 0,
        entries: Vec::new(),
        truncated: false,
    };
    walk_v1_chunk_btree(h5, layout.address, key_size, ndims_key, 0, &mut state)?;
    Ok(ChunkIndexResult {
        entries: state.entries,
        truncated: state.truncated,
        unsupported: None,
    })
}

fn parse_fixed_array_chunk_index(
    h5: &Hdf5<'_>,
    layout: &ChunkLayout,
    grid: &ChunkGridContext,
) -> Result<ChunkIndexResult, String> {
    if h5.is_undefined(layout.address) {
        return Ok(ChunkIndexResult {
            entries: Vec::new(),
            truncated: false,
            unsupported: None,
        });
    }
    let header_size = 12usize
        .checked_add(h5.length_size)
        .and_then(|value| value.checked_add(h5.offset_size))
        .ok_or_else(|| "HDF5: fixed array header size overflow".to_string())?;
    let (position, length) = h5.to_position_allow_end(layout.address, header_size as u64)?;
    let header = h5
        .data
        .get(position..position + length)
        .ok_or_else(|| "HDF5: truncated fixed array header".to_string())?;
    if header.get(0..4) != Some(b"FAHD".as_slice()) {
        return Err("HDF5: invalid fixed array header signature".to_string());
    }
    if header.get(4) != Some(&0) {
        return Err("HDF5: unsupported fixed array header version".to_string());
    }
    let class_id = *header
        .get(5)
        .ok_or_else(|| "HDF5: truncated fixed array class".to_string())?;
    if class_id > 1 {
        return Ok(ChunkIndexResult {
            entries: Vec::new(),
            truncated: false,
            unsupported: Some(format!("fixed_array_class_{class_id}")),
        });
    }
    let raw_elem_size = *header
        .get(6)
        .ok_or_else(|| "HDF5: truncated fixed array element size".to_string())?
        as usize;
    let page_bits = *header
        .get(7)
        .ok_or_else(|| "HDF5: truncated fixed array page bits".to_string())?;
    if !(1..=30).contains(&page_bits) {
        return Err("HDF5: invalid fixed array page bits".to_string());
    }
    let nelmts = h5.length_at(header, 8)?;
    let dblk_addr = h5.offset_at(header, 8 + h5.length_size)?;
    let checksum_pos = header_size - 4;
    let stored = read_u32_le(header, checksum_pos)?;
    let computed = checksum_lookup3(&header[..checksum_pos], 0);
    if stored != computed {
        return Err("HDF5: fixed array header checksum mismatch".to_string());
    }
    if dblk_addr == h5.undefined_address() {
        return Ok(ChunkIndexResult {
            entries: Vec::new(),
            truncated: false,
            unsupported: None,
        });
    }
    let max_element_bytes = usize::try_from(nelmts)
        .map_err(|_| "HDF5: fixed array element count exceeds address space".to_string())?
        .checked_mul(raw_elem_size)
        .ok_or_else(|| "HDF5: fixed array data size overflow".to_string())?;
    if max_element_bytes > MAX_INDEX_METADATA_BYTES {
        return Err("HDF5: fixed array data exceeds limit".to_string());
    }
    if raw_elem_size < h5.offset_size {
        return Err("HDF5: fixed array element size is too small".to_string());
    }
    if class_id == 1 && raw_elem_size < h5.offset_size + 4 {
        return Err("HDF5: filtered fixed array element size is too small".to_string());
    }
    let page_nelmts = 1u64 << page_bits;
    let npages = if nelmts > page_nelmts {
        nelmts
            .checked_add(page_nelmts - 1)
            .ok_or_else(|| "HDF5: fixed array page count overflow".to_string())?
            / page_nelmts
    } else {
        0
    };
    let page_init_size = if npages > 0 {
        usize::try_from(
            npages
                .checked_add(7)
                .ok_or_else(|| "HDF5: fixed array page bitmask overflow".to_string())?
                / 8,
        )
        .map_err(|_| "HDF5: fixed array page bitmask exceeds address space".to_string())?
    } else {
        0
    };
    let total_elements = usize::try_from(nelmts)
        .map_err(|_| "HDF5: fixed array element count exceeds address space".to_string())?;
    let element_total = if nelmts > grid.grid_count {
        usize::try_from(grid.grid_count).unwrap_or(usize::MAX)
    } else {
        total_elements
    };
    let truncated_count = nelmts > grid.grid_count;
    let mut entries = Vec::new();
    let mut truncated = truncated_count;
    if npages == 0 {
        let data_start = 6usize
            .checked_add(h5.offset_size)
            .ok_or_else(|| "HDF5: fixed array data offset overflow".to_string())?;
        let block_size = data_start
            .checked_add(max_element_bytes)
            .and_then(|value| value.checked_add(4))
            .ok_or_else(|| "HDF5: fixed array data block size overflow".to_string())?;
        let (pos, len) = h5.to_position_allow_end(dblk_addr, block_size as u64)?;
        let block = h5
            .data
            .get(pos..pos + len)
            .ok_or_else(|| "HDF5: truncated fixed array data block".to_string())?;
        if block.get(0..4) != Some(b"FADB".as_slice()) {
            return Err("HDF5: invalid fixed array data block signature".to_string());
        }
        if block.get(4) != Some(&0) || block.get(5) != Some(&class_id) {
            return Err("HDF5: invalid fixed array data block version or class".to_string());
        }
        let owner = h5.offset_at(block, 6)?;
        if owner != layout.address {
            return Err("HDF5: fixed array data block owner mismatch".to_string());
        }
        let checksum_pos = block_size - 4;
        let stored = read_u32_le(block, checksum_pos)?;
        let computed = checksum_lookup3(&block[..checksum_pos], 0);
        if stored != computed {
            return Err("HDF5: fixed array data block checksum mismatch".to_string());
        }
        for index in 0..element_total {
            if entries.len() >= MAX_CHUNKS {
                truncated = true;
                break;
            }
            let elem_start = data_start
                .checked_add(index.saturating_mul(raw_elem_size))
                .ok_or_else(|| "HDF5: fixed array element offset overflow".to_string())?;
            let (address, nbytes, filter_mask) = if class_id == 0 {
                let address = h5.offset_at(block, elem_start)?;
                (address, grid.chunk_bytes, 0u32)
            } else {
                let address = h5.offset_at(block, elem_start)?;
                let nbytes_len = raw_elem_size - h5.offset_size - 4;
                let nbytes = read_uint_le(block, elem_start + h5.offset_size, nbytes_len)?;
                let mask = read_u32_le(block, elem_start + raw_elem_size - 4)?;
                (address, nbytes, mask)
            };
            if h5.is_undefined(address) || nbytes == 0 {
                continue;
            }
            if nbytes as usize > MAX_CHUNK_BYTES.saturating_mul(2) {
                truncated = true;
                continue;
            }
            entries.push(ChunkEntry {
                scaled: linear_to_scaled(index as u64, &grid.grid_dims),
                address,
                nbytes,
                filter_mask,
            });
        }
    } else {
        let prefix_size = 10usize
            .checked_add(h5.offset_size)
            .and_then(|value| value.checked_add(page_init_size))
            .ok_or_else(|| "HDF5: fixed array prefix size overflow".to_string())?;
        let block_size = prefix_size
            .checked_add(max_element_bytes)
            .and_then(|value| {
                value.checked_add(
                    usize::try_from(npages)
                        .unwrap_or(usize::MAX)
                        .saturating_mul(4),
                )
            })
            .ok_or_else(|| "HDF5: fixed array data block size overflow".to_string())?;
        if block_size > MAX_INDEX_METADATA_BYTES {
            return Err("HDF5: paged fixed array data block exceeds limit".to_string());
        }
        let (pos, len) = h5.to_position_allow_end(dblk_addr, block_size as u64)?;
        let block = h5
            .data
            .get(pos..pos + len)
            .ok_or_else(|| "HDF5: truncated paged fixed array data block".to_string())?;
        if block.get(0..4) != Some(b"FADB".as_slice()) {
            return Err("HDF5: invalid fixed array data block signature".to_string());
        }
        if block.get(4) != Some(&0) || block.get(5) != Some(&class_id) {
            return Err("HDF5: invalid fixed array data block version or class".to_string());
        }
        let owner = h5.offset_at(block, 6)?;
        if owner != layout.address {
            return Err("HDF5: fixed array data block owner mismatch".to_string());
        }
        let prefix_checksum_pos = prefix_size - 4;
        let stored = read_u32_le(block, prefix_checksum_pos)?;
        let computed = checksum_lookup3(&block[..prefix_checksum_pos], 0);
        if stored != computed {
            return Err("HDF5: fixed array data block prefix checksum mismatch".to_string());
        }
        let page_nelmts_usize = usize::try_from(page_nelmts)
            .map_err(|_| "HDF5: fixed array page size exceeds address space".to_string())?;
        let mut page_cursor = prefix_size;
        for page in 0..usize::try_from(npages).unwrap_or(usize::MAX) {
            let first_index = page
                .checked_mul(page_nelmts_usize)
                .ok_or_else(|| "HDF5: fixed array page index overflow".to_string())?;
            if first_index >= total_elements {
                break;
            }
            let page_elems = page_nelmts_usize.min(total_elements - first_index);
            let page_bytes = page_elems
                .checked_mul(raw_elem_size)
                .ok_or_else(|| "HDF5: fixed array page size overflow".to_string())?;
            let page_end = page_cursor
                .checked_add(page_bytes)
                .ok_or_else(|| "HDF5: fixed array page offset overflow".to_string())?;
            let checksum_end = page_end
                .checked_add(4)
                .ok_or_else(|| "HDF5: fixed array page checksum overflow".to_string())?;
            if checksum_end > block.len() {
                return Err("HDF5: truncated fixed array page".to_string());
            }
            let stored = read_u32_le(block, page_end)?;
            let computed = checksum_lookup3(&block[page_cursor..page_end], 0);
            if stored != computed {
                return Err("HDF5: fixed array page checksum mismatch".to_string());
            }
            let page_data = &block[page_cursor..page_end];
            for local in 0..page_elems {
                let element_index = first_index + local;
                if element_index >= element_total {
                    break;
                }
                if entries.len() >= MAX_CHUNKS {
                    truncated = true;
                    break;
                }
                let elem_start = local * raw_elem_size;
                let (address, nbytes, filter_mask) = if class_id == 0 {
                    let address = h5.offset_at(page_data, elem_start)?;
                    (address, grid.chunk_bytes, 0u32)
                } else {
                    let address = h5.offset_at(page_data, elem_start)?;
                    let nbytes_len = raw_elem_size - h5.offset_size - 4;
                    let nbytes = read_uint_le(page_data, elem_start + h5.offset_size, nbytes_len)?;
                    let mask = read_u32_le(page_data, elem_start + raw_elem_size - 4)?;
                    (address, nbytes, mask)
                };
                if h5.is_undefined(address) || nbytes == 0 {
                    continue;
                }
                if nbytes as usize > MAX_CHUNK_BYTES.saturating_mul(2) {
                    truncated = true;
                    continue;
                }
                entries.push(ChunkEntry {
                    scaled: linear_to_scaled(element_index as u64, &grid.grid_dims),
                    address,
                    nbytes,
                    filter_mask,
                });
            }
            page_cursor = checksum_end;
        }
    }
    Ok(ChunkIndexResult {
        entries,
        truncated,
        unsupported: None,
    })
}

fn parse_v2_chunk_index(
    h5: &Hdf5<'_>,
    layout: &ChunkLayout,
    grid: &ChunkGridContext,
) -> Result<ChunkIndexResult, String> {
    if h5.is_undefined(layout.address) {
        return Ok(ChunkIndexResult {
            entries: Vec::new(),
            truncated: false,
            unsupported: None,
        });
    }
    let (header, records, mut truncated) =
        collect_v2_btree_records(h5, layout.address, &[10, 11], MAX_CHUNKS)?;
    let mut entries = Vec::new();
    let filtered = header.type_id == 11;
    for record in records {
        if entries.len() >= MAX_CHUNKS {
            truncated = true;
            break;
        }
        let mut cursor = 0usize;
        let address = h5.offset_at(&record, cursor)?;
        cursor = cursor
            .checked_add(h5.offset_size)
            .ok_or_else(|| "HDF5: chunk v2 record cursor overflow".to_string())?;
        let (nbytes, filter_mask) = if filtered {
            let nbytes_len = record
                .len()
                .checked_sub(h5.offset_size)
                .and_then(|value| value.checked_sub(4))
                .and_then(|value| value.checked_sub(grid.rank.saturating_mul(8)))
                .ok_or_else(|| "HDF5: chunk v2 filtered record is too short".to_string())?;
            if nbytes_len == 0 || nbytes_len > 8 {
                return Err("HDF5: invalid chunk v2 filtered size width".to_string());
            }
            let nbytes = read_uint_le(&record, cursor, nbytes_len)?;
            cursor = cursor
                .checked_add(nbytes_len)
                .ok_or_else(|| "HDF5: chunk v2 record cursor overflow".to_string())?;
            let mask = read_u32_le(&record, cursor)?;
            cursor = cursor
                .checked_add(4)
                .ok_or_else(|| "HDF5: chunk v2 record cursor overflow".to_string())?;
            (nbytes, mask)
        } else {
            (grid.chunk_bytes, 0u32)
        };
        if h5.is_undefined(address) || nbytes == 0 {
            continue;
        }
        let mut offsets = Vec::with_capacity(grid.rank);
        for _ in 0..grid.rank {
            offsets.push(read_u64_le(&record, cursor)?);
            cursor = cursor
                .checked_add(8)
                .ok_or_else(|| "HDF5: chunk v2 record cursor overflow".to_string())?;
        }
        if cursor > record.len() {
            return Err("HDF5: chunk v2 record extends past record size".to_string());
        }
        let mut scaled = Vec::with_capacity(grid.rank);
        for (dim_index, offset) in offsets.into_iter().enumerate() {
            let grid_dim = *grid
                .grid_dims
                .get(dim_index)
                .ok_or_else(|| "HDF5: missing grid dimension".to_string())?;
            if offset >= grid_dim {
                return Err("HDF5: chunk v2 offset is outside the dataset extent".to_string());
            }
            scaled.push(offset);
        }
        entries.push(ChunkEntry {
            scaled,
            address,
            nbytes,
            filter_mask,
        });
    }
    Ok(ChunkIndexResult {
        entries,
        truncated,
        unsupported: None,
    })
}

fn make_chunk_grid(
    dataspace: &DataspaceInfo,
    datatype: &Hdf5Type,
    layout: &ChunkLayout,
) -> Result<ChunkGridContext, String> {
    let rank = dataspace.rank;
    let mut effective_chunk_dims = layout.chunk_dims.clone();
    if effective_chunk_dims.len() != rank {
        if layout.version == 4
            && effective_chunk_dims
                .len()
                .checked_add(1)
                .is_some_and(|value| value == rank)
            && layout.element_size > 0
        {
            effective_chunk_dims.push(u64::from(layout.element_size));
        } else if !(rank == 0 && effective_chunk_dims.is_empty()) {
            return Err("HDF5: chunk dimensions do not match dataspace rank".to_string());
        }
    }
    let mut grid_dims = Vec::with_capacity(rank);
    let mut grid_count = 1u64;
    for index in 0..rank {
        let dim = *dataspace
            .dimensions
            .get(index)
            .ok_or_else(|| "HDF5: missing dataset dimension".to_string())?;
        let chunk_dim = *effective_chunk_dims
            .get(index)
            .ok_or_else(|| "HDF5: chunk dimensions do not match dataspace rank".to_string())?;
        if chunk_dim == 0 {
            return Err("HDF5: zero chunk dimension".to_string());
        }
        let grid_dim = if dim == 0 {
            0
        } else {
            dim.checked_add(chunk_dim - 1)
                .ok_or_else(|| "HDF5: chunk grid dimension overflow".to_string())?
                / chunk_dim
        };
        grid_dims.push(grid_dim);
        grid_count = grid_count
            .checked_mul(grid_dim)
            .ok_or_else(|| "HDF5: chunk grid count overflow".to_string())?;
    }
    if dataspace.null_space {
        grid_count = 0;
    }
    let chunk_elements = if rank == 0 {
        1u64
    } else {
        let mut total = 1u64;
        for chunk_dim in &effective_chunk_dims {
            total = total
                .checked_mul(*chunk_dim)
                .ok_or_else(|| "HDF5: chunk element count overflow".to_string())?;
        }
        total
    };
    if chunk_elements > MAX_CHUNK_ELEMENTS {
        return Err(format!(
            "HDF5: chunk element count {chunk_elements} exceeds limit {MAX_CHUNK_ELEMENTS}"
        ));
    }
    let element_size = datatype.size;
    if element_size == 0 {
        return Err("HDF5: zero chunk element size".to_string());
    }
    let chunk_bytes = chunk_elements
        .checked_mul(u64::from(element_size))
        .ok_or_else(|| "HDF5: chunk byte size overflow".to_string())?;
    if chunk_bytes > MAX_CHUNK_BYTES as u64 {
        return Err(format!(
            "HDF5: chunk byte size {chunk_bytes} exceeds limit {MAX_CHUNK_BYTES}"
        ));
    }
    Ok(ChunkGridContext {
        chunk_dims: effective_chunk_dims,
        rank,
        grid_dims,
        grid_count,
        chunk_bytes,
    })
}

fn parse_chunk_index(
    h5: &Hdf5<'_>,
    layout: &ChunkLayout,
    grid: &ChunkGridContext,
) -> Result<ChunkIndexResult, String> {
    match layout.indexing_type {
        0 => parse_v1_chunk_index(h5, layout, grid),
        1 => {
            if h5.is_undefined(layout.address) {
                return Ok(ChunkIndexResult {
                    entries: Vec::new(),
                    truncated: false,
                    unsupported: None,
                });
            }
            let mut nbytes = layout.single_nbytes.unwrap_or(grid.chunk_bytes);
            let mut filter_mask = layout.single_filter_mask.unwrap_or(0);
            if layout.single_nbytes.is_none()
                && layout.raw_index_metadata.len() >= h5.length_size + 4
            {
                let nbytes_value = read_uint_le(&layout.raw_index_metadata, 0, h5.length_size)?;
                let mask_value = read_u32_le(&layout.raw_index_metadata, h5.length_size)?;
                if nbytes_value > 0 {
                    nbytes = nbytes_value;
                    filter_mask = mask_value;
                }
            }
            if nbytes == 0 || nbytes as usize > MAX_CHUNK_BYTES.saturating_mul(2) {
                return Ok(ChunkIndexResult {
                    entries: Vec::new(),
                    truncated: false,
                    unsupported: None,
                });
            }
            Ok(ChunkIndexResult {
                entries: vec![ChunkEntry {
                    scaled: vec![0u64; grid.rank],
                    address: layout.address,
                    nbytes,
                    filter_mask,
                }],
                truncated: false,
                unsupported: None,
            })
        }
        2 => {
            if h5.is_undefined(layout.address) {
                return Ok(ChunkIndexResult {
                    entries: Vec::new(),
                    truncated: false,
                    unsupported: None,
                });
            }
            let mut truncated = false;
            let limit = grid.grid_count.min(MAX_CHUNKS as u64);
            if grid.grid_count > MAX_CHUNKS as u64 {
                truncated = true;
            }
            let mut entries = Vec::with_capacity(limit as usize);
            for index in 0..limit {
                let offset = index
                    .checked_mul(grid.chunk_bytes)
                    .ok_or_else(|| "HDF5: implicit chunk address overflow".to_string())?;
                let address = layout
                    .address
                    .checked_add(offset)
                    .ok_or_else(|| "HDF5: implicit chunk address overflow".to_string())?;
                entries.push(ChunkEntry {
                    scaled: linear_to_scaled(index, &grid.grid_dims),
                    address,
                    nbytes: grid.chunk_bytes,
                    filter_mask: 0,
                });
            }
            Ok(ChunkIndexResult {
                entries,
                truncated,
                unsupported: None,
            })
        }
        3 => parse_fixed_array_chunk_index(h5, layout, grid),
        4 => Ok(ChunkIndexResult {
            entries: Vec::new(),
            truncated: false,
            unsupported: Some("extensible_array".to_string()),
        }),
        5 => parse_v2_chunk_index(h5, layout, grid),
        other => Ok(ChunkIndexResult {
            entries: Vec::new(),
            truncated: false,
            unsupported: Some(format!("unknown_index_{other}")),
        }),
    }
}

#[allow(clippy::too_many_arguments)]
fn scatter_chunk_into_raw(
    raw: &mut [u8],
    chunk_data: &[u8],
    entry: &ChunkEntry,
    grid: &ChunkGridContext,
    dataspace: &DataspaceInfo,
    strides: &[u64],
    chunk_elements: u64,
    element_size: usize,
) -> Result<bool, String> {
    let mut complete = true;
    let chunk_elements_usize = usize::try_from(chunk_elements)
        .map_err(|_| "HDF5: chunk element count exceeds address space".to_string())?;
    for local_index in 0..chunk_elements {
        let local_coords = linear_to_scaled(local_index, &grid.chunk_dims);
        let mut global_linear = 0u64;
        for dim_index in 0..grid.rank {
            let scaled = *entry
                .scaled
                .get(dim_index)
                .ok_or_else(|| "HDF5: chunk scaled coordinate missing".to_string())?;
            let chunk_dim = *grid
                .chunk_dims
                .get(dim_index)
                .ok_or_else(|| "HDF5: chunk dimension missing".to_string())?;
            let local = *local_coords
                .get(dim_index)
                .ok_or_else(|| "HDF5: local chunk coordinate missing".to_string())?;
            let dataset_dim = *dataspace
                .dimensions
                .get(dim_index)
                .ok_or_else(|| "HDF5: dataset dimension missing".to_string())?;
            let global = scaled
                .checked_mul(chunk_dim)
                .and_then(|value| value.checked_add(local))
                .ok_or_else(|| "HDF5: chunk global coordinate overflow".to_string())?;
            if global >= dataset_dim {
                continue;
            }
            let stride = *strides
                .get(dim_index)
                .ok_or_else(|| "HDF5: dataset stride missing".to_string())?;
            global_linear = global_linear
                .checked_add(
                    global
                        .checked_mul(stride)
                        .ok_or_else(|| "HDF5: chunk global index overflow".to_string())?,
                )
                .ok_or_else(|| "HDF5: chunk global index overflow".to_string())?;
        }
        let global_byte = usize::try_from(global_linear)
            .ok()
            .and_then(|value| value.checked_mul(element_size))
            .ok_or_else(|| "HDF5: chunk global byte offset overflow".to_string())?;
        let local_byte = usize::try_from(local_index)
            .ok()
            .and_then(|value| value.checked_mul(element_size))
            .ok_or_else(|| "HDF5: chunk local byte offset overflow".to_string())?;
        let Some(source) = chunk_data.get(local_byte..local_byte.saturating_add(element_size))
        else {
            complete = false;
            continue;
        };
        let Some(target) = raw.get_mut(global_byte..global_byte.saturating_add(element_size))
        else {
            return Err("HDF5: chunk scatter target is out of bounds".to_string());
        };
        target.copy_from_slice(source);
        if local_index as usize >= chunk_elements_usize {
            break;
        }
    }
    Ok(complete)
}

fn decode_values_from_raw(
    datatype: &Hdf5Type,
    raw: &[u8],
    element_size: usize,
    element_count: u64,
) -> (Vec<Value>, u64, bool, bool) {
    let expected_bytes = element_count.saturating_mul(element_size as u64);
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
    let mut truncated = target_elements < element_count;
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
    (values, target_elements, truncated, sampled)
}

fn build_chunked_dataset_data(
    h5: &Hdf5<'_>,
    dataspace: &DataspaceInfo,
    datatype: &Hdf5Type,
    layout: &ChunkLayout,
    filter_specs: &[FilterSpec],
) -> Option<(Value, bool)> {
    let element_size_u32 = datatype.size;
    let element_size = element_size_u32 as usize;
    let mut object = Map::new();
    object.insert("layout".to_string(), Value::String("chunked".to_string()));
    object.insert(
        "datatype".to_string(),
        Value::String(datatype_class_name(datatype.class).to_string()),
    );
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
        return Some((Value::Object(object), false));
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
        return Some((Value::Object(object), false));
    };
    object.insert("element_count".to_string(), Value::from(element_count));
    let Some(expected_bytes) = element_count.checked_mul(element_size as u64) else {
        object.insert(
            "error".to_string(),
            Value::String("dataset byte size overflow".to_string()),
        );
        object.insert("truncated".to_string(), Value::Bool(true));
        return Some((Value::Object(object), false));
    };
    if expected_bytes > usize::MAX as u64 {
        object.insert(
            "error".to_string(),
            Value::String("dataset byte size exceeds address space".to_string()),
        );
        return Some((Value::Object(object), false));
    }
    object.insert(
        "expected_byte_length".to_string(),
        Value::from(expected_bytes),
    );
    object.insert(
        "chunk_index".to_string(),
        Value::String(chunk_index_name(layout.indexing_type).to_string()),
    );
    object.insert(
        "chunk_dimensions".to_string(),
        Value::Array(
            layout
                .chunk_dims
                .iter()
                .map(|dim| Value::from(*dim))
                .collect(),
        ),
    );
    if !h5.is_undefined(layout.address) && h5.to_position(layout.address).is_err() {
        // Preserve metadata-only behavior for chunked layouts whose index
        // address lies outside the file.
        return None;
    }
    let grid = match make_chunk_grid(dataspace, datatype, layout) {
        Ok(grid) => grid,
        Err(error) => {
            object.insert("error".to_string(), Value::String(error));
            object.insert("truncated".to_string(), Value::Bool(true));
            return Some((Value::Object(object), false));
        }
    };
    let chunk_elements = if grid.rank == 0 {
        1u64
    } else {
        let mut total = 1u64;
        for dim in &grid.chunk_dims {
            let Some(next) = total.checked_mul(*dim) else {
                object.insert(
                    "error".to_string(),
                    Value::String("chunk element count overflow".to_string()),
                );
                return Some((Value::Object(object), false));
            };
            total = next;
        }
        total
    };
    object.insert(
        "chunk_element_count".to_string(),
        Value::from(chunk_elements),
    );
    object.insert("chunk_byte_size".to_string(), Value::from(grid.chunk_bytes));
    let mut index_result = match parse_chunk_index(h5, layout, &grid) {
        Ok(result) => result,
        Err(error) => {
            object.insert("error".to_string(), Value::String(error));
            object.insert("truncated".to_string(), Value::Bool(true));
            return Some((Value::Object(object), false));
        }
    };
    if let Some(unsupported) = &index_result.unsupported {
        object.insert(
            "unsupported_index".to_string(),
            Value::String(unsupported.clone()),
        );
        object.insert(
            "error".to_string(),
            Value::String(format!("unsupported chunk index {unsupported}")),
        );
        object.insert("truncated".to_string(), Value::Bool(true));
        object.insert("chunks_indexed".to_string(), Value::from(0u64));
        object.insert("decoded_count".to_string(), Value::from(0u64));
        object.insert("values".to_string(), Value::Array(Vec::new()));
        return Some((Value::Object(object), false));
    }
    index_result
        .entries
        .sort_by(|left, right| left.scaled.cmp(&right.scaled));
    let entries = index_result.entries;
    object.insert(
        "chunks_indexed".to_string(),
        Value::from(entries.len() as u64),
    );
    if index_result.truncated {
        object.insert("chunks_truncated".to_string(), Value::Bool(true));
    }
    let sampled = element_count > MAX_DECODED_ELEMENTS || expected_bytes > MAX_DECODED_BYTES as u64;
    let full_assemble = expected_bytes <= MAX_DECODED_BYTES as u64;
    let mut raw = if full_assemble {
        vec![0u8; expected_bytes as usize]
    } else {
        Vec::new()
    };
    let mut sampled_values: Vec<Value> = Vec::new();
    let mut strides = vec![0u64; dataspace.rank];
    let mut running = 1u64;
    for index in (0..dataspace.rank).rev() {
        strides[index] = running;
        let Some(dim) = dataspace.dimensions.get(index).copied() else {
            object.insert(
                "error".to_string(),
                Value::String("missing dataset dimension".to_string()),
            );
            return Some((Value::Object(object), false));
        };
        let Some(next) = running.checked_mul(dim) else {
            object.insert(
                "error".to_string(),
                Value::String("dataset stride overflow".to_string()),
            );
            return Some((Value::Object(object), false));
        };
        running = next;
    }
    let mut truncated = sampled || index_result.truncated;
    let mut error_message: Option<String> = None;
    let mut unsupported_filters: Vec<(u16, String)> = Vec::new();
    let mut chunk_records: Vec<Value> = Vec::new();
    let mut chunk_list_truncated = false;
    let mut decoded_chunks = 0u64;
    let mut chunk_hash = Sha256::new();
    for (chunk_index, entry) in entries.iter().enumerate() {
        let mut record = Map::new();
        record.insert("index".to_string(), Value::from(chunk_index as u64));
        record.insert(
            "scaled_offsets".to_string(),
            Value::Array(
                entry
                    .scaled
                    .iter()
                    .map(|value| Value::from(*value))
                    .collect(),
            ),
        );
        record.insert("address".to_string(), h5.address_json(entry.address));
        record.insert("stored_byte_length".to_string(), Value::from(entry.nbytes));
        record.insert("filter_mask".to_string(), Value::from(entry.filter_mask));
        let stored = match h5.to_position_allow_end(entry.address, entry.nbytes) {
            Ok((position, length)) => match h5.data.get(position..position + length) {
                Some(slice) => slice.to_vec(),
                None => {
                    truncated = true;
                    error_message
                        .get_or_insert_with(|| "chunk data range is out of bounds".to_string());
                    record.insert("decoded".to_string(), Value::Bool(false));
                    record.insert(
                        "error".to_string(),
                        Value::String("chunk data range is out of bounds".to_string()),
                    );
                    if chunk_records.len() < 64 {
                        chunk_records.push(Value::Object(record));
                    } else {
                        chunk_list_truncated = true;
                    }
                    continue;
                }
            },
            Err(error) => {
                truncated = true;
                error_message.get_or_insert_with(|| error.clone());
                record.insert("decoded".to_string(), Value::Bool(false));
                record.insert("error".to_string(), Value::String(error));
                if chunk_records.len() < 64 {
                    chunk_records.push(Value::Object(record));
                } else {
                    chunk_list_truncated = true;
                }
                continue;
            }
        };
        record.insert(
            "data_sha256".to_string(),
            Value::String(sha256_hex(&stored)),
        );
        chunk_hash.update(&stored);
        let filter_result = apply_filter_pipeline(
            filter_specs,
            entry.filter_mask,
            stored,
            element_size,
            grid.chunk_bytes as usize,
        );
        let decoded_data = match filter_result {
            Ok(data) => data,
            Err(ChunkFilterError::Unsupported { id, name }) => {
                truncated = true;
                if !unsupported_filters
                    .iter()
                    .any(|(existing, _)| *existing == id)
                {
                    unsupported_filters.push((id, name.clone()));
                }
                error_message
                    .get_or_insert_with(|| format!("unsupported chunk filter {id} ({name})"));
                record.insert("decoded".to_string(), Value::Bool(false));
                record.insert("unsupported_filter_id".to_string(), Value::from(id));
                record.insert("unsupported_filter".to_string(), Value::String(name));
                if chunk_records.len() < 64 {
                    chunk_records.push(Value::Object(record));
                } else {
                    chunk_list_truncated = true;
                }
                continue;
            }
            Err(ChunkFilterError::Failed(message)) => {
                truncated = true;
                error_message.get_or_insert_with(|| message.clone());
                record.insert("decoded".to_string(), Value::Bool(false));
                record.insert("error".to_string(), Value::String(message));
                if chunk_records.len() < 64 {
                    chunk_records.push(Value::Object(record));
                } else {
                    chunk_list_truncated = true;
                }
                continue;
            }
        };
        let expected_chunk_bytes = grid.chunk_bytes as usize;
        let mut chunk_data = decoded_data;
        if chunk_data.len() < expected_chunk_bytes {
            truncated = true;
            error_message.get_or_insert_with(|| {
                "chunk data is shorter than the declared chunk size".to_string()
            });
            chunk_data.resize(expected_chunk_bytes, 0);
        } else if chunk_data.len() > expected_chunk_bytes {
            truncated = true;
            error_message.get_or_insert_with(|| {
                "chunk data is longer than the declared chunk size".to_string()
            });
            chunk_data.truncate(expected_chunk_bytes);
        }
        decoded_chunks = decoded_chunks.saturating_add(1);
        record.insert("decoded".to_string(), Value::Bool(true));
        record.insert(
            "decoded_byte_length".to_string(),
            Value::from(chunk_data.len() as u64),
        );
        if chunk_records.len() < 64 {
            chunk_records.push(Value::Object(record));
        } else {
            chunk_list_truncated = true;
        }
        if full_assemble {
            match scatter_chunk_into_raw(
                &mut raw,
                &chunk_data,
                entry,
                &grid,
                dataspace,
                &strides,
                chunk_elements,
                element_size,
            ) {
                Ok(complete) => {
                    if !complete {
                        truncated = true;
                    }
                }
                Err(error) => {
                    truncated = true;
                    error_message.get_or_insert(error);
                }
            }
        } else if sampled_values.len() < MAX_SAMPLE_ELEMENTS {
            let chunk_elements_usize = chunk_elements as usize;
            let mut local = 0usize;
            while local < chunk_elements_usize && sampled_values.len() < MAX_SAMPLE_ELEMENTS {
                let offset = local.saturating_mul(element_size);
                let end = offset.saturating_add(element_size);
                if let Some(slice) = chunk_data.get(offset..end) {
                    match decode_hdf5_value(datatype, slice, 0) {
                        Ok(value) => sampled_values.push(value),
                        Err(error) => sampled_values.push(json!({"error": error})),
                    }
                } else {
                    truncated = true;
                    break;
                }
                local += 1;
            }
        }
    }
    object.insert("chunks_decoded".to_string(), Value::from(decoded_chunks));
    if !chunk_records.is_empty() {
        object.insert("chunks".to_string(), Value::Array(chunk_records));
    }
    if chunk_list_truncated {
        object.insert("chunk_list_truncated".to_string(), Value::Bool(true));
    }
    let chunk_data_digest = hex_lower(&chunk_hash.finalize());
    object.insert(
        "chunk_data_sha256".to_string(),
        Value::String(chunk_data_digest.clone()),
    );
    if !unsupported_filters.is_empty() {
        object.insert(
            "unsupported_filters".to_string(),
            Value::Array(
                unsupported_filters
                    .iter()
                    .map(|(id, name)| {
                        json!({
                            "id": id,
                            "name": name,
                        })
                    })
                    .collect(),
            ),
        );
    }
    if let Some(error) = &error_message {
        object.insert("error".to_string(), Value::String(error.clone()));
    }
    if error_message.is_some() || !unsupported_filters.is_empty() {
        object.insert("truncated".to_string(), Value::Bool(true));
        object.insert("decoded_count".to_string(), Value::from(0u64));
        object.insert("values".to_string(), Value::Array(Vec::new()));
        if full_assemble {
            object.insert("data_sha256".to_string(), Value::String(sha256_hex(&raw)));
            object.insert("byte_length".to_string(), Value::from(raw.len() as u64));
        } else {
            object.insert("data_sha256".to_string(), Value::String(chunk_data_digest));
            object.insert("byte_length".to_string(), Value::from(expected_bytes));
            object.insert("sampled".to_string(), Value::Bool(true));
        }
        return Some((Value::Object(object), true));
    }
    if full_assemble {
        object.insert("data_sha256".to_string(), Value::String(sha256_hex(&raw)));
        object.insert("byte_length".to_string(), Value::from(raw.len() as u64));
        let (values, decoded_count, values_truncated, values_sampled) =
            decode_values_from_raw(datatype, &raw, element_size, element_count);
        if values_truncated || (decoded_count < element_count && !sampled) {
            truncated = true;
        }
        let final_sampled = sampled || values_sampled;
        object.insert(
            "decoded_count".to_string(),
            Value::from(values.len() as u64),
        );
        object.insert("values".to_string(), Value::Array(values.clone()));
        if truncated {
            object.insert("truncated".to_string(), Value::Bool(true));
        }
        if final_sampled {
            object.insert("sampled".to_string(), Value::Bool(true));
            object.insert("sample_statistics".to_string(), sample_statistics(&values));
        }
        Some((Value::Object(object), true))
    } else {
        let mut digest_input = Vec::new();
        for value in &sampled_values {
            digest_input.extend_from_slice(value.to_string().as_bytes());
        }
        object.insert(
            "data_sha256".to_string(),
            Value::String(sha256_hex(&digest_input)),
        );
        object.insert("byte_length".to_string(), Value::from(expected_bytes));
        object.insert(
            "decoded_count".to_string(),
            Value::from(sampled_values.len() as u64),
        );
        object.insert("values".to_string(), Value::Array(sampled_values.clone()));
        if truncated || sampled_values.len() < element_count as usize {
            object.insert("truncated".to_string(), Value::Bool(true));
        }
        object.insert("sampled".to_string(), Value::Bool(true));
        object.insert(
            "sample_statistics".to_string(),
            sample_statistics(&sampled_values),
        );
        Some((Value::Object(object), true))
    }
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
        LayoutStorage::Chunked(_) | LayoutStorage::None => {
            return json!({"error": "dataset storage is not decoded"});
        }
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
        LayoutStorage::Chunked(_) | LayoutStorage::None => {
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

fn push_accumulated_link(accumulator: &mut ObjectAccumulator, link: Value) {
    if accumulator.links.len() < MAX_LINKS {
        accumulator.links.push(link);
    } else {
        accumulator.links_truncated = true;
    }
}

fn read_local_heap_data(h5: &Hdf5<'_>, address: u64) -> Result<Vec<u8>, String> {
    if h5.is_undefined(address) {
        return Err("HDF5: local heap address is undefined".to_string());
    }
    let header_size = 8usize
        .checked_add(h5.length_size.saturating_mul(2))
        .and_then(|value| value.checked_add(h5.offset_size))
        .ok_or_else(|| "HDF5: local heap header size overflow".to_string())?;
    let (position, length) = h5.to_position_allow_end(address, header_size as u64)?;
    let header = h5
        .data
        .get(position..position + length)
        .ok_or_else(|| "HDF5: truncated local heap header".to_string())?;
    if header.get(0..4) != Some(b"HEAP".as_slice()) {
        return Err("HDF5: invalid local heap signature".to_string());
    }
    if header.get(4) != Some(&0) {
        return Err("HDF5: unsupported local heap version".to_string());
    }
    let data_size = h5.length_at(header, 8)?;
    let data_addr = h5.offset_at(header, 8 + h5.length_size * 2)?;
    if data_size == 0 {
        return Ok(Vec::new());
    }
    if data_size > MAX_INDEX_METADATA_BYTES as u64 {
        return Err("HDF5: local heap data segment exceeds limit".to_string());
    }
    if h5.is_undefined(data_addr) {
        return Err("HDF5: local heap data address is undefined".to_string());
    }
    let (data_pos, data_len) = h5.to_position_allow_end(data_addr, data_size)?;
    h5.data
        .get(data_pos..data_pos + data_len)
        .map(|slice| slice.to_vec())
        .ok_or_else(|| "HDF5: truncated local heap data segment".to_string())
}

fn read_heap_cstring(heap: &[u8], offset: u64) -> Result<String, String> {
    let start = usize::try_from(offset)
        .map_err(|_| "HDF5: local heap name offset exceeds address space".to_string())?;
    if start >= heap.len() {
        return Err("HDF5: local heap name offset is out of bounds".to_string());
    }
    let slice = &heap[start..];
    let end = slice
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(slice.len());
    let limited = &slice[..end.min(MAX_STRING_BYTES)];
    Ok(String::from_utf8_lossy(limited).into_owned())
}

fn parse_symbol_table_node(
    h5: &Hdf5<'_>,
    address: u64,
    heap: &[u8],
    visited: &mut BTreeSet<u64>,
    accumulator: &mut ObjectAccumulator,
) -> Result<(), String> {
    if !visited.insert(address) {
        return Err("HDF5: duplicate symbol table node".to_string());
    }
    let position = h5.to_position(address)?;
    if position
        .checked_add(8)
        .is_none_or(|end| end > h5.data.len())
    {
        return Err("HDF5: truncated symbol table node header".to_string());
    }
    if h5.data.get(position..position + 4) != Some(b"SNOD".as_slice()) {
        return Err("HDF5: invalid symbol table node signature".to_string());
    }
    if h5.data.get(position + 4) != Some(&1) {
        return Err("HDF5: unsupported symbol table node version".to_string());
    }
    let nsyms = read_u16_le(h5.data, position + 6)? as usize;
    if nsyms > MAX_INDEX_ENTRIES {
        return Err("HDF5: symbol table node entry count exceeds limit".to_string());
    }
    let entry_size = h5
        .offset_size
        .checked_mul(2)
        .and_then(|value| value.checked_add(24))
        .ok_or_else(|| "HDF5: symbol table entry size overflow".to_string())?;
    let entries_len = nsyms
        .checked_mul(entry_size)
        .ok_or_else(|| "HDF5: symbol table node size overflow".to_string())?;
    let end = position
        .checked_add(8)
        .and_then(|value| value.checked_add(entries_len))
        .ok_or_else(|| "HDF5: symbol table node size overflow".to_string())?;
    if end > h5.data.len() {
        return Err("HDF5: truncated symbol table node entries".to_string());
    }
    let mut cursor = position + 8;
    for _ in 0..nsyms {
        let name_offset = h5.offset_at(h5.data, cursor)?;
        let object_addr = h5.offset_at(h5.data, cursor + h5.offset_size)?;
        let cache_type = read_u32_le(h5.data, cursor + h5.offset_size * 2)?;
        let scratch = cursor
            .checked_add(h5.offset_size * 2 + 8)
            .ok_or_else(|| "HDF5: symbol table entry cursor overflow".to_string())?;
        let name = read_heap_cstring(heap, name_offset)?;
        if cache_type == 2 {
            let target_offset = h5.offset_at(h5.data, scratch)?;
            let target = read_heap_cstring(heap, target_offset)?;
            push_accumulated_link(
                accumulator,
                json!({
                    "version": 1,
                    "flags": 0,
                    "name": name,
                    "type": "soft",
                    "target": target,
                }),
            );
        } else if !h5.is_undefined(object_addr) {
            push_accumulated_link(
                accumulator,
                json!({
                    "version": 1,
                    "flags": 0,
                    "name": name,
                    "type": "hard",
                    "object_header_address": h5.address_json(object_addr),
                }),
            );
        }
        cursor = cursor
            .checked_add(entry_size)
            .ok_or_else(|| "HDF5: symbol table entry cursor overflow".to_string())?;
    }
    Ok(())
}

fn walk_old_group_btree(
    h5: &Hdf5<'_>,
    address: u64,
    heap: &[u8],
    depth: usize,
    visited_nodes: &mut BTreeSet<u64>,
    visited_symbols: &mut BTreeSet<u64>,
    accumulator: &mut ObjectAccumulator,
) -> Result<(), String> {
    if h5.is_undefined(address) {
        return Err("HDF5: group B-tree child address is undefined".to_string());
    }
    if depth > MAX_GROUP_BTREE_DEPTH {
        return Err("HDF5: group B-tree depth exceeds limit".to_string());
    }
    if !visited_nodes.insert(address) {
        return Err("HDF5: group B-tree cycle detected".to_string());
    }
    let position = h5.to_position(address)?;
    let header_len = 8usize
        .checked_add(h5.offset_size.saturating_mul(2))
        .ok_or_else(|| "HDF5: group B-tree header size overflow".to_string())?;
    if position
        .checked_add(header_len)
        .is_none_or(|end| end > h5.data.len())
    {
        return Err("HDF5: truncated group B-tree node".to_string());
    }
    if h5.data.get(position..position + 4) != Some(b"TREE".as_slice()) {
        return Err("HDF5: invalid group B-tree signature".to_string());
    }
    if h5.data.get(position + 4) != Some(&0) {
        return Err("HDF5: unexpected group B-tree node type".to_string());
    }
    let level = *h5
        .data
        .get(position + 5)
        .ok_or_else(|| "HDF5: truncated group B-tree level".to_string())?;
    let entries_used = read_u16_le(h5.data, position + 6)? as usize;
    if entries_used > MAX_INDEX_ENTRIES {
        return Err("HDF5: group B-tree entry count exceeds limit".to_string());
    }
    let key_size = h5.length_size;
    let per_entry = key_size
        .checked_add(h5.offset_size)
        .ok_or_else(|| "HDF5: group B-tree entry size overflow".to_string())?;
    let entries_bytes = entries_used
        .checked_mul(per_entry)
        .and_then(|value| value.checked_add(key_size))
        .ok_or_else(|| "HDF5: group B-tree node size overflow".to_string())?;
    let cursor = position + header_len;
    let node_end = cursor
        .checked_add(entries_bytes)
        .ok_or_else(|| "HDF5: group B-tree node size overflow".to_string())?;
    if node_end > h5.data.len() {
        return Err("HDF5: truncated group B-tree entries".to_string());
    }
    for index in 0..entries_used {
        let child_pos = cursor + index * per_entry + key_size;
        let child_addr = h5.offset_at(h5.data, child_pos)?;
        if h5.is_undefined(child_addr) {
            continue;
        }
        if level == 0 {
            parse_symbol_table_node(h5, child_addr, heap, visited_symbols, accumulator)?;
        } else {
            walk_old_group_btree(
                h5,
                child_addr,
                heap,
                depth + 1,
                visited_nodes,
                visited_symbols,
                accumulator,
            )?;
        }
    }
    Ok(())
}

fn decode_old_style_group_links(
    h5: &Hdf5<'_>,
    accumulator: &mut ObjectAccumulator,
) -> Result<bool, String> {
    let Some(symbol_table) = accumulator.symbol_table.as_ref() else {
        return Ok(false);
    };
    let btree_addr = symbol_table.get("btree_address").and_then(Value::as_u64);
    let heap_addr = symbol_table
        .get("local_heap_address")
        .and_then(Value::as_u64);
    let (Some(btree_addr), Some(heap_addr)) = (btree_addr, heap_addr) else {
        return Ok(false);
    };
    if h5.is_undefined(btree_addr) || h5.is_undefined(heap_addr) {
        return Ok(false);
    }
    let heap = read_local_heap_data(h5, heap_addr)?;
    let mut visited_nodes = BTreeSet::new();
    let mut visited_symbols = BTreeSet::new();
    walk_old_group_btree(
        h5,
        btree_addr,
        &heap,
        0,
        &mut visited_nodes,
        &mut visited_symbols,
        accumulator,
    )?;
    Ok(true)
}

struct FractalHeapHeader {
    id_len: usize,
    heap_off_size: usize,
    length_size: usize,
    checksum_dblocks: bool,
    width: u16,
    start_block_size: u64,
    max_direct_size: u64,
    max_direct_rows: usize,
    table_addr: u64,
    curr_root_rows: u16,
    man_size: u64,
}

fn parse_fractal_heap_header(h5: &Hdf5<'_>, address: u64) -> Result<FractalHeapHeader, String> {
    if h5.is_undefined(address) {
        return Err("HDF5: fractal heap address is undefined".to_string());
    }
    let header_size = 14usize
        .checked_add(h5.length_size.saturating_mul(2))
        .and_then(|value| value.checked_add(h5.offset_size.saturating_mul(2)))
        .and_then(|value| value.checked_add(h5.length_size.saturating_mul(8)))
        .and_then(|value| value.checked_add(2 + h5.length_size * 2 + 2 + 2 + h5.offset_size + 2))
        .and_then(|value| value.checked_add(4))
        .ok_or_else(|| "HDF5: fractal heap header size overflow".to_string())?;
    let (position, length) = h5.to_position_allow_end(address, header_size as u64)?;
    let header = h5
        .data
        .get(position..position + length)
        .ok_or_else(|| "HDF5: truncated fractal heap header".to_string())?;
    if header.get(0..4) != Some(b"FRHP".as_slice()) {
        return Err("HDF5: invalid fractal heap header signature".to_string());
    }
    if header.get(4) != Some(&0) {
        return Err("HDF5: unsupported fractal heap header version".to_string());
    }
    let id_len = read_u16_le(header, 5)? as usize;
    let filter_len = read_u16_le(header, 7)?;
    let flags = *header
        .get(9)
        .ok_or_else(|| "HDF5: truncated fractal heap flags".to_string())?;
    let _max_man_size = u64::from(read_u32_le(header, 10)?);
    if filter_len > 0 {
        return Err("HDF5: filtered fractal heap is unsupported".to_string());
    }
    let mut cursor = 14usize;
    cursor = cursor
        .checked_add(h5.length_size)
        .ok_or_else(|| "HDF5: fractal heap cursor overflow".to_string())?;
    cursor = cursor
        .checked_add(h5.offset_size)
        .ok_or_else(|| "HDF5: fractal heap cursor overflow".to_string())?;
    cursor = cursor
        .checked_add(h5.length_size)
        .ok_or_else(|| "HDF5: fractal heap cursor overflow".to_string())?;
    cursor = cursor
        .checked_add(h5.offset_size)
        .ok_or_else(|| "HDF5: fractal heap cursor overflow".to_string())?;
    let man_size = h5.length_at(header, cursor)?;
    cursor = cursor
        .checked_add(h5.length_size.saturating_mul(8))
        .ok_or_else(|| "HDF5: fractal heap cursor overflow".to_string())?;
    let width = read_u16_le(header, cursor)?;
    cursor = cursor
        .checked_add(2)
        .ok_or_else(|| "HDF5: fractal heap cursor overflow".to_string())?;
    let start_block_size = h5.length_at(header, cursor)?;
    cursor = cursor
        .checked_add(h5.length_size)
        .ok_or_else(|| "HDF5: fractal heap cursor overflow".to_string())?;
    let max_direct_size = h5.length_at(header, cursor)?;
    cursor = cursor
        .checked_add(h5.length_size)
        .ok_or_else(|| "HDF5: fractal heap cursor overflow".to_string())?;
    let max_index = read_u16_le(header, cursor)?;
    cursor = cursor
        .checked_add(2)
        .ok_or_else(|| "HDF5: fractal heap cursor overflow".to_string())?;
    let _start_root_rows = read_u16_le(header, cursor)?;
    cursor = cursor
        .checked_add(2)
        .ok_or_else(|| "HDF5: fractal heap cursor overflow".to_string())?;
    let table_addr = h5.offset_at(header, cursor)?;
    cursor = cursor
        .checked_add(h5.offset_size)
        .ok_or_else(|| "HDF5: fractal heap cursor overflow".to_string())?;
    let curr_root_rows = read_u16_le(header, cursor)?;
    cursor = cursor
        .checked_add(2)
        .ok_or_else(|| "HDF5: fractal heap cursor overflow".to_string())?;
    if cursor + 4 != header_size {
        return Err("HDF5: fractal heap header size mismatch".to_string());
    }
    let stored = read_u32_le(header, cursor)?;
    let computed = checksum_lookup3(&header[..cursor], 0);
    if stored != computed {
        return Err("HDF5: fractal heap header checksum mismatch".to_string());
    }
    if id_len == 0 || id_len > 64 {
        return Err("HDF5: invalid fractal heap ID length".to_string());
    }
    if width == 0 || !width.is_power_of_two() {
        return Err("HDF5: invalid fractal heap doubling table width".to_string());
    }
    if start_block_size == 0 || !start_block_size.is_power_of_two() {
        return Err("HDF5: invalid fractal heap start block size".to_string());
    }
    if max_direct_size == 0 || !max_direct_size.is_power_of_two() {
        return Err("HDF5: invalid fractal heap max direct size".to_string());
    }
    if max_index == 0 || max_index > 64 {
        return Err("HDF5: invalid fractal heap address bits".to_string());
    }
    let heap_off_size = usize::from(max_index).div_ceil(8);
    if heap_off_size == 0 || id_len <= 1 + heap_off_size {
        return Err("HDF5: invalid fractal heap ID field widths".to_string());
    }
    let length_size = id_len - 1 - heap_off_size;
    if max_direct_size < start_block_size
        || max_direct_size / start_block_size == 0
        || !(max_direct_size / start_block_size).is_power_of_two()
    {
        return Err("HDF5: invalid fractal heap direct block sizes".to_string());
    }
    let max_direct_rows = (max_direct_size / start_block_size).trailing_zeros() as usize + 1;
    Ok(FractalHeapHeader {
        id_len,
        heap_off_size,
        length_size,
        checksum_dblocks: flags & 0x02 != 0,
        width,
        start_block_size,
        max_direct_size,
        max_direct_rows,
        table_addr,
        curr_root_rows,
        man_size,
    })
}

#[allow(clippy::too_many_arguments)]
fn read_fractal_direct_object(
    h5: &Hdf5<'_>,
    heap: &FractalHeapHeader,
    heap_addr: u64,
    block_addr: u64,
    expected_block_off: u64,
    block_size: u64,
    object_offset: u64,
    object_length: u64,
) -> Result<Vec<u8>, String> {
    if block_size == 0 || block_size > MAX_INDEX_METADATA_BYTES as u64 {
        return Err("HDF5: unsupported fractal heap direct block size".to_string());
    }
    let block_size_usize = usize::try_from(block_size)
        .map_err(|_| "HDF5: fractal heap block size exceeds address space".to_string())?;
    let (position, length) = h5.to_position_allow_end(block_addr, block_size)?;
    let block = h5
        .data
        .get(position..position + length)
        .ok_or_else(|| "HDF5: truncated fractal heap direct block".to_string())?;
    if block.get(0..4) != Some(b"FHDB".as_slice()) {
        return Err("HDF5: invalid fractal heap direct block signature".to_string());
    }
    if block.get(4) != Some(&0) {
        return Err("HDF5: unsupported fractal heap direct block version".to_string());
    }
    let owner = h5.offset_at(block, 5)?;
    if owner != heap_addr {
        return Err("HDF5: fractal heap direct block owner mismatch".to_string());
    }
    let block_off_pos = 5usize
        .checked_add(h5.offset_size)
        .ok_or_else(|| "HDF5: fractal heap direct block cursor overflow".to_string())?;
    let stored_block_off = read_uint_le(block, block_off_pos, heap.heap_off_size)?;
    if stored_block_off != expected_block_off {
        return Err("HDF5: fractal heap direct block offset mismatch".to_string());
    }
    let overhead = block_off_pos
        .checked_add(heap.heap_off_size)
        .and_then(|value| {
            if heap.checksum_dblocks {
                value.checked_add(4)
            } else {
                Some(value)
            }
        })
        .ok_or_else(|| "HDF5: fractal heap direct block overhead overflow".to_string())?;
    let delta = object_offset
        .checked_sub(expected_block_off)
        .ok_or_else(|| "HDF5: fractal heap object offset underflow".to_string())?;
    let delta_usize =
        usize::try_from(delta).map_err(|_| "HDF5: fractal heap offset overflow".to_string())?;
    let data_pos = if delta_usize >= overhead {
        delta_usize
    } else if object_offset < block_size.saturating_sub(overhead as u64) {
        usize::try_from(object_offset)
            .ok()
            .and_then(|value| value.checked_add(overhead))
            .ok_or_else(|| "HDF5: fractal heap object offset overflow".to_string())?
    } else {
        return Err("HDF5: fractal heap object lies inside block overhead".to_string());
    };
    let object_length_usize = usize::try_from(object_length)
        .map_err(|_| "HDF5: fractal heap object length exceeds address space".to_string())?;
    if object_length_usize > MAX_HEAP_OBJECT_BYTES {
        return Err("HDF5: fractal heap object exceeds limit".to_string());
    }
    let end = data_pos
        .checked_add(object_length_usize)
        .ok_or_else(|| "HDF5: fractal heap object range overflow".to_string())?;
    if end > block_size_usize {
        return Err("HDF5: fractal heap object extends past direct block".to_string());
    }
    block
        .get(data_pos..end)
        .map(|slice| slice.to_vec())
        .ok_or_else(|| "HDF5: truncated fractal heap object".to_string())
}

fn read_fractal_indirect_direct_child(
    h5: &Hdf5<'_>,
    heap: &FractalHeapHeader,
    heap_addr: u64,
    object_offset: u64,
) -> Result<(u64, u64, u64), String> {
    let nrows = usize::from(heap.curr_root_rows);
    if nrows == 0 || nrows > 64 {
        return Err("HDF5: invalid fractal heap indirect block rows".to_string());
    }
    let width = usize::from(heap.width);
    let mut row = 0usize;
    let mut row_off = 0u64;
    let mut block_size = heap.start_block_size;
    loop {
        let span = block_size
            .checked_mul(heap.width as u64)
            .ok_or_else(|| "HDF5: fractal heap row span overflow".to_string())?;
        let row_end = row_off
            .checked_add(span)
            .ok_or_else(|| "HDF5: fractal heap row span overflow".to_string())?;
        if object_offset < row_end {
            break;
        }
        row += 1;
        if row >= nrows {
            return Err("HDF5: fractal heap offset is outside root indirect block".to_string());
        }
        row_off = row_end;
        block_size = if row < heap.max_direct_rows {
            block_size
                .checked_mul(2)
                .ok_or_else(|| "HDF5: fractal heap block size overflow".to_string())?
        } else {
            heap.max_direct_size
        };
    }
    if row >= heap.max_direct_rows {
        return Err("HDF5: nested fractal heap indirect blocks are unsupported".to_string());
    }
    let col = usize::try_from((object_offset - row_off) / block_size)
        .map_err(|_| "HDF5: fractal heap column overflow".to_string())?;
    if col >= width {
        return Err("HDF5: fractal heap column is out of range".to_string());
    }
    let prefix = 5usize
        .checked_add(h5.offset_size)
        .and_then(|value| value.checked_add(heap.heap_off_size))
        .ok_or_else(|| "HDF5: fractal heap indirect prefix overflow".to_string())?;
    let direct_entries = heap
        .max_direct_rows
        .min(nrows)
        .checked_mul(width)
        .ok_or_else(|| "HDF5: fractal heap indirect entry count overflow".to_string())?;
    let indirect_entries = nrows
        .saturating_sub(heap.max_direct_rows)
        .checked_mul(width)
        .ok_or_else(|| "HDF5: fractal heap indirect entry count overflow".to_string())?;
    let block_len = prefix
        .checked_add(
            direct_entries
                .checked_add(indirect_entries)
                .and_then(|count| count.checked_mul(h5.offset_size))
                .ok_or_else(|| "HDF5: fractal heap indirect block size overflow".to_string())?,
        )
        .and_then(|value| value.checked_add(4))
        .ok_or_else(|| "HDF5: fractal heap indirect block size overflow".to_string())?;
    let (position, length) = h5.to_position_allow_end(heap.table_addr, block_len as u64)?;
    let block = h5
        .data
        .get(position..position + length)
        .ok_or_else(|| "HDF5: truncated fractal heap indirect block".to_string())?;
    if block.get(0..4) != Some(b"FHIB".as_slice()) {
        return Err("HDF5: invalid fractal heap indirect block signature".to_string());
    }
    if block.get(4) != Some(&0) {
        return Err("HDF5: unsupported fractal heap indirect block version".to_string());
    }
    let owner = h5.offset_at(block, 5)?;
    if owner != heap_addr {
        return Err("HDF5: fractal heap indirect block owner mismatch".to_string());
    }
    let block_off_pos = 5usize + h5.offset_size;
    let _block_off = read_uint_le(block, block_off_pos, heap.heap_off_size)?;
    let checksum_pos = block_len - 4;
    let stored = read_u32_le(block, checksum_pos)?;
    let computed = checksum_lookup3(&block[..checksum_pos], 0);
    if stored != computed {
        return Err("HDF5: fractal heap indirect block checksum mismatch".to_string());
    }
    let entry_idx = row * width + col;
    let entry_pos = prefix
        .checked_add(
            entry_idx
                .checked_mul(h5.offset_size)
                .ok_or_else(|| "HDF5: fractal heap entry overflow".to_string())?,
        )
        .ok_or_else(|| "HDF5: fractal heap entry overflow".to_string())?;
    let child_addr = h5.offset_at(block, entry_pos)?;
    if h5.is_undefined(child_addr) {
        return Err("HDF5: fractal heap child block address is undefined".to_string());
    }
    let child_block_off = row_off
        .checked_add(
            (col as u64)
                .checked_mul(block_size)
                .ok_or_else(|| "HDF5: fractal heap child offset overflow".to_string())?,
        )
        .ok_or_else(|| "HDF5: fractal heap child offset overflow".to_string())?;
    Ok((child_addr, child_block_off, block_size))
}

fn read_fractal_heap_object(
    h5: &Hdf5<'_>,
    heap: &FractalHeapHeader,
    heap_addr: u64,
    heap_id: &[u8],
) -> Result<Vec<u8>, String> {
    if heap_id.is_empty() || heap_id.len() < heap.id_len {
        return Err("HDF5: truncated fractal heap ID".to_string());
    }
    let flags = heap_id[0];
    if flags & 0xc0 != 0 {
        return Err("HDF5: unsupported fractal heap ID version".to_string());
    }
    match flags & 0x30 {
        0 => {
            let needed = 1usize
                .checked_add(heap.heap_off_size)
                .and_then(|value| value.checked_add(heap.length_size))
                .ok_or_else(|| "HDF5: fractal heap ID width overflow".to_string())?;
            if heap_id.len() < needed {
                return Err("HDF5: truncated managed fractal heap ID".to_string());
            }
            let object_offset = read_uint_le(heap_id, 1, heap.heap_off_size)?;
            let object_length = read_uint_le(heap_id, 1 + heap.heap_off_size, heap.length_size)?;
            if object_length == 0 || object_length > MAX_HEAP_OBJECT_BYTES as u64 {
                return Err("HDF5: unsupported fractal heap object length".to_string());
            }
            if object_offset > heap.man_size && heap.man_size != 0 {
                return Err("HDF5: fractal heap object offset is out of range".to_string());
            }
            if heap.curr_root_rows == 0 {
                read_fractal_direct_object(
                    h5,
                    heap,
                    heap_addr,
                    heap.table_addr,
                    0,
                    heap.start_block_size,
                    object_offset,
                    object_length,
                )
            } else {
                let (block_addr, block_off, block_size) =
                    read_fractal_indirect_direct_child(h5, heap, heap_addr, object_offset)?;
                read_fractal_direct_object(
                    h5,
                    heap,
                    heap_addr,
                    block_addr,
                    block_off,
                    block_size,
                    object_offset,
                    object_length,
                )
            }
        }
        2 => {
            if heap.id_len <= 18 {
                let length = usize::from(flags & 0x0f) + 1;
                heap_id
                    .get(1..1usize.saturating_add(length))
                    .map(|slice| slice.to_vec())
                    .ok_or_else(|| "HDF5: truncated tiny fractal heap ID".to_string())
            } else {
                let low = *heap_id
                    .get(1)
                    .ok_or_else(|| "HDF5: truncated tiny fractal heap ID".to_string())?;
                let length = ((usize::from(flags & 0x0f) << 8) | usize::from(low)) + 1;
                heap_id
                    .get(2..2usize.saturating_add(length))
                    .map(|slice| slice.to_vec())
                    .ok_or_else(|| "HDF5: truncated tiny fractal heap ID".to_string())
            }
        }
        1 => Err("HDF5: huge fractal heap objects are unsupported".to_string()),
        _ => Err("HDF5: reserved fractal heap ID type".to_string()),
    }
}

fn decode_dense_group_links(
    h5: &Hdf5<'_>,
    accumulator: &mut ObjectAccumulator,
) -> Result<bool, String> {
    let Some(link_info) = accumulator.link_info.as_ref() else {
        return Ok(false);
    };
    let Some(heap_addr) = link_info
        .get("fractal_heap_address")
        .and_then(Value::as_u64)
    else {
        return Ok(false);
    };
    if h5.is_undefined(heap_addr) {
        return Ok(false);
    }
    let heap = parse_fractal_heap_header(h5, heap_addr)?;
    let mut index_kind = 0u8;
    let mut btree_addr = link_info
        .get("name_btree_address")
        .and_then(Value::as_u64)
        .filter(|address| !h5.is_undefined(*address));
    if btree_addr.is_some() {
        index_kind = 5;
    } else {
        btree_addr = link_info
            .get("creation_order_btree_address")
            .and_then(Value::as_u64)
            .filter(|address| !h5.is_undefined(*address));
        if btree_addr.is_some() {
            index_kind = 6;
        }
    }
    let Some(btree_addr) = btree_addr else {
        return Err("HDF5: dense group has no link index B-tree".to_string());
    };
    let allowed: &[u8] = match index_kind {
        5 => &[5],
        6 => &[6],
        _ => &[5, 6],
    };
    let (header, records, truncated) =
        collect_v2_btree_records(h5, btree_addr, allowed, MAX_LINKS)?;
    if truncated {
        accumulator.links_truncated = true;
    }
    let id_offset = match header.type_id {
        5 => 4usize,
        6 => 8usize,
        other => return Err(format!("HDF5: unsupported dense link index type {other}")),
    };
    let mut links = Vec::new();
    for record in records {
        if accumulator.links.len() + links.len() >= MAX_LINKS {
            accumulator.links_truncated = true;
            break;
        }
        let id_end = id_offset
            .checked_add(7)
            .ok_or_else(|| "HDF5: dense link record overflow".to_string())?;
        if record.len() < id_end {
            return Err("HDF5: truncated dense link B-tree record".to_string());
        }
        let id_slice = record
            .get(id_offset..id_end)
            .ok_or_else(|| "HDF5: truncated dense link heap ID".to_string())?;
        let object = read_fractal_heap_object(h5, &heap, heap_addr, id_slice)?;
        let link = parse_link_message(h5, &object)?;
        links.push(link);
    }
    for link in links {
        push_accumulated_link(accumulator, link);
    }
    Ok(true)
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
            let (pipeline, specs) = parse_filter_pipeline(data)?;
            accumulator.filter_pipeline = Some(pipeline);
            accumulator.filter_specs = Some(specs);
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
        filter_specs: None,
        link_info: None,
        symbol_table: None,
        links_decode_error: None,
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
    if accumulator.link_info.is_some() {
        match decode_dense_group_links(&*h5, &mut accumulator) {
            Ok(decoded) => {
                if decoded {
                    h5.dense_links_decoded = true;
                }
            }
            Err(error) => {
                accumulator.links_decode_error.get_or_insert(error);
                accumulator.links_truncated = true;
            }
        }
    }
    if accumulator.symbol_table.is_some() {
        match decode_old_style_group_links(&*h5, &mut accumulator) {
            Ok(decoded) => {
                if decoded {
                    h5.old_style_group_entries_decoded = true;
                }
            }
            Err(error) => {
                accumulator.links_decode_error.get_or_insert(error);
                accumulator.links_truncated = true;
            }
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
    if accumulator.dataspace_info.is_some() && accumulator.datatype_info.is_some() {
        let built = if let (Some(dataspace), Some(datatype), Some(layout)) = (
            accumulator.dataspace_info.as_ref(),
            accumulator.datatype_info.as_ref(),
            accumulator.layout_storage.as_ref(),
        ) {
            match layout {
                LayoutStorage::Compact(_) | LayoutStorage::Contiguous { .. } => {
                    Some((build_dataset_data(h5, &accumulator), true))
                }
                LayoutStorage::Chunked(chunk_layout) => build_chunked_dataset_data(
                    h5,
                    dataspace,
                    datatype,
                    chunk_layout,
                    accumulator.filter_specs.as_deref().unwrap_or(&[]),
                ),
                LayoutStorage::None => None,
            }
        } else {
            None
        };
        if let Some((dataset_data, decoded_ok)) = built {
            if decoded_ok {
                if let Some(Value::Object(layout_json)) = accumulator.data_layout.as_mut() {
                    layout_json.insert("data_decoded".to_string(), Value::Bool(true));
                }
                if let Some(Value::Object(layout_json)) = header_object.get_mut("data_layout") {
                    layout_json.insert("data_decoded".to_string(), Value::Bool(true));
                }
            }
            header_object.insert("dataset_data".to_string(), dataset_data);
        }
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
    if let Some(error) = &accumulator.links_decode_error {
        header_object.insert(
            "links_decode_error".to_string(),
            Value::String(error.clone()),
        );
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
        dense_links_decoded: false,
        old_style_group_entries_decoded: false,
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
            "dense_links_decoded": h5.dense_links_decoded,
            "old_style_group_entries_decoded": h5.old_style_group_entries_decoded,
        }),
    );
    Ok(Value::Object(output))
}

const MAX_MESSAGE_DATA: usize = 1024 * 1024;

#[cfg(test)]
#[path = "../../tests/unit/diff/hdf5.rs"]
mod tests;
