//! Bounded semantic parsers for disk/image container formats.
//!
//! The parsers intentionally focus on metadata, tables and bounded directory
//! entries rather than full file extraction. All offsets and lengths are
//! validated with checked arithmetic before slicing, and every loop is capped.

use crate::diff::structured;
use crate::model::FileKind;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

const MAX_DESCRIPTOR_TEXT_BYTES: usize = 1024 * 1024;

fn read_slice(data: &[u8], offset: usize, len: usize) -> Option<&[u8]> {
    let end = offset.checked_add(len)?;
    data.get(offset..end)
}

fn read_u8(data: &[u8], offset: usize) -> Option<u8> {
    data.get(offset).copied()
}

fn read_u16_le(data: &[u8], offset: usize) -> Option<u16> {
    let bytes: [u8; 2] = read_slice(data, offset, 2)?.try_into().ok()?;
    Some(u16::from_le_bytes(bytes))
}

fn read_u32_le(data: &[u8], offset: usize) -> Option<u32> {
    let bytes: [u8; 4] = read_slice(data, offset, 4)?.try_into().ok()?;
    Some(u32::from_le_bytes(bytes))
}

fn read_u64_le(data: &[u8], offset: usize) -> Option<u64> {
    let bytes: [u8; 8] = read_slice(data, offset, 8)?.try_into().ok()?;
    Some(u64::from_le_bytes(bytes))
}

fn read_u16_be(data: &[u8], offset: usize) -> Option<u16> {
    let bytes: [u8; 2] = read_slice(data, offset, 2)?.try_into().ok()?;
    Some(u16::from_be_bytes(bytes))
}

fn read_u32_be(data: &[u8], offset: usize) -> Option<u32> {
    let bytes: [u8; 4] = read_slice(data, offset, 4)?.try_into().ok()?;
    Some(u32::from_be_bytes(bytes))
}

fn read_u64_be(data: &[u8], offset: usize) -> Option<u64> {
    let bytes: [u8; 8] = read_slice(data, offset, 8)?.try_into().ok()?;
    Some(u64::from_be_bytes(bytes))
}

fn hex_bytes(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len().saturating_mul(2));
    for &byte in bytes {
        out.push(char::from(HEX[usize::from(byte >> 4)]));
        out.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    out
}

fn sha256_hex(data: &[u8]) -> String {
    hex_bytes(&Sha256::digest(data))
}

fn format_uuid_be(raw: &[u8]) -> String {
    let Some(b) = raw.get(..16) else {
        return hex_bytes(raw);
    };
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0],
        b[1],
        b[2],
        b[3],
        b[4],
        b[5],
        b[6],
        b[7],
        b[8],
        b[9],
        b[10],
        b[11],
        b[12],
        b[13],
        b[14],
        b[15]
    )
}

/// Formats a 16-byte Microsoft GUID stored with little-endian Data1/2/3.
fn format_guid_le(raw: &[u8]) -> String {
    let Some(b) = raw.get(..16) else {
        return hex_bytes(raw);
    };
    let d1 = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
    let d2 = u16::from_le_bytes([b[4], b[5]]);
    let d3 = u16::from_le_bytes([b[6], b[7]]);
    format!(
        "{d1:08x}-{d2:04x}-{d3:04x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]
    )
}

fn decode_utf16_lossy(bytes: &[u8], little_endian: bool) -> String {
    let usable = bytes.len() & !1;
    let mut units = Vec::with_capacity(usable / 2);
    for pair in bytes[..usable].as_chunks::<2>().0 {
        let unit = if little_endian {
            u16::from_le_bytes([pair[0], pair[1]])
        } else {
            u16::from_be_bytes([pair[0], pair[1]])
        };
        units.push(unit);
    }
    let decoded = String::from_utf16_lossy(&units);
    decoded.trim_end_matches('\0').to_string()
}

fn decode_fixed_string(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).trim().to_string()
}

fn parse_u64_text(text: &str) -> Option<u64> {
    let text = text.trim();
    if let Some(hex) = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        u64::from_str_radix(hex, 16).ok()
    } else {
        text.parse().ok()
    }
}

const fn crc32_table(polynomial: u32) -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut index = 0usize;
    while index < 256 {
        let mut value = index as u32;
        let mut bit = 0;
        while bit < 8 {
            value = if value & 1 != 0 {
                (value >> 1) ^ polynomial
            } else {
                value >> 1
            };
            bit += 1;
        }
        table[index] = value;
        index += 1;
    }
    table
}

const CRC32C_TABLE: [u32; 256] = crc32_table(0x82f6_3b78);
const CRC32_IEEE_TABLE: [u32; 256] = crc32_table(0xedb8_8320);

fn crc32c_feed(mut crc: u32, data: &[u8]) -> u32 {
    for &byte in data {
        let index = usize::from(((crc ^ u32::from(byte)) & 0xff) as u8);
        crc = (crc >> 8) ^ CRC32C_TABLE[index];
    }
    crc
}

/// CRC-32C over a structure whose 4-byte checksum field starts at byte 4 and
/// is treated as zero, matching the VHDX header/region-table checksum.
fn vhdx_checksum(data: &[u8]) -> Option<u32> {
    if data.len() < 8 {
        return None;
    }
    let mut crc = 0xffff_ffffu32;
    crc = crc32c_feed(crc, &data[..4]);
    crc = crc32c_feed(crc, &[0, 0, 0, 0]);
    crc = crc32c_feed(crc, &data[8..]);
    Some(!crc)
}

fn crc32_ieee_feed(mut crc: u32, data: &[u8]) -> u32 {
    for &byte in data {
        let index = usize::from(((crc ^ u32::from(byte)) & 0xff) as u8);
        crc = (crc >> 8) ^ CRC32_IEEE_TABLE[index];
    }
    crc
}

// ===========================================================================
// WIM / ESD
// ===========================================================================

const WIM_HEADER_SIZE: usize = 208;
const WIM_BLOB_ENTRY_SIZE: usize = 50;
const MAX_WIM_XML_BYTES: u64 = 8 * 1024 * 1024;
const MAX_WIM_BLOB_TABLE_BYTES: u64 = 8 * 1024 * 1024;
const MAX_WIM_RESOURCE_ENTRIES: usize = 4096;
const MAX_WIM_IMAGES: usize = 4096;
const WIM_SOLID_RESOURCE_MAGIC: u64 = 0x1_0000_0000;

#[derive(Clone, Copy)]
struct WimReshdr {
    size_in_wim: u64,
    flags: u8,
    offset: u64,
    uncompressed_size: u64,
}

impl WimReshdr {
    fn parse(data: &[u8], offset: usize) -> Option<Self> {
        let size_and_flags = read_u64_le(data, offset)?;
        let small_offset = offset.checked_add(8)?;
        let uncompressed_offset = offset.checked_add(16)?;
        Some(Self {
            size_in_wim: size_and_flags & 0x00ff_ffff_ffff_ffff,
            flags: ((size_and_flags >> 56) & 0xff) as u8,
            offset: read_u64_le(data, small_offset)?,
            uncompressed_size: read_u64_le(data, uncompressed_offset)?,
        })
    }

    fn compressed(self) -> bool {
        self.flags & 0x04 != 0
    }

    fn metadata(self) -> bool {
        self.flags & 0x02 != 0
    }

    fn solid(self) -> bool {
        self.flags & 0x10 != 0
    }

    fn free(self) -> bool {
        self.flags & 0x01 != 0
    }

    fn spanned(self) -> bool {
        self.flags & 0x08 != 0
    }

    fn to_json(self) -> Value {
        json!({
            "size_in_wim": self.size_in_wim,
            "uncompressed_size": self.uncompressed_size,
            "offset": self.offset,
            "flags": self.flags,
            "compressed": self.compressed(),
            "metadata": self.metadata(),
            "solid": self.solid(),
            "free": self.free(),
            "spanned": self.spanned(),
        })
    }
}

fn validate_wim_range(label: &str, reshdr: WimReshdr, file_len: u64) -> Result<(), String> {
    if reshdr.size_in_wim == 0 && reshdr.offset == 0 {
        return Ok(());
    }
    let end = reshdr
        .offset
        .checked_add(reshdr.size_in_wim)
        .ok_or_else(|| format!("wim: {label} resource range overflows"))?;
    if end > file_len {
        return Err(format!(
            "wim: {label} resource range {}+{} exceeds the {file_len} byte file",
            reshdr.offset, reshdr.size_in_wim
        ));
    }
    Ok(())
}

fn wim_flag_names(flags: u32) -> Vec<Value> {
    const NAMES: [(u32, &str); 11] = [
        (0x0000_0001, "reserved"),
        (0x0000_0002, "compression"),
        (0x0000_0004, "readonly"),
        (0x0000_0008, "spanned"),
        (0x0000_0010, "resource_only"),
        (0x0000_0020, "metadata_only"),
        (0x0000_0040, "write_in_progress"),
        (0x0000_0080, "rp_fix"),
        (0x0002_0000, "compress_xpress"),
        (0x0004_0000, "compress_lzx"),
        (0x0008_0000, "compress_lzms"),
    ];
    let mut names = Vec::new();
    for (mask, name) in NAMES {
        if flags & mask != 0 {
            names.push(Value::String(name.to_string()));
        }
    }
    if flags & 0x0020_0000 != 0 {
        names.push(Value::String("compress_xpress2".to_string()));
    }
    names
}

pub fn parse_wim(bytes: &[u8]) -> Result<Value, String> {
    if bytes.len() < WIM_HEADER_SIZE {
        return Err("wim: file is smaller than the 208-byte header".to_string());
    }
    if read_slice(bytes, 0, 8) != Some(b"MSWIM\0\0\0".as_slice()) {
        return Err("wim: bad magic (expected MSWIM\\0\\0\\0)".to_string());
    }
    let header_size =
        read_u32_le(bytes, 8).ok_or_else(|| "wim: truncated header size".to_string())?;
    if header_size < WIM_HEADER_SIZE as u32 || header_size as usize > bytes.len() {
        return Err(format!(
            "wim: invalid header size {header_size} for {} byte file",
            bytes.len()
        ));
    }
    let version = read_u32_le(bytes, 12).ok_or_else(|| "wim: truncated version".to_string())?;
    let flags = read_u32_le(bytes, 16).ok_or_else(|| "wim: truncated flags".to_string())?;
    let chunk_size =
        read_u32_le(bytes, 20).ok_or_else(|| "wim: truncated chunk size".to_string())?;
    let guid = read_slice(bytes, 24, 16).ok_or_else(|| "wim: truncated GUID".to_string())?;
    let part_number =
        read_u16_le(bytes, 40).ok_or_else(|| "wim: truncated part number".to_string())?;
    let total_parts =
        read_u16_le(bytes, 42).ok_or_else(|| "wim: truncated total parts".to_string())?;
    let image_count =
        read_u32_le(bytes, 44).ok_or_else(|| "wim: truncated image count".to_string())?;
    if image_count as usize > MAX_WIM_IMAGES {
        return Err(format!(
            "wim: image count {image_count} exceeds the {MAX_WIM_IMAGES} image limit"
        ));
    }
    let blob_table = WimReshdr::parse(bytes, 48)
        .ok_or_else(|| "wim: truncated blob table resource header".to_string())?;
    let xml_reshdr = WimReshdr::parse(bytes, 72)
        .ok_or_else(|| "wim: truncated XML resource header".to_string())?;
    let boot_metadata = WimReshdr::parse(bytes, 96)
        .ok_or_else(|| "wim: truncated boot metadata resource header".to_string())?;
    let boot_index =
        read_u32_le(bytes, 120).ok_or_else(|| "wim: truncated boot index".to_string())?;
    let integrity_table = WimReshdr::parse(bytes, 124)
        .ok_or_else(|| "wim: truncated integrity table resource header".to_string())?;

    let file_len = bytes.len() as u64;
    validate_wim_range("blob table", blob_table, file_len)?;
    validate_wim_range("XML metadata", xml_reshdr, file_len)?;
    validate_wim_range("boot metadata", boot_metadata, file_len)?;
    validate_wim_range("integrity table", integrity_table, file_len)?;

    let compression = if flags & 0x0008_0000 != 0 {
        "lzms"
    } else if flags & 0x0004_0000 != 0 {
        "lzx"
    } else if flags & 0x0002_0000 != 0 || flags & 0x0020_0000 != 0 {
        "xpress"
    } else if flags & 0x0000_0002 != 0 {
        "unknown"
    } else {
        "none"
    };
    let esd = compression == "lzms";

    let resources = parse_wim_blob_table(bytes, blob_table, file_len)?;
    let (xml_info, images) = parse_wim_xml(bytes, xml_reshdr);

    let mut out = Map::new();
    out.insert("format".to_string(), Value::String("wim".to_string()));
    out.insert("esd".to_string(), Value::Bool(esd));
    out.insert("version".to_string(), json!(version));
    out.insert("header_size".to_string(), json!(header_size));
    out.insert("flags".to_string(), json!(flags));
    out.insert(
        "flag_names".to_string(),
        Value::Array(wim_flag_names(flags)),
    );
    out.insert(
        "compression".to_string(),
        Value::String(compression.to_string()),
    );
    out.insert("chunk_size".to_string(), json!(chunk_size));
    out.insert("guid".to_string(), Value::String(format_guid_le(guid)));
    out.insert("part_number".to_string(), json!(part_number));
    out.insert("total_parts".to_string(), json!(total_parts));
    out.insert("image_count".to_string(), json!(image_count));
    out.insert("boot_index".to_string(), json!(boot_index));
    out.insert(
        "header_resources".to_string(),
        json!({
            "blob_table": blob_table.to_json(),
            "xml": xml_reshdr.to_json(),
            "boot_metadata": boot_metadata.to_json(),
            "integrity_table": integrity_table.to_json(),
        }),
    );
    out.insert("resources".to_string(), resources);
    out.insert("xml".to_string(), xml_info);
    out.insert("images".to_string(), Value::Array(images));
    out.insert(
        "limitations".to_string(),
        Value::Array(vec![Value::String(
            "WIM resource payloads are not decompressed (XPRESS/LZX/LZMS); \
             only metadata and resource-table semantics are compared."
                .to_string(),
        )]),
    );
    Ok(Value::Object(out))
}

fn parse_wim_blob_table(bytes: &[u8], reshdr: WimReshdr, file_len: u64) -> Result<Value, String> {
    let mut out = Map::new();
    out.insert("offset".to_string(), json!(reshdr.offset));
    out.insert("size_in_wim".to_string(), json!(reshdr.size_in_wim));
    out.insert(
        "uncompressed_size".to_string(),
        json!(reshdr.uncompressed_size),
    );
    out.insert("compressed".to_string(), json!(reshdr.compressed()));
    if reshdr.size_in_wim == 0 && reshdr.offset == 0 {
        out.insert("present".to_string(), Value::Bool(false));
        out.insert("entry_count".to_string(), json!(0));
        out.insert("entries".to_string(), Value::Array(Vec::new()));
        out.insert("entries_truncated".to_string(), Value::Bool(false));
        return Ok(Value::Object(out));
    }
    out.insert("present".to_string(), Value::Bool(true));
    if reshdr.compressed() || reshdr.size_in_wim != reshdr.uncompressed_size {
        out.insert("entries".to_string(), Value::Array(Vec::new()));
        out.insert("entries_truncated".to_string(), Value::Bool(false));
        out.insert("entry_count".to_string(), Value::Null);
        out.insert(
            "error".to_string(),
            Value::String(
                "blob table is compressed or has mismatched sizes; entries not decoded".to_string(),
            ),
        );
        return Ok(Value::Object(out));
    }
    if reshdr.uncompressed_size > MAX_WIM_BLOB_TABLE_BYTES {
        out.insert("entries".to_string(), Value::Array(Vec::new()));
        out.insert("entries_truncated".to_string(), Value::Bool(true));
        out.insert("entry_count".to_string(), Value::Null);
        out.insert(
            "error".to_string(),
            Value::String(format!(
                "blob table ({} bytes) exceeds the {MAX_WIM_BLOB_TABLE_BYTES} byte limit",
                reshdr.uncompressed_size
            )),
        );
        return Ok(Value::Object(out));
    }
    let start = usize::try_from(reshdr.offset)
        .map_err(|_| "wim: blob table offset exceeds addressable memory".to_string())?;
    let length = usize::try_from(reshdr.uncompressed_size)
        .map_err(|_| "wim: blob table size exceeds addressable memory".to_string())?;
    let table = read_slice(bytes, start, length)
        .ok_or_else(|| "wim: blob table range exceeds the file".to_string())?;
    if table.len() % WIM_BLOB_ENTRY_SIZE != 0 {
        return Err(format!(
            "wim: blob table size {} is not a multiple of {WIM_BLOB_ENTRY_SIZE}",
            table.len()
        ));
    }
    let entry_count = table.len() / WIM_BLOB_ENTRY_SIZE;
    out.insert("entry_count".to_string(), json!(entry_count));
    out.insert("table_sha256".to_string(), Value::String(sha256_hex(table)));

    let mut entries = Vec::new();
    let mut metadata_entries = 0u64;
    let mut compressed_entries = 0u64;
    let mut solid_entries = 0u64;
    let mut free_entries = 0u64;
    let mut spanned_entries = 0u64;
    let mut referenced_entries = 0u64;
    let mut zero_hash_entries = 0u64;
    let mut out_of_range_entries = 0u64;
    let mut total_size_in_wim = 0u64;
    let mut total_uncompressed_size = 0u64;
    let mut hashes: BTreeSet<[u8; 20]> = BTreeSet::new();

    for index in 0..entry_count {
        let entry_offset = index * WIM_BLOB_ENTRY_SIZE;
        let entry = &table[entry_offset..entry_offset + WIM_BLOB_ENTRY_SIZE];
        let entry_reshdr = WimReshdr::parse(entry, 0)
            .ok_or_else(|| "wim: truncated blob table entry".to_string())?;
        let part_number =
            read_u16_le(entry, 24).ok_or_else(|| "wim: truncated blob entry part".to_string())?;
        let ref_count = read_u32_le(entry, 26)
            .ok_or_else(|| "wim: truncated blob entry refcount".to_string())?;
        let hash = read_slice(entry, 30, 20)
            .ok_or_else(|| "wim: truncated blob entry hash".to_string())?;

        if entry_reshdr.metadata() {
            metadata_entries += 1;
        }
        if entry_reshdr.compressed() {
            compressed_entries += 1;
        }
        if entry_reshdr.solid() {
            solid_entries += 1;
        }
        if entry_reshdr.free() {
            free_entries += 1;
        }
        if entry_reshdr.spanned() {
            spanned_entries += 1;
        }
        if ref_count != 0 {
            referenced_entries += 1;
        }
        total_size_in_wim = total_size_in_wim.saturating_add(entry_reshdr.size_in_wim);
        total_uncompressed_size =
            total_uncompressed_size.saturating_add(entry_reshdr.uncompressed_size);
        let mut hash_array = [0u8; 20];
        hash_array.copy_from_slice(hash);
        let zero_hash = hash_array.iter().all(|&byte| byte == 0);
        if zero_hash {
            zero_hash_entries += 1;
        } else {
            hashes.insert(hash_array);
        }
        let is_solid_resource_marker =
            entry_reshdr.solid() && entry_reshdr.uncompressed_size == WIM_SOLID_RESOURCE_MAGIC;
        if !entry_reshdr.solid()
            && entry_reshdr.size_in_wim != 0
            && validate_wim_range("blob entry", entry_reshdr, file_len).is_err()
        {
            out_of_range_entries += 1;
        }
        if entries.len() < MAX_WIM_RESOURCE_ENTRIES {
            entries.push(json!({
                "index": index,
                "offset": entry_reshdr.offset,
                "size_in_wim": entry_reshdr.size_in_wim,
                "uncompressed_size": entry_reshdr.uncompressed_size,
                "flags": entry_reshdr.flags,
                "metadata": entry_reshdr.metadata(),
                "compressed": entry_reshdr.compressed(),
                "solid": entry_reshdr.solid(),
                "solid_resource": is_solid_resource_marker,
                "free": entry_reshdr.free(),
                "spanned": entry_reshdr.spanned(),
                "part_number": part_number,
                "ref_count": ref_count,
                "sha1": hex_bytes(hash),
            }));
        }
    }

    let mut hash_set = Sha256::new();
    for hash in &hashes {
        hash_set.update(hash);
    }
    out.insert(
        "summary".to_string(),
        json!({
            "total_entries": entry_count,
            "metadata_entries": metadata_entries,
            "compressed_entries": compressed_entries,
            "solid_entries": solid_entries,
            "free_entries": free_entries,
            "spanned_entries": spanned_entries,
            "referenced_entries": referenced_entries,
            "zero_hash_entries": zero_hash_entries,
            "unique_hashes": hashes.len(),
            "hash_set_sha256": hex_bytes(&hash_set.finalize()),
            "total_size_in_wim": total_size_in_wim,
            "total_uncompressed_size": total_uncompressed_size,
            "out_of_range_entries": out_of_range_entries,
        }),
    );
    out.insert(
        "entries_truncated".to_string(),
        Value::Bool(entry_count > entries.len()),
    );
    out.insert("entries".to_string(), Value::Array(entries));
    Ok(Value::Object(out))
}

fn parse_wim_xml(bytes: &[u8], reshdr: WimReshdr) -> (Value, Vec<Value>) {
    let mut info = Map::new();
    info.insert("offset".to_string(), json!(reshdr.offset));
    info.insert("size_in_wim".to_string(), json!(reshdr.size_in_wim));
    info.insert(
        "uncompressed_size".to_string(),
        json!(reshdr.uncompressed_size),
    );
    info.insert("compressed".to_string(), json!(reshdr.compressed()));
    let present = !(reshdr.size_in_wim == 0 && reshdr.offset == 0);
    info.insert("present".to_string(), Value::Bool(present));
    if !present {
        info.insert(
            "error".to_string(),
            Value::String("WIM has no XML metadata resource".to_string()),
        );
        return (Value::Object(info), Vec::new());
    }
    if reshdr.compressed() || reshdr.size_in_wim != reshdr.uncompressed_size {
        info.insert(
            "error".to_string(),
            Value::String(
                "XML metadata is compressed or has mismatched sizes; not decoded".to_string(),
            ),
        );
        return (Value::Object(info), Vec::new());
    }
    if reshdr.uncompressed_size > MAX_WIM_XML_BYTES {
        info.insert(
            "error".to_string(),
            Value::String(format!(
                "XML metadata ({} bytes) exceeds the {MAX_WIM_XML_BYTES} byte limit",
                reshdr.uncompressed_size
            )),
        );
        return (Value::Object(info), Vec::new());
    }
    let (Ok(start), Ok(length)) = (
        usize::try_from(reshdr.offset),
        usize::try_from(reshdr.uncompressed_size),
    ) else {
        info.insert(
            "error".to_string(),
            Value::String("XML metadata offset/size exceeds addressable memory".to_string()),
        );
        return (Value::Object(info), Vec::new());
    };
    let Some(xml_bytes) = read_slice(bytes, start, length) else {
        info.insert(
            "error".to_string(),
            Value::String("XML metadata range exceeds the WIM file".to_string()),
        );
        return (Value::Object(info), Vec::new());
    };
    let (text, encoding) = match decode_wim_xml(xml_bytes) {
        Ok(decoded) => decoded,
        Err(error) => {
            info.insert("error".to_string(), Value::String(error));
            return (Value::Object(info), Vec::new());
        }
    };
    info.insert("encoding".to_string(), Value::String(encoding.to_string()));
    let document = match structured::parse_structured(FileKind::Xml, text.as_bytes()) {
        Ok(value) => value,
        Err(error) => {
            info.insert(
                "error".to_string(),
                Value::String(format!("XML parse error: {error}")),
            );
            return (Value::Object(info), Vec::new());
        }
    };
    let images = extract_wim_images(&document);
    info.insert("image_entries".to_string(), json!(images.len()));
    (Value::Object(info), images)
}

fn decode_wim_xml(data: &[u8]) -> Result<(String, &'static str), String> {
    let data = data.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(data);
    if data.starts_with(b"<?xml") || data.starts_with(b"<WIM") || data.starts_with(b"<wim") {
        return Ok((
            String::from_utf8_lossy(data)
                .trim_end_matches('\0')
                .to_string(),
            "utf-8",
        ));
    }
    if let Some(rest) = data.strip_prefix(&[0xFF, 0xFE]) {
        return decode_wim_utf16(rest, true);
    }
    if let Some(rest) = data.strip_prefix(&[0xFE, 0xFF]) {
        return decode_wim_utf16(rest, false);
    }
    if data.is_empty() {
        return Err("empty WIM XML metadata".to_string());
    }
    if data.len().is_multiple_of(2) {
        return decode_wim_utf16(data, true);
    }
    Ok((
        String::from_utf8_lossy(data)
            .trim_end_matches('\0')
            .to_string(),
        "utf-8",
    ))
}

fn decode_wim_utf16(data: &[u8], little_endian: bool) -> Result<(String, &'static str), String> {
    if !data.len().is_multiple_of(2) {
        return Err("odd-length UTF-16 WIM XML metadata".to_string());
    }
    let text = decode_utf16_lossy(data, little_endian);
    Ok((
        text,
        if little_endian {
            "utf-16le"
        } else {
            "utf-16be"
        },
    ))
}

fn xml_children(value: &Value) -> &[Value] {
    value
        .get("children")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

fn xml_child<'a>(value: &'a Value, name: &str) -> Option<&'a Value> {
    xml_children(value)
        .iter()
        .find(|child| child.get("name").and_then(Value::as_str) == Some(name))
}

fn xml_text(value: &Value) -> Option<&str> {
    value
        .get("text")
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
}

fn xml_child_text<'a>(value: &'a Value, name: &str) -> Option<&'a str> {
    xml_child(value, name).and_then(xml_text)
}

fn extract_wim_images(document: &Value) -> Vec<Value> {
    let mut images = Vec::new();
    for node in xml_children(document) {
        if node.get("name").and_then(Value::as_str) != Some("IMAGE") {
            continue;
        }
        if images.len() >= MAX_WIM_IMAGES {
            break;
        }
        let mut image = Map::new();
        let index_text = node
            .get("attributes")
            .and_then(Value::as_object)
            .and_then(|attributes| attributes.get("INDEX"))
            .and_then(Value::as_str);
        let index = index_text
            .and_then(parse_u64_text)
            .unwrap_or((images.len() + 1) as u64);
        image.insert("index".to_string(), json!(index));
        for (key, tag) in [
            ("name", "NAME"),
            ("description", "DESCRIPTION"),
            ("display_name", "DISPLAYNAME"),
            ("display_description", "DISPLAYDESCRIPTION"),
        ] {
            if let Some(text) = xml_child_text(node, tag) {
                image.insert(key.to_string(), Value::String(text.to_string()));
            }
        }
        for (key, tag) in [
            ("directory_count", "DIRCOUNT"),
            ("file_count", "FILECOUNT"),
            ("total_bytes", "TOTALBYTES"),
            ("hardlink_bytes", "HARDLINKBYTES"),
            ("compressed_bytes", "COMPRESSEDBYTES"),
        ] {
            if let Some(text) = xml_child_text(node, tag) {
                let value = parse_u64_text(text)
                    .map(|number| json!(number))
                    .unwrap_or_else(|| Value::String(text.to_string()));
                image.insert(key.to_string(), value);
            }
        }
        for (key, tag) in [
            ("creation_time", "CREATIONTIME"),
            ("last_modification_time", "LASTMODIFICATIONTIME"),
        ] {
            if let Some(time_node) = xml_child(node, tag) {
                let mut time = Map::new();
                for (part_key, part_tag) in [("high", "HIGHPART"), ("low", "LOWPART")] {
                    if let Some(text) = xml_child_text(time_node, part_tag) {
                        let value = parse_u64_text(text)
                            .map(|number| json!(number))
                            .unwrap_or_else(|| Value::String(text.to_string()));
                        time.insert(part_key.to_string(), value);
                    }
                }
                if !time.is_empty() {
                    image.insert(key.to_string(), Value::Object(time));
                }
            }
        }
        if let Some(windows) = xml_child(node, "WINDOWS") {
            let mut win = Map::new();
            for (key, tag) in [
                ("architecture", "ARCH"),
                ("product_name", "PRODUCTNAME"),
                ("edition_id", "EDITIONID"),
                ("installation_type", "INSTALLATIONTYPE"),
                ("product_type", "PRODUCTTYPE"),
                ("product_suite", "PRODUCTSUITE"),
                ("system_root", "SYSTEMROOT"),
                ("hal", "HAL"),
            ] {
                if let Some(text) = xml_child_text(windows, tag) {
                    win.insert(key.to_string(), Value::String(text.to_string()));
                }
            }
            let mut languages = Vec::new();
            for child in xml_children(windows) {
                match child.get("name").and_then(Value::as_str) {
                    Some("LANGUAGE") => {
                        if let Some(text) = xml_text(child) {
                            languages.push(Value::String(text.to_string()));
                        }
                    }
                    Some("LANGUAGES") => {
                        for language in xml_children(child) {
                            if language.get("name").and_then(Value::as_str) == Some("LANGUAGE")
                                && let Some(text) = xml_text(language)
                            {
                                languages.push(Value::String(text.to_string()));
                            }
                        }
                    }
                    _ => {}
                }
            }
            if !languages.is_empty() {
                win.insert("languages".to_string(), Value::Array(languages));
            }
            if !win.is_empty() {
                image.insert("windows".to_string(), Value::Object(win));
            }
        }
        images.push(Value::Object(image));
    }
    images
}

// ===========================================================================
// VHD
// ===========================================================================

const MAX_VHD_BAT_ENTRIES: u32 = 1_048_576;

fn vhd_disk_type_name(code: u32) -> Option<&'static str> {
    match code {
        2 => Some("fixed"),
        3 => Some("dynamic"),
        4 => Some("differencing"),
        _ => None,
    }
}

fn vhd_checksum(footer: &[u8]) -> u32 {
    let mut sum = 0u32;
    for (index, &byte) in footer.iter().enumerate() {
        if !(64..68).contains(&index) {
            sum = sum.wrapping_add(u32::from(byte));
        }
    }
    !sum
}

pub fn parse_vhd(bytes: &[u8]) -> Result<Value, String> {
    if bytes.len() < 512 {
        return Err("vhd: file is smaller than the 512-byte footer".to_string());
    }
    let footer_at_start = read_slice(bytes, 0, 8) == Some(b"conectix".as_slice());
    let end_offset = bytes.len() - 512;
    let footer_at_end = read_slice(bytes, end_offset, 8) == Some(b"conectix".as_slice());
    if !footer_at_start && !footer_at_end {
        return Err("vhd: missing conectix footer".to_string());
    }
    let footer_offset = if footer_at_end { end_offset } else { 0 };
    let footer =
        read_slice(bytes, footer_offset, 512).ok_or_else(|| "vhd: truncated footer".to_string())?;
    let features =
        read_u32_be(footer, 8).ok_or_else(|| "vhd: truncated footer features".to_string())?;
    let version =
        read_u32_be(footer, 12).ok_or_else(|| "vhd: truncated footer version".to_string())?;
    if version != 0x0001_0000 {
        return Err(format!("vhd: unsupported footer version 0x{version:08x}"));
    }
    let data_offset =
        read_u64_be(footer, 16).ok_or_else(|| "vhd: truncated footer data offset".to_string())?;
    let timestamp =
        read_u32_be(footer, 24).ok_or_else(|| "vhd: truncated footer timestamp".to_string())?;
    let creator_app = decode_fixed_string(
        read_slice(footer, 28, 4).ok_or_else(|| "vhd: truncated creator app".to_string())?,
    );
    let creator_version =
        read_u32_be(footer, 32).ok_or_else(|| "vhd: truncated creator version".to_string())?;
    let creator_os = decode_fixed_string(
        read_slice(footer, 36, 4).ok_or_else(|| "vhd: truncated creator OS".to_string())?,
    );
    let original_size =
        read_u64_be(footer, 40).ok_or_else(|| "vhd: truncated original size".to_string())?;
    let current_size =
        read_u64_be(footer, 48).ok_or_else(|| "vhd: truncated current size".to_string())?;
    let cylinders = read_u16_be(footer, 56).ok_or_else(|| "vhd: truncated geometry".to_string())?;
    let heads = footer
        .get(58)
        .copied()
        .ok_or_else(|| "vhd: truncated geometry".to_string())?;
    let sectors_per_track = footer
        .get(59)
        .copied()
        .ok_or_else(|| "vhd: truncated geometry".to_string())?;
    let disk_type_code =
        read_u32_be(footer, 60).ok_or_else(|| "vhd: truncated disk type".to_string())?;
    let disk_type = vhd_disk_type_name(disk_type_code)
        .ok_or_else(|| format!("vhd: unsupported disk type {disk_type_code}"))?;
    let stored_checksum =
        read_u32_be(footer, 64).ok_or_else(|| "vhd: truncated checksum".to_string())?;
    let checksum_valid = vhd_checksum(footer) == stored_checksum;
    let unique_id =
        read_slice(footer, 68, 16).ok_or_else(|| "vhd: truncated unique id".to_string())?;
    let saved_state = footer
        .get(84)
        .copied()
        .ok_or_else(|| "vhd: truncated saved-state byte".to_string())?;

    let mut out = Map::new();
    out.insert("format".to_string(), Value::String("vhd".to_string()));
    out.insert(
        "disk_type".to_string(),
        Value::String(disk_type.to_string()),
    );
    out.insert("disk_type_code".to_string(), json!(disk_type_code));
    out.insert("version".to_string(), json!(version));
    out.insert("features".to_string(), json!(features));
    out.insert("virtual_size".to_string(), json!(current_size));
    out.insert("original_size".to_string(), json!(original_size));
    out.insert(
        "geometry".to_string(),
        json!({
            "cylinders": cylinders,
            "heads": heads,
            "sectors_per_track": sectors_per_track,
            "total_sectors": u64::from(cylinders)
                .saturating_mul(u64::from(heads))
                .saturating_mul(u64::from(sectors_per_track)),
        }),
    );
    out.insert(
        "unique_id".to_string(),
        Value::String(format_uuid_be(unique_id)),
    );
    out.insert(
        "creator".to_string(),
        json!({
            "application": creator_app,
            "version": creator_version,
            "major": (creator_version >> 16) & 0xffff,
            "minor": creator_version & 0xffff,
            "host_os": creator_os,
        }),
    );
    out.insert("timestamp".to_string(), json!(timestamp));
    out.insert("saved_state".to_string(), Value::Bool(saved_state != 0));
    out.insert(
        "footer".to_string(),
        json!({
            "offset": footer_offset,
            "at_start": footer_at_start,
            "at_end": footer_at_end,
            "checksum": stored_checksum,
            "checksum_valid": checksum_valid,
            "data_offset": data_offset,
        }),
    );

    if disk_type == "fixed" {
        out.insert("dynamic".to_string(), Value::Null);
        out.insert(
            "fixed".to_string(),
            json!({
                "data_bytes": bytes.len().saturating_sub(512),
                "footer_at_end": footer_at_end,
                "footer_at_start": footer_at_start,
            }),
        );
        return Ok(Value::Object(out));
    }

    let file_len = bytes.len() as u64;
    let header_end = data_offset
        .checked_add(1024)
        .ok_or_else(|| "vhd: dynamic header offset overflow".to_string())?;
    if header_end > file_len {
        return Err(format!(
            "vhd: dynamic header range {data_offset}..{header_end} exceeds the {file_len} byte file"
        ));
    }
    let header_offset = usize::try_from(data_offset)
        .map_err(|_| "vhd: dynamic header offset exceeds addressable memory".to_string())?;
    let header = read_slice(bytes, header_offset, 1024)
        .ok_or_else(|| "vhd: truncated dynamic header".to_string())?;
    if read_slice(header, 0, 8) != Some(b"cxsparse".as_slice()) {
        return Err("vhd: bad dynamic header magic (expected cxsparse)".to_string());
    }
    let dynamic_data_offset =
        read_u64_be(header, 8).ok_or_else(|| "vhd: truncated dynamic data offset".to_string())?;
    let table_offset =
        read_u64_be(header, 16).ok_or_else(|| "vhd: truncated BAT offset".to_string())?;
    let dynamic_version =
        read_u32_be(header, 24).ok_or_else(|| "vhd: truncated dynamic version".to_string())?;
    if dynamic_version != 0x0001_0000 {
        return Err(format!(
            "vhd: unsupported dynamic header version 0x{dynamic_version:08x}"
        ));
    }
    let max_table_entries =
        read_u32_be(header, 28).ok_or_else(|| "vhd: truncated BAT entry count".to_string())?;
    if max_table_entries > MAX_VHD_BAT_ENTRIES {
        return Err(format!(
            "vhd: BAT entry count {max_table_entries} exceeds the {MAX_VHD_BAT_ENTRIES} entry limit"
        ));
    }
    let block_size =
        read_u32_be(header, 32).ok_or_else(|| "vhd: truncated block size".to_string())?;
    if block_size < 512 || !block_size.is_power_of_two() || !block_size.is_multiple_of(512) {
        return Err(format!("vhd: invalid block size {block_size}"));
    }
    let header_checksum =
        read_u32_be(header, 36).ok_or_else(|| "vhd: truncated dynamic checksum".to_string())?;
    let mut header_for_sum = header.to_vec();
    if header_for_sum.len() >= 40 {
        header_for_sum[36..40].fill(0);
    }
    let computed_header_checksum = !header_for_sum
        .iter()
        .fold(0u32, |sum, &byte| sum.wrapping_add(u32::from(byte)));
    let header_checksum_valid = computed_header_checksum == header_checksum;
    let parent_uuid =
        read_slice(header, 40, 16).ok_or_else(|| "vhd: truncated parent UUID".to_string())?;
    let parent_timestamp =
        read_u32_be(header, 56).ok_or_else(|| "vhd: truncated parent timestamp".to_string())?;
    let parent_name_bytes =
        read_slice(header, 64, 512).ok_or_else(|| "vhd: truncated parent name".to_string())?;
    let parent_name = decode_utf16_lossy(parent_name_bytes, false);
    let mut parent_locators = Vec::new();
    for index in 0..8usize {
        let locator_offset = 576 + index * 24;
        let Some(locator) = read_slice(header, locator_offset, 24) else {
            break;
        };
        let platform_code = decode_fixed_string(&locator[..4]);
        let data_space = read_u32_be(locator, 4).unwrap_or(0);
        let data_length = read_u32_be(locator, 8).unwrap_or(0);
        let locator_data_offset = read_u64_be(locator, 16).unwrap_or(0);
        if platform_code.is_empty() && data_space == 0 && data_length == 0 {
            continue;
        }
        let in_bounds = data_length == 0
            || locator_data_offset
                .checked_add(u64::from(data_length))
                .is_some_and(|end| end <= file_len);
        parent_locators.push(json!({
            "index": index,
            "platform_code": platform_code,
            "data_space": data_space,
            "data_length": data_length,
            "data_offset": locator_data_offset,
            "in_bounds": in_bounds,
        }));
    }

    let bat_bytes = u64::from(max_table_entries)
        .checked_mul(4)
        .ok_or_else(|| "vhd: BAT size overflow".to_string())?;
    let bat_end = table_offset
        .checked_add(bat_bytes)
        .ok_or_else(|| "vhd: BAT range overflow".to_string())?;
    if bat_end > file_len {
        return Err(format!(
            "vhd: BAT range {table_offset}..{bat_end} exceeds the {file_len} byte file"
        ));
    }
    let bat_start = usize::try_from(table_offset)
        .map_err(|_| "vhd: BAT offset exceeds addressable memory".to_string())?;
    let bat_len = usize::try_from(bat_bytes)
        .map_err(|_| "vhd: BAT size exceeds addressable memory".to_string())?;
    let bat =
        read_slice(bytes, bat_start, bat_len).ok_or_else(|| "vhd: truncated BAT".to_string())?;

    let block_sectors = u64::from(block_size / 512);
    let bitmap_size = block_sectors.div_ceil(8).div_ceil(512) * 512;
    let mut allocated_blocks = 0u64;
    let mut unallocated_blocks = 0u64;
    let mut out_of_range_blocks = 0u64;
    for entry_index in 0..max_table_entries as usize {
        let entry = read_u32_be(bat, entry_index * 4)
            .ok_or_else(|| "vhd: truncated BAT entry".to_string())?;
        if entry == 0xffff_ffff {
            unallocated_blocks += 1;
            continue;
        }
        allocated_blocks += 1;
        let block_offset = u64::from(entry).checked_mul(512);
        let valid = block_offset
            .and_then(|offset| {
                offset
                    .checked_add(bitmap_size)
                    .and_then(|end| end.checked_add(u64::from(block_size)))
            })
            .is_some_and(|end| end <= file_len);
        if !valid {
            out_of_range_blocks += 1;
        }
    }

    let mut dynamic = Map::new();
    dynamic.insert("header_offset".to_string(), json!(data_offset));
    dynamic.insert("data_offset".to_string(), json!(dynamic_data_offset));
    dynamic.insert("table_offset".to_string(), json!(table_offset));
    dynamic.insert("version".to_string(), json!(dynamic_version));
    dynamic.insert("max_table_entries".to_string(), json!(max_table_entries));
    dynamic.insert("block_size".to_string(), json!(block_size));
    dynamic.insert("bitmap_size".to_string(), json!(bitmap_size));
    dynamic.insert("checksum".to_string(), json!(header_checksum));
    dynamic.insert(
        "checksum_valid".to_string(),
        Value::Bool(header_checksum_valid),
    );
    dynamic.insert(
        "parent_uuid".to_string(),
        Value::String(format_uuid_be(parent_uuid)),
    );
    dynamic.insert("parent_timestamp".to_string(), json!(parent_timestamp));
    dynamic.insert("parent_name".to_string(), Value::String(parent_name));
    dynamic.insert("parent_locators".to_string(), Value::Array(parent_locators));
    dynamic.insert(
        "bat".to_string(),
        json!({
            "table_offset": table_offset,
            "entries": max_table_entries,
            "allocated_blocks": allocated_blocks,
            "unallocated_blocks": unallocated_blocks,
            "out_of_range_blocks": out_of_range_blocks,
            "table_sha256": sha256_hex(bat),
        }),
    );
    out.insert("dynamic".to_string(), Value::Object(dynamic));
    out.insert("fixed".to_string(), Value::Null);
    Ok(Value::Object(out))
}

// ===========================================================================
// VHDX
// ===========================================================================

const VHDX_HEADER1_OFFSET: usize = 0x1_0000;
const VHDX_HEADER2_OFFSET: usize = 0x2_0000;
const VHDX_REGION1_OFFSET: usize = 0x3_0000;
const VHDX_REGION2_OFFSET: usize = 0x4_0000;
const VHDX_HEADER_BYTES: usize = 4096;
const VHDX_REGION_BYTES: usize = 65536;
const VHDX_MAX_TABLE_ENTRIES: usize = 2047;
const MAX_VHDX_BAT_SCAN_ENTRIES: u64 = 262_144;

const VHDX_BAT_GUID: [u8; 16] = [
    0x66, 0x77, 0xc2, 0x2d, 0x23, 0xf6, 0x00, 0x42, 0x9d, 0x64, 0x11, 0x5e, 0x9b, 0xfd, 0x4a, 0x08,
];
const VHDX_METADATA_GUID: [u8; 16] = [
    0x06, 0xa2, 0x7c, 0x8b, 0x90, 0x47, 0x9a, 0x4b, 0xb8, 0xfe, 0x57, 0x5f, 0x05, 0x0f, 0x88, 0x6e,
];
const VHDX_FILE_PARAMETERS_GUID: [u8; 16] = [
    0x37, 0x67, 0xa1, 0xca, 0x36, 0xfa, 0x43, 0x4d, 0xb3, 0xb6, 0x33, 0xf0, 0xaa, 0x44, 0xe7, 0x6b,
];
const VHDX_VIRTUAL_DISK_SIZE_GUID: [u8; 16] = [
    0x24, 0x42, 0xa5, 0x2f, 0x1b, 0xcd, 0x76, 0x48, 0xb2, 0x11, 0x5d, 0xbe, 0xd8, 0x3b, 0xf4, 0xb8,
];
const VHDX_PAGE83_GUID: [u8; 16] = [
    0xab, 0x12, 0xca, 0xbe, 0xe6, 0xb2, 0x23, 0x45, 0x93, 0xef, 0xc3, 0x09, 0xe0, 0x00, 0xc7, 0x46,
];
const VHDX_LOGICAL_SECTOR_GUID: [u8; 16] = [
    0x1d, 0xbf, 0x41, 0x81, 0x6f, 0xa9, 0x09, 0x47, 0xba, 0x47, 0xf2, 0x33, 0xa8, 0xfa, 0xab, 0x5f,
];
const VHDX_PHYSICAL_SECTOR_GUID: [u8; 16] = [
    0xc7, 0x48, 0xa3, 0xcd, 0x5d, 0x44, 0x71, 0x44, 0x9c, 0xc9, 0xe9, 0x88, 0x52, 0x51, 0xc5, 0x56,
];
const VHDX_PARENT_LOCATOR_GUID: [u8; 16] = [
    0x2d, 0x5f, 0xd3, 0xa8, 0x0b, 0xb3, 0x4d, 0x45, 0xab, 0xf7, 0xd3, 0xd8, 0x48, 0x34, 0xab, 0x0c,
];

fn vhdx_region_name(guid: &[u8; 16]) -> &'static str {
    if *guid == VHDX_BAT_GUID {
        "bat"
    } else if *guid == VHDX_METADATA_GUID {
        "metadata"
    } else {
        "unknown"
    }
}

fn vhdx_metadata_item_name(guid: &[u8; 16]) -> &'static str {
    if *guid == VHDX_FILE_PARAMETERS_GUID {
        "file_parameters"
    } else if *guid == VHDX_VIRTUAL_DISK_SIZE_GUID {
        "virtual_disk_size"
    } else if *guid == VHDX_LOGICAL_SECTOR_GUID {
        "logical_sector_size"
    } else if *guid == VHDX_PHYSICAL_SECTOR_GUID {
        "physical_sector_size"
    } else if *guid == VHDX_PARENT_LOCATOR_GUID {
        "parent_locator"
    } else if *guid == VHDX_PAGE83_GUID {
        "page83"
    } else {
        "unknown"
    }
}

#[derive(Clone)]
struct VhdxHeaderInfo {
    offset: usize,
    present: bool,
    checksum_valid: bool,
    sequence_number: u64,
    file_write_guid: String,
    data_write_guid: String,
    log_guid: String,
    log_version: u16,
    version: u16,
    log_length: u32,
    log_offset: u64,
}

impl VhdxHeaderInfo {
    fn to_json(&self) -> Value {
        if !self.present {
            return Value::Null;
        }
        json!({
            "offset": self.offset,
            "checksum_valid": self.checksum_valid,
            "sequence_number": self.sequence_number,
            "file_write_guid": self.file_write_guid,
            "data_write_guid": self.data_write_guid,
            "log_guid": self.log_guid,
            "log_version": self.log_version,
            "version": self.version,
            "log_length": self.log_length,
            "log_offset": self.log_offset,
        })
    }
}

fn parse_vhdx_header(bytes: &[u8], offset: usize) -> VhdxHeaderInfo {
    let Some(header) = read_slice(bytes, offset, VHDX_HEADER_BYTES) else {
        return VhdxHeaderInfo {
            offset,
            present: false,
            checksum_valid: false,
            sequence_number: 0,
            file_write_guid: String::new(),
            data_write_guid: String::new(),
            log_guid: String::new(),
            log_version: 0,
            version: 0,
            log_length: 0,
            log_offset: 0,
        };
    };
    let present = read_slice(header, 0, 4) == Some(b"head".as_slice());
    let stored_checksum = read_u32_le(header, 4).unwrap_or(0);
    let checksum_valid = present && vhdx_checksum(header) == Some(stored_checksum);
    let sequence_number = read_u64_le(header, 8).unwrap_or(0);
    let file_write_guid = read_slice(header, 16, 16)
        .map(format_guid_le)
        .unwrap_or_default();
    let data_write_guid = read_slice(header, 32, 16)
        .map(format_guid_le)
        .unwrap_or_default();
    let log_guid = read_slice(header, 48, 16)
        .map(format_guid_le)
        .unwrap_or_default();
    let log_version = read_u16_le(header, 64).unwrap_or(0);
    let version = read_u16_le(header, 66).unwrap_or(0);
    let log_length = read_u32_le(header, 68).unwrap_or(0);
    let log_offset = read_u64_le(header, 72).unwrap_or(0);
    VhdxHeaderInfo {
        offset,
        present,
        checksum_valid,
        sequence_number,
        file_write_guid,
        data_write_guid,
        log_guid,
        log_version,
        version,
        log_length,
        log_offset,
    }
}

struct VhdxRegionEntry {
    guid: [u8; 16],
    offset: u64,
    length: u32,
    required: bool,
    in_bounds: bool,
}

impl VhdxRegionEntry {
    fn to_json(&self) -> Value {
        json!({
            "guid": format_guid_le(&self.guid),
            "name": vhdx_region_name(&self.guid),
            "offset": self.offset,
            "length": self.length,
            "required": self.required,
            "in_bounds": self.in_bounds,
        })
    }
}

struct VhdxRegionTable {
    offset: usize,
    present: bool,
    checksum_valid: bool,
    entry_count: usize,
    entries: Vec<VhdxRegionEntry>,
}

fn parse_vhdx_region_table(bytes: &[u8], offset: usize, file_len: u64) -> VhdxRegionTable {
    let Some(table) = read_slice(bytes, offset, VHDX_REGION_BYTES) else {
        return VhdxRegionTable {
            offset,
            present: false,
            checksum_valid: false,
            entry_count: 0,
            entries: Vec::new(),
        };
    };
    let present = read_slice(table, 0, 4) == Some(b"regi".as_slice());
    let stored_checksum = read_u32_le(table, 4).unwrap_or(0);
    let checksum_valid = present && vhdx_checksum(table) == Some(stored_checksum);
    let raw_entry_count = read_u32_le(table, 8).unwrap_or(0) as usize;
    let mut entries = Vec::new();
    let mut entry_count = 0usize;
    if present && raw_entry_count <= VHDX_MAX_TABLE_ENTRIES {
        let needed = 16usize.saturating_add(raw_entry_count.saturating_mul(32));
        if needed <= table.len() {
            entry_count = raw_entry_count;
            for index in 0..raw_entry_count {
                let entry_offset = 16 + index * 32;
                let Some(raw_guid) = read_slice(table, entry_offset, 16) else {
                    break;
                };
                let mut guid = [0u8; 16];
                guid.copy_from_slice(raw_guid);
                let region_offset = read_u64_le(table, entry_offset + 16).unwrap_or(0);
                let length = read_u32_le(table, entry_offset + 24).unwrap_or(0);
                let required_flags = read_u32_le(table, entry_offset + 28).unwrap_or(0);
                let in_bounds = region_offset
                    .checked_add(u64::from(length))
                    .is_some_and(|end| end <= file_len);
                entries.push(VhdxRegionEntry {
                    guid,
                    offset: region_offset,
                    length,
                    required: required_flags & 1 != 0,
                    in_bounds,
                });
            }
        }
    }
    VhdxRegionTable {
        offset,
        present,
        checksum_valid,
        entry_count,
        entries,
    }
}

pub fn parse_vhdx(bytes: &[u8]) -> Result<Value, String> {
    if bytes.len() < 520 || read_slice(bytes, 0, 8) != Some(b"vhdxfile".as_slice()) {
        return Err("vhdx: bad or missing vhdxfile signature".to_string());
    }
    let file_len = bytes.len() as u64;
    let creator = decode_utf16_lossy(
        read_slice(bytes, 8, 512).ok_or_else(|| "vhdx: truncated file identifier".to_string())?,
        true,
    );
    let header1 = parse_vhdx_header(bytes, VHDX_HEADER1_OFFSET);
    let header2 = parse_vhdx_header(bytes, VHDX_HEADER2_OFFSET);
    if !header1.present && !header2.present {
        return Err("vhdx: missing header signature (head)".to_string());
    }
    let selected = match (header1.present, header2.present) {
        (true, false) => &header1,
        (false, true) => &header2,
        (true, true) => {
            if header1.checksum_valid != header2.checksum_valid {
                if header1.checksum_valid {
                    &header1
                } else {
                    &header2
                }
            } else if header1.sequence_number >= header2.sequence_number {
                &header1
            } else {
                &header2
            }
        }
        (false, false) => return Err("vhdx: missing header signature (head)".to_string()),
    };

    let region1 = parse_vhdx_region_table(bytes, VHDX_REGION1_OFFSET, file_len);
    let region2 = parse_vhdx_region_table(bytes, VHDX_REGION2_OFFSET, file_len);
    if !region1.present && !region2.present {
        return Err("vhdx: missing region table signature (regi)".to_string());
    }
    let selected_region = if region1.checksum_valid && !region2.checksum_valid {
        &region1
    } else if region2.checksum_valid && !region1.checksum_valid {
        &region2
    } else if region1.present && (!region2.present || region1.entry_count > 0) {
        &region1
    } else if region2.present {
        &region2
    } else {
        &region1
    };
    let region_entries: Vec<Value> = selected_region
        .entries
        .iter()
        .map(VhdxRegionEntry::to_json)
        .collect();
    let metadata_region = selected_region
        .entries
        .iter()
        .find(|entry| entry.guid == VHDX_METADATA_GUID);
    let bat_region = selected_region
        .entries
        .iter()
        .find(|entry| entry.guid == VHDX_BAT_GUID);

    let mut metadata = Map::new();
    metadata.insert(
        "present".to_string(),
        Value::Bool(metadata_region.is_some()),
    );
    let mut metadata_items = Vec::new();
    let mut metadata_entry_count = 0usize;
    if let Some(region) = metadata_region {
        if !region.in_bounds {
            return Err(format!(
                "vhdx: metadata region {}..{} exceeds the {file_len} byte file",
                region.offset,
                region.offset.saturating_add(u64::from(region.length))
            ));
        }
        let start = usize::try_from(region.offset)
            .map_err(|_| "vhdx: metadata region offset exceeds addressable memory".to_string())?;
        let length = usize::try_from(region.length)
            .map_err(|_| "vhdx: metadata region length exceeds addressable memory".to_string())?;
        let region_bytes = read_slice(bytes, start, length)
            .ok_or_else(|| "vhdx: truncated metadata region".to_string())?;
        if region_bytes.len() < 32 || read_slice(region_bytes, 0, 8) != Some(b"metadata".as_slice())
        {
            metadata.insert(
                "error".to_string(),
                Value::String("metadata region signature is missing or truncated".to_string()),
            );
        } else {
            let raw_count = read_u16_le(region_bytes, 10).unwrap_or(0) as usize;
            if raw_count > VHDX_MAX_TABLE_ENTRIES {
                metadata.insert(
                    "error".to_string(),
                    Value::String(format!(
                        "metadata entry count {raw_count} exceeds {VHDX_MAX_TABLE_ENTRIES}"
                    )),
                );
            } else {
                let needed = 32usize.saturating_add(raw_count.saturating_mul(32));
                if needed > region_bytes.len() {
                    metadata.insert(
                        "error".to_string(),
                        Value::String("metadata table entries extend past the region".to_string()),
                    );
                } else {
                    metadata_entry_count = raw_count;
                    for index in 0..raw_count {
                        let entry_offset = 32 + index * 32;
                        let Some(raw_guid) = read_slice(region_bytes, entry_offset, 16) else {
                            break;
                        };
                        let mut guid = [0u8; 16];
                        guid.copy_from_slice(raw_guid);
                        let item_offset = read_u32_le(region_bytes, entry_offset + 16).unwrap_or(0);
                        let item_length = read_u32_le(region_bytes, entry_offset + 20).unwrap_or(0);
                        let flags = read_u32_le(region_bytes, entry_offset + 24).unwrap_or(0);
                        let name = vhdx_metadata_item_name(&guid);
                        let item_start = usize::try_from(item_offset).ok();
                        let item_len = usize::try_from(item_length).ok();
                        let value = item_start.zip(item_len).and_then(|(item_start, item_len)| {
                            read_slice(region_bytes, item_start, item_len)
                        });
                        let in_bounds = value.is_some();
                        if let Some(item) = value {
                            match name {
                                "file_parameters" if item.len() >= 8 => {
                                    let block_size = read_u32_le(item, 0).unwrap_or(0);
                                    let file_flags = read_u32_le(item, 4).unwrap_or(0);
                                    metadata.insert("block_size".to_string(), json!(block_size));
                                    metadata.insert(
                                        "file_parameters_flags".to_string(),
                                        json!(file_flags),
                                    );
                                    metadata.insert(
                                        "leave_blocks_allocated".to_string(),
                                        Value::Bool(file_flags & 0x1 != 0),
                                    );
                                    metadata.insert(
                                        "has_parent".to_string(),
                                        Value::Bool(file_flags & 0x2 != 0),
                                    );
                                }
                                "virtual_disk_size" if item.len() >= 8 => {
                                    let size = read_u64_le(item, 0).unwrap_or(0);
                                    metadata.insert("virtual_disk_size".to_string(), json!(size));
                                }
                                "logical_sector_size" if item.len() >= 4 => {
                                    let size = read_u32_le(item, 0).unwrap_or(0);
                                    metadata.insert("logical_sector_size".to_string(), json!(size));
                                }
                                "physical_sector_size" if item.len() >= 4 => {
                                    let size = read_u32_le(item, 0).unwrap_or(0);
                                    metadata
                                        .insert("physical_sector_size".to_string(), json!(size));
                                }
                                "parent_locator" => {
                                    let text = decode_utf16_lossy(item, true);
                                    metadata
                                        .insert("parent_locator".to_string(), Value::String(text));
                                }
                                "page83" => {
                                    metadata.insert(
                                        "page83".to_string(),
                                        Value::String(hex_bytes(item)),
                                    );
                                }
                                _ => {}
                            }
                        }
                        metadata_items.push(json!({
                            "id": format_guid_le(&guid),
                            "name": name,
                            "offset": item_offset,
                            "length": item_length,
                            "flags": flags,
                            "required": flags & 0x1 != 0,
                            "virtual_disk": flags & 0x2 != 0,
                            "user": flags & 0x4 != 0,
                            "in_bounds": in_bounds,
                        }));
                    }
                }
            }
        }
    }
    metadata.insert("entry_count".to_string(), json!(metadata_entry_count));
    metadata.insert("items".to_string(), Value::Array(metadata_items));

    let mut bat = Map::new();
    bat.insert("present".to_string(), Value::Bool(bat_region.is_some()));
    if let Some(region) = bat_region {
        if !region.in_bounds {
            return Err(format!(
                "vhdx: BAT region {}..{} exceeds the {file_len} byte file",
                region.offset,
                region.offset.saturating_add(u64::from(region.length))
            ));
        }
        bat.insert("offset".to_string(), json!(region.offset));
        bat.insert("length".to_string(), json!(region.length));
        let entry_capacity = u64::from(region.length) / 8;
        bat.insert("entry_capacity".to_string(), json!(entry_capacity));
        let to_scan = entry_capacity.min(MAX_VHDX_BAT_SCAN_ENTRIES);
        let start = usize::try_from(region.offset)
            .map_err(|_| "vhdx: BAT region offset exceeds addressable memory".to_string())?;
        let scan_bytes = usize::try_from(to_scan.saturating_mul(8))
            .map_err(|_| "vhdx: BAT scan size exceeds addressable memory".to_string())?;
        if let Some(scan) = read_slice(bytes, start, scan_bytes) {
            let mut state_counts: BTreeMap<&'static str, u64> = BTreeMap::new();
            let mut out_of_range = 0u64;
            for index in 0..to_scan as usize {
                let entry = read_u64_le(scan, index * 8).unwrap_or(0);
                let state = entry & 0x7;
                let name = match state {
                    0 => "not_present",
                    1 => "undefined",
                    2 => "zero",
                    3 => "unmapped",
                    4 => "reserved_4",
                    5 => "reserved_5",
                    6 => "fully_present",
                    7 => "partially_present",
                    _ => "unknown",
                };
                *state_counts.entry(name).or_default() += 1;
                if matches!(state, 6 | 7) {
                    let file_offset = (entry >> 20) << 20;
                    if file_offset > file_len {
                        out_of_range += 1;
                    }
                }
            }
            let counts: Map<String, Value> = state_counts
                .into_iter()
                .map(|(name, count)| (name.to_string(), json!(count)))
                .collect();
            bat.insert("entries_scanned".to_string(), json!(to_scan));
            bat.insert(
                "truncated".to_string(),
                Value::Bool(to_scan < entry_capacity),
            );
            bat.insert("state_counts".to_string(), Value::Object(counts));
            bat.insert("out_of_range_entries".to_string(), json!(out_of_range));
            bat.insert("sha256".to_string(), Value::String(sha256_hex(scan)));
        }
    }

    let mut out = Map::new();
    out.insert("format".to_string(), Value::String("vhdx".to_string()));
    out.insert("creator".to_string(), Value::String(creator));
    out.insert(
        "headers".to_string(),
        json!({
            "selected_offset": selected.offset,
            "selected_checksum_valid": selected.checksum_valid,
            "selected_sequence_number": selected.sequence_number,
            "header1": header1.to_json(),
            "header2": header2.to_json(),
        }),
    );
    out.insert(
        "region_table".to_string(),
        json!({
            "selected_offset": selected_region.offset,
            "checksum_valid": selected_region.checksum_valid,
            "entry_count": selected_region.entry_count,
            "entries": region_entries,
        }),
    );
    out.insert("metadata".to_string(), Value::Object(metadata));
    out.insert("bat".to_string(), Value::Object(bat));
    Ok(Value::Object(out))
}

// ===========================================================================
// VMDK
// ===========================================================================

const MAX_VMDK_EXTENTS: usize = 4096;
const MAX_VMDK_DESCRIPTOR_FIELDS: usize = 512;
const MAX_VMDK_GD_ENTRIES: u64 = 65_536;
const MAX_VMDK_GTE_ENTRIES: u64 = 262_144;
const MAX_VMDK_BLOCK_SECTORS: u64 = 0x20_0000;

pub fn parse_vmdk(bytes: &[u8]) -> Result<Value, String> {
    if bytes.starts_with(b"KDMV") {
        return parse_vmdk_sparse(bytes);
    }
    if bytes.starts_with(b"COWD") {
        return parse_vmdk3(bytes);
    }
    let text = decode_vmdk_descriptor_bytes(bytes)?;
    if !looks_like_vmdk_descriptor(&text) {
        return Err("vmdk: not a sparse VMDK extent or disk descriptor".to_string());
    }
    let descriptor = parse_vmdk_descriptor(&text)?;
    Ok(json!({
        "format": "vmdk",
        "kind": "descriptor",
        "version": null,
        "flags": null,
        "capacity_sectors": null,
        "capacity_bytes": null,
        "grain_size_sectors": null,
        "grain_size_bytes": null,
        "descriptor": descriptor,
        "grain_summary": null,
        "limitations": [
            "Descriptor-only VMDK: external flat/sparse extent files are not read."
        ],
    }))
}

fn decode_vmdk_descriptor_bytes(bytes: &[u8]) -> Result<String, String> {
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    let capped = bytes
        .get(..bytes.len().min(MAX_DESCRIPTOR_TEXT_BYTES))
        .unwrap_or(bytes);
    let text = String::from_utf8_lossy(capped);
    Ok(text.trim_matches('\0').to_string())
}

fn looks_like_vmdk_descriptor(text: &str) -> bool {
    text.lines().any(|line| {
        let line = line.trim();
        line.starts_with("# Disk DescriptorFile")
            || line.starts_with("createType=")
            || line.starts_with("version=")
    }) && text.contains('=')
}

fn parse_vmdk_descriptor(text: &str) -> Result<Value, String> {
    let mut fields: BTreeMap<String, String> = BTreeMap::new();
    let mut extents = Vec::new();
    let mut line_count = 0usize;
    for raw_line in text.lines() {
        line_count += 1;
        if line_count > 20_000 {
            break;
        }
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(extent) = parse_vmdk_extent_line(line) {
            if extents.len() < MAX_VMDK_EXTENTS {
                extents.push(extent);
            }
            continue;
        }
        if let Some((key, value)) = line.split_once('=') {
            let key = key.trim();
            if key.is_empty() || key.len() > 256 {
                continue;
            }
            let value = unquote_vmdk_value(value.trim());
            if value.len() > 4096 {
                continue;
            }
            if fields.len() < MAX_VMDK_DESCRIPTOR_FIELDS || fields.contains_key(key) {
                fields.insert(key.to_string(), value);
            }
        }
    }
    if fields.is_empty() && extents.is_empty() {
        return Err("vmdk: descriptor contains no fields or extents".to_string());
    }
    let mut out = Map::new();
    out.insert(
        "create_type".to_string(),
        optional_string(fields.get("createType")),
    );
    out.insert("cid".to_string(), optional_hex_u32(fields.get("CID")));
    out.insert(
        "parent_cid".to_string(),
        optional_hex_u32(fields.get("parentCID")),
    );
    out.insert(
        "parent_file".to_string(),
        optional_string(fields.get("parentFileNameHint")),
    );
    out.insert(
        "version".to_string(),
        optional_string(fields.get("version")),
    );
    out.insert(
        "encoding".to_string(),
        optional_string(fields.get("encoding")),
    );
    out.insert(
        "is_native_snapshot".to_string(),
        optional_string(fields.get("isNativeSnapshot")),
    );
    out.insert(
        "geometry".to_string(),
        json!({
            "cylinders": geometry_value(fields.get("ddb.geometry.cylinders")),
            "heads": geometry_value(fields.get("ddb.geometry.heads")),
            "sectors": geometry_value(fields.get("ddb.geometry.sectors")),
        }),
    );
    out.insert(
        "adapter_type".to_string(),
        optional_string(fields.get("ddb.adapterType")),
    );
    out.insert(
        "virtual_hw_version".to_string(),
        optional_string(fields.get("ddb.virtualHWVersion")),
    );
    out.insert(
        "tools_version".to_string(),
        optional_string(fields.get("ddb.toolsVersion")),
    );
    out.insert(
        "fields".to_string(),
        Value::Object(
            fields
                .into_iter()
                .map(|(key, value)| (key, Value::String(value)))
                .collect(),
        ),
    );
    out.insert("extents".to_string(), Value::Array(extents));
    Ok(Value::Object(out))
}

fn optional_string(value: Option<&String>) -> Value {
    value
        .map(|text| Value::String(text.clone()))
        .unwrap_or(Value::Null)
}

fn optional_hex_u32(value: Option<&String>) -> Value {
    let Some(text) = value else {
        return Value::Null;
    };
    let trimmed = text
        .trim()
        .trim_start_matches("0x")
        .trim_start_matches("0X");
    u32::from_str_radix(trimmed, 16)
        .map(|number| json!(number))
        .unwrap_or(Value::Null)
}

fn geometry_value(value: Option<&String>) -> Value {
    match value {
        None => Value::Null,
        Some(text) => parse_u64_text(text)
            .map(|number| json!(number))
            .unwrap_or_else(|| Value::String(text.clone())),
    }
}

fn unquote_vmdk_value(value: &str) -> String {
    if value.len() >= 2 && value.starts_with('"') && value.ends_with('"') {
        value[1..value.len() - 1].to_string()
    } else {
        value.to_string()
    }
}

fn vmdk_tokens(line: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    for ch in line.chars() {
        if ch == '"' {
            in_quotes = !in_quotes;
            continue;
        }
        if ch.is_whitespace() && !in_quotes {
            if !current.is_empty() {
                tokens.push(std::mem::take(&mut current));
            }
        } else {
            current.push(ch);
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

fn parse_vmdk_extent_line(line: &str) -> Option<Value> {
    let tokens = vmdk_tokens(line);
    if tokens.len() < 4 {
        return None;
    }
    if !matches!(tokens[0].as_str(), "RW" | "RDONLY" | "NOACCESS") {
        return None;
    }
    let sectors = tokens[1].parse::<u64>().ok()?;
    let extent_type = tokens[2].clone();
    let file = tokens[3].clone();
    let offset = tokens.get(4).and_then(|value| value.parse::<u64>().ok());
    Some(json!({
        "access": tokens[0],
        "sectors": sectors,
        "type": extent_type,
        "file": file,
        "offset_sectors": offset,
    }))
}

fn parse_vmdk_sparse(bytes: &[u8]) -> Result<Value, String> {
    if bytes.len() < 512 {
        return Err("vmdk: sparse header is truncated".to_string());
    }
    let version =
        read_u32_le(bytes, 4).ok_or_else(|| "vmdk: truncated sparse version".to_string())?;
    if version != 1 {
        return Err(format!("vmdk: unsupported sparse header version {version}"));
    }
    let flags = read_u32_le(bytes, 8).ok_or_else(|| "vmdk: truncated flags".to_string())?;
    let capacity = read_u64_le(bytes, 12).ok_or_else(|| "vmdk: truncated capacity".to_string())?;
    let grain_size =
        read_u64_le(bytes, 20).ok_or_else(|| "vmdk: truncated grain size".to_string())?;
    let descriptor_offset_sectors =
        read_u64_le(bytes, 28).ok_or_else(|| "vmdk: truncated descriptor offset".to_string())?;
    let descriptor_size_sectors =
        read_u64_le(bytes, 36).ok_or_else(|| "vmdk: truncated descriptor size".to_string())?;
    let num_gtes_per_gt =
        read_u32_le(bytes, 44).ok_or_else(|| "vmdk: truncated GTE count".to_string())?;
    let rgd_offset_sectors =
        read_u64_le(bytes, 48).ok_or_else(|| "vmdk: truncated RGD offset".to_string())?;
    let gd_offset_sectors =
        read_u64_le(bytes, 56).ok_or_else(|| "vmdk: truncated GD offset".to_string())?;
    let overhead_sectors =
        read_u64_le(bytes, 64).ok_or_else(|| "vmdk: truncated overhead".to_string())?;
    let unclean_shutdown = read_u8(bytes, 72).unwrap_or(0);
    let compress_algorithm = read_u16_le(bytes, 77).unwrap_or(0);
    if grain_size == 0 || grain_size > MAX_VMDK_BLOCK_SECTORS {
        return Err(format!("vmdk: invalid grain size {grain_size}"));
    }
    if num_gtes_per_gt == 0 || num_gtes_per_gt > 1_048_576 {
        return Err(format!(
            "vmdk: invalid grain table entry count {num_gtes_per_gt}"
        ));
    }
    let compressed = flags & (1 << 16) != 0;
    let has_markers = flags & (1 << 17) != 0;
    let zero_grain = flags & (1 << 2) != 0;

    let file_len = bytes.len() as u64;
    let mut descriptor_info = Map::new();
    let mut descriptor = Value::Null;
    let mut descriptor_error = Value::Null;
    if descriptor_offset_sectors != 0 && descriptor_size_sectors != 0 {
        let descriptor_offset_bytes = descriptor_offset_sectors
            .checked_mul(512)
            .ok_or_else(|| "vmdk: descriptor offset overflow".to_string())?;
        let descriptor_size_bytes = descriptor_size_sectors
            .checked_mul(512)
            .ok_or_else(|| "vmdk: descriptor size overflow".to_string())?;
        let descriptor_end = descriptor_offset_bytes
            .checked_add(descriptor_size_bytes)
            .ok_or_else(|| "vmdk: descriptor range overflow".to_string())?;
        if descriptor_end > file_len {
            return Err(format!(
                "vmdk: descriptor range {descriptor_offset_bytes}..{descriptor_end} exceeds the {file_len} byte file"
            ));
        }
        let offset = usize::try_from(descriptor_offset_bytes)
            .map_err(|_| "vmdk: descriptor offset exceeds addressable memory".to_string())?;
        let length = usize::try_from(descriptor_size_bytes.min(MAX_DESCRIPTOR_TEXT_BYTES as u64))
            .map_err(|_| "vmdk: descriptor size exceeds addressable memory".to_string())?;
        if let Some(raw) = read_slice(bytes, offset, length) {
            match decode_vmdk_descriptor_bytes(raw).and_then(|text| parse_vmdk_descriptor(&text)) {
                Ok(parsed) => descriptor = parsed,
                Err(error) => descriptor_error = Value::String(error),
            }
        } else {
            descriptor_error = Value::String("embedded descriptor is truncated".to_string());
        }
        descriptor_info.insert(
            "offset_sectors".to_string(),
            json!(descriptor_offset_sectors),
        );
        descriptor_info.insert("size_sectors".to_string(), json!(descriptor_size_sectors));
        descriptor_info.insert(
            "truncated".to_string(),
            Value::Bool(descriptor_size_bytes > MAX_DESCRIPTOR_TEXT_BYTES as u64),
        );
    }
    if descriptor.is_null() {
        descriptor_info.insert("offset_sectors".to_string(), Value::Null);
        descriptor_info.insert("size_sectors".to_string(), Value::Null);
    }

    let grain_summary = summarize_vmdk_grains(
        bytes,
        capacity,
        grain_size,
        u64::from(num_gtes_per_gt),
        gd_offset_sectors,
        compressed,
        zero_grain,
        has_markers,
        file_len,
    )?;

    Ok(json!({
        "format": "vmdk",
        "kind": "sparse",
        "version": version,
        "flags": {
            "raw": flags,
            "nl_detect": flags & 0x1 != 0,
            "rgd": flags & 0x2 != 0,
            "zero_grain": zero_grain,
            "compressed": compressed,
            "has_markers": has_markers,
        },
        "capacity_sectors": capacity,
        "capacity_bytes": capacity.saturating_mul(512),
        "grain_size_sectors": grain_size,
        "grain_size_bytes": grain_size.saturating_mul(512),
        "num_gtes_per_grain_table": num_gtes_per_gt,
        "descriptor_offset_sectors": descriptor_offset_sectors,
        "descriptor_size_sectors": descriptor_size_sectors,
        "rgd_offset_sectors": rgd_offset_sectors,
        "gd_offset_sectors": gd_offset_sectors,
        "overhead_sectors": overhead_sectors,
        "unclean_shutdown": unclean_shutdown != 0,
        "compress_algorithm": compress_algorithm,
        "descriptor_info": Value::Object(descriptor_info),
        "descriptor": descriptor,
        "descriptor_error": descriptor_error,
        "grain_summary": grain_summary,
        "limitations": [
            "VMDK grain payloads are not decompressed or extracted; grain directory/grain table allocation is summarized within bounded limits."
        ],
    }))
}

#[allow(clippy::too_many_arguments)]
fn summarize_vmdk_grains(
    bytes: &[u8],
    capacity: u64,
    grain_size: u64,
    num_gtes_per_gt: u64,
    gd_offset_sectors: u64,
    compressed: bool,
    zero_grain: bool,
    has_markers: bool,
    file_len: u64,
) -> Result<Value, String> {
    let grains_per_table = grain_size
        .checked_mul(num_gtes_per_gt)
        .ok_or_else(|| "vmdk: grain table capacity overflow".to_string())?;
    let grain_tables_total = if capacity == 0 {
        0
    } else {
        capacity
            .checked_add(grains_per_table.saturating_sub(1))
            .ok_or_else(|| "vmdk: grain table count overflow".to_string())?
            / grains_per_table
    };
    let total_grains = if capacity == 0 {
        0
    } else {
        capacity
            .checked_add(grain_size.saturating_sub(1))
            .ok_or_else(|| "vmdk: grain count overflow".to_string())?
            / grain_size
    };
    let mut summary = Map::new();
    summary.insert("grain_tables_total".to_string(), json!(grain_tables_total));
    summary.insert("total_grains".to_string(), json!(total_grains));
    summary.insert(
        "grain_directory_offset_sectors".to_string(),
        json!(gd_offset_sectors),
    );

    if gd_offset_sectors == u64::MAX {
        summary.insert("grain_directory_at_end".to_string(), Value::Bool(true));
        summary.insert("scanned".to_string(), Value::Bool(false));
        summary.insert(
            "note".to_string(),
            Value::String(
                "gdOffset=0xffffffffffffffff (streamOptimized layout); grain directory is not scanned"
                    .to_string(),
            ),
        );
        return Ok(Value::Object(summary));
    }
    if gd_offset_sectors == 0 {
        summary.insert("grain_directory_at_end".to_string(), Value::Bool(false));
        summary.insert("scanned".to_string(), Value::Bool(false));
        summary.insert(
            "note".to_string(),
            Value::String("grain directory offset is zero".to_string()),
        );
        return Ok(Value::Object(summary));
    }
    let gd_offset_bytes = gd_offset_sectors
        .checked_mul(512)
        .ok_or_else(|| "vmdk: grain directory offset overflow".to_string())?;
    let gd_entries_to_scan = grain_tables_total.min(MAX_VMDK_GD_ENTRIES);
    let gd_bytes = gd_entries_to_scan
        .checked_mul(4)
        .ok_or_else(|| "vmdk: grain directory size overflow".to_string())?;
    let gd_end = gd_offset_bytes
        .checked_add(gd_bytes)
        .ok_or_else(|| "vmdk: grain directory range overflow".to_string())?;
    if gd_end > file_len {
        return Err(format!(
            "vmdk: grain directory range {gd_offset_bytes}..{gd_end} exceeds the {file_len} byte file"
        ));
    }
    let gd_start = usize::try_from(gd_offset_bytes)
        .map_err(|_| "vmdk: grain directory offset exceeds addressable memory".to_string())?;
    let gd_len = usize::try_from(gd_bytes)
        .map_err(|_| "vmdk: grain directory size exceeds addressable memory".to_string())?;
    let gd = read_slice(bytes, gd_start, gd_len)
        .ok_or_else(|| "vmdk: truncated grain directory".to_string())?;
    let mut allocated_tables = 0u64;
    let mut unallocated_tables = 0u64;
    let mut out_of_range_tables = 0u64;
    let mut tables_scanned = 0u64;
    let mut gtes_scanned = 0u64;
    let mut grains_allocated = 0u64;
    let mut grains_zeroed = 0u64;
    let mut grains_unallocated = 0u64;
    let mut grains_out_of_range = 0u64;
    let mut scan_truncated = gd_entries_to_scan < grain_tables_total;
    let mut gte_budget = MAX_VMDK_GTE_ENTRIES;

    for index in 0..gd_entries_to_scan as usize {
        let gd_entry = read_u32_le(gd, index * 4)
            .ok_or_else(|| "vmdk: truncated grain directory entry".to_string())?;
        if gd_entry == 0 {
            unallocated_tables += 1;
            continue;
        }
        allocated_tables += 1;
        let gt_offset_bytes = u64::from(gd_entry)
            .checked_mul(512)
            .ok_or_else(|| "vmdk: grain table offset overflow".to_string())?;
        let gt_bytes = num_gtes_per_gt
            .checked_mul(4)
            .ok_or_else(|| "vmdk: grain table size overflow".to_string())?;
        let gt_end = gt_offset_bytes
            .checked_add(gt_bytes)
            .ok_or_else(|| "vmdk: grain table range overflow".to_string())?;
        if gt_end > file_len {
            out_of_range_tables += 1;
            continue;
        }
        let gt_start = usize::try_from(gt_offset_bytes)
            .map_err(|_| "vmdk: grain table offset exceeds addressable memory".to_string())?;
        let entries_here = num_gtes_per_gt.min(gte_budget);
        if entries_here == 0 {
            scan_truncated = true;
            break;
        }
        let scan_bytes = usize::try_from(entries_here.saturating_mul(4))
            .map_err(|_| "vmdk: grain table scan exceeds addressable memory".to_string())?;
        let Some(gt) = read_slice(bytes, gt_start, scan_bytes) else {
            out_of_range_tables += 1;
            continue;
        };
        tables_scanned += 1;
        gtes_scanned += entries_here;
        gte_budget = gte_budget.saturating_sub(entries_here);
        if entries_here < num_gtes_per_gt {
            scan_truncated = true;
        }
        for gte_index in 0..entries_here as usize {
            let gte = read_u32_le(gt, gte_index * 4).unwrap_or(0);
            if gte == 0 {
                grains_unallocated += 1;
                continue;
            }
            if gte == 1 {
                grains_zeroed += 1;
                continue;
            }
            grains_allocated += 1;
            let grain_offset_bytes = u64::from(gte)
                .checked_mul(512)
                .ok_or_else(|| "vmdk: grain offset overflow".to_string())?;
            let grain_bytes = grain_size
                .checked_mul(512)
                .ok_or_else(|| "vmdk: grain size overflow".to_string())?;
            let in_range = grain_offset_bytes
                .checked_add(grain_bytes)
                .is_some_and(|end| end <= file_len);
            if !in_range && !compressed && !has_markers && !zero_grain {
                grains_out_of_range += 1;
            }
        }
    }
    summary.insert("scanned".to_string(), Value::Bool(true));
    summary.insert("truncated".to_string(), Value::Bool(scan_truncated));
    summary.insert(
        "grain_directory_entries_scanned".to_string(),
        json!(gd_entries_to_scan),
    );
    summary.insert(
        "grain_tables_allocated".to_string(),
        json!(allocated_tables),
    );
    summary.insert(
        "grain_tables_unallocated".to_string(),
        json!(unallocated_tables),
    );
    summary.insert(
        "grain_tables_out_of_range".to_string(),
        json!(out_of_range_tables),
    );
    summary.insert("grain_tables_scanned".to_string(), json!(tables_scanned));
    summary.insert(
        "grain_table_entries_scanned".to_string(),
        json!(gtes_scanned),
    );
    summary.insert("grains_allocated".to_string(), json!(grains_allocated));
    summary.insert("grains_zeroed".to_string(), json!(grains_zeroed));
    summary.insert("grains_unallocated".to_string(), json!(grains_unallocated));
    summary.insert(
        "grains_out_of_range".to_string(),
        json!(grains_out_of_range),
    );
    summary.insert(
        "grain_directory_sha256".to_string(),
        Value::String(sha256_hex(gd)),
    );
    Ok(Value::Object(summary))
}

fn parse_vmdk3(bytes: &[u8]) -> Result<Value, String> {
    if bytes.len() < 44 {
        return Err("vmdk: COWD header is truncated".to_string());
    }
    let version =
        read_u32_le(bytes, 4).ok_or_else(|| "vmdk: truncated COWD version".to_string())?;
    let flags = read_u32_le(bytes, 8).ok_or_else(|| "vmdk: truncated COWD flags".to_string())?;
    let disk_sectors =
        read_u32_le(bytes, 12).ok_or_else(|| "vmdk: truncated COWD sectors".to_string())?;
    let granularity =
        read_u32_le(bytes, 16).ok_or_else(|| "vmdk: truncated COWD granularity".to_string())?;
    let l1dir_offset =
        read_u32_le(bytes, 20).ok_or_else(|| "vmdk: truncated COWD L1 offset".to_string())?;
    let l1dir_size =
        read_u32_le(bytes, 24).ok_or_else(|| "vmdk: truncated COWD L1 size".to_string())?;
    let file_sectors =
        read_u32_le(bytes, 28).ok_or_else(|| "vmdk: truncated COWD file sectors".to_string())?;
    let cylinders = read_u32_le(bytes, 32).unwrap_or(0);
    let heads = read_u32_le(bytes, 36).unwrap_or(0);
    let sectors_per_track = read_u32_le(bytes, 40).unwrap_or(0);
    Ok(json!({
        "format": "vmdk",
        "kind": "sparse_v3",
        "version": version,
        "flags": {
            "raw": flags,
        },
        "capacity_sectors": disk_sectors,
        "capacity_bytes": u64::from(disk_sectors).saturating_mul(512),
        "grain_size_sectors": granularity,
        "grain_size_bytes": u64::from(granularity).saturating_mul(512),
        "grain_directory_offset_sectors": l1dir_offset,
        "grain_directory_entries": l1dir_size,
        "file_sectors": file_sectors,
        "geometry": {
            "cylinders": cylinders,
            "heads": heads,
            "sectors_per_track": sectors_per_track,
        },
        "descriptor": null,
        "grain_summary": {
            "scanned": false,
            "note": "COWD (VMDK3) L1 table contents are not scanned.",
        },
        "limitations": [
            "COWD/VMDK3 headers are summarized; grain tables and data are not extracted."
        ],
    }))
}

// ===========================================================================
// QCOW2
// ===========================================================================

const QCOW2_MAX_BACKING_BYTES: u64 = 64 * 1024;
const QCOW2_MAX_L1_ENTRIES: u64 = 1_048_576;
const QCOW2_MAX_REFCOUNT_ENTRIES: u64 = 1_048_576;
const QCOW2_MAX_SNAPSHOTS: u32 = 4096;
const QCOW2_MAX_STRING_BYTES: usize = 4096;
const QCOW2_MAX_EXTRA_DATA_BYTES: usize = 1024 * 1024;
const QCOW2_OFLAG_COPIED: u64 = 1 << 63;
const QCOW2_OFFSET_MASK: u64 = 0x00ff_ffff_ffff_fe00;

pub fn parse_qcow2(bytes: &[u8]) -> Result<Value, String> {
    if bytes.len() < 72 || read_slice(bytes, 0, 4) != Some(b"QFI\xfb".as_slice()) {
        return Err("qcow2: bad or missing QFI\\xfb magic".to_string());
    }
    let version = read_u32_be(bytes, 4).ok_or_else(|| "qcow2: truncated version".to_string())?;
    if !matches!(version, 2 | 3) {
        return Err(format!(
            "qcow2: unsupported version {version} (supported: 2, 3)"
        ));
    }
    let backing_file_offset =
        read_u64_be(bytes, 8).ok_or_else(|| "qcow2: truncated backing file offset".to_string())?;
    let backing_file_size =
        read_u32_be(bytes, 16).ok_or_else(|| "qcow2: truncated backing file size".to_string())?;
    let cluster_bits =
        read_u32_be(bytes, 20).ok_or_else(|| "qcow2: truncated cluster bits".to_string())?;
    if !(9..=21).contains(&cluster_bits) {
        return Err(format!(
            "qcow2: cluster_bits {cluster_bits} is outside the supported range 9..=21"
        ));
    }
    let cluster_size = 1u64 << cluster_bits;
    let l2_entries = cluster_size / 8;
    let virtual_size =
        read_u64_be(bytes, 24).ok_or_else(|| "qcow2: truncated virtual size".to_string())?;
    let crypt_method =
        read_u32_be(bytes, 32).ok_or_else(|| "qcow2: truncated crypt method".to_string())?;
    let l1_size = read_u32_be(bytes, 36).ok_or_else(|| "qcow2: truncated L1 size".to_string())?;
    let l1_table_offset =
        read_u64_be(bytes, 40).ok_or_else(|| "qcow2: truncated L1 table offset".to_string())?;
    let refcount_table_offset = read_u64_be(bytes, 48)
        .ok_or_else(|| "qcow2: truncated refcount table offset".to_string())?;
    let refcount_table_clusters = read_u32_be(bytes, 56)
        .ok_or_else(|| "qcow2: truncated refcount table clusters".to_string())?;
    let nb_snapshots =
        read_u32_be(bytes, 60).ok_or_else(|| "qcow2: truncated snapshot count".to_string())?;
    let snapshots_offset = read_u64_be(bytes, 64)
        .ok_or_else(|| "qcow2: truncated snapshot table offset".to_string())?;

    let (
        incompatible_features,
        compatible_features,
        autoclear_features,
        refcount_order,
        header_length,
        compression_type_code,
    ) = if version == 3 {
        if bytes.len() < 104 {
            return Err("qcow2: version 3 header is truncated".to_string());
        }
        let incompatible = read_u64_be(bytes, 72).unwrap_or(0);
        let compatible = read_u64_be(bytes, 80).unwrap_or(0);
        let autoclear = read_u64_be(bytes, 88).unwrap_or(0);
        let refcount_order = read_u32_be(bytes, 96).unwrap_or(4);
        let header_length = read_u32_be(bytes, 100).unwrap_or(104);
        if header_length < 104 {
            return Err(format!(
                "qcow2: invalid header length {header_length} (minimum 104)"
            ));
        }
        if u64::from(header_length) > bytes.len() as u64 || header_length > 1024 * 1024 {
            return Err(format!(
                "qcow2: header length {header_length} exceeds the file or safety limit"
            ));
        }
        let compression_code = if header_length > 104 {
            read_u8(bytes, 104).unwrap_or(0)
        } else {
            0
        };
        (
            incompatible,
            compatible,
            autoclear,
            refcount_order,
            header_length,
            compression_code,
        )
    } else {
        (0u64, 0u64, 0u64, 4u32, 72u32, 0u8)
    };
    if refcount_order > 6 {
        return Err(format!(
            "qcow2: refcount_order {refcount_order} exceeds the supported maximum 6"
        ));
    }
    let file_len = bytes.len() as u64;

    let backing_file = if backing_file_size > 0 {
        if u64::from(backing_file_size) > QCOW2_MAX_BACKING_BYTES {
            return Err(format!(
                "qcow2: backing file name ({} bytes) exceeds the {QCOW2_MAX_BACKING_BYTES} byte limit",
                backing_file_size
            ));
        }
        if backing_file_offset == 0 {
            return Err("qcow2: backing file size is nonzero but offset is zero".to_string());
        }
        let end = backing_file_offset
            .checked_add(u64::from(backing_file_size))
            .ok_or_else(|| "qcow2: backing file range overflow".to_string())?;
        if end > file_len {
            return Err(format!(
                "qcow2: backing file range {backing_file_offset}..{end} exceeds the {file_len} byte file"
            ));
        }
        let start = usize::try_from(backing_file_offset)
            .map_err(|_| "qcow2: backing file offset exceeds addressable memory".to_string())?;
        let length = usize::try_from(backing_file_size)
            .map_err(|_| "qcow2: backing file size exceeds addressable memory".to_string())?;
        let raw = read_slice(bytes, start, length)
            .ok_or_else(|| "qcow2: truncated backing file name".to_string())?;
        let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
        Some(String::from_utf8_lossy(&raw[..end]).to_string())
    } else {
        None
    };

    let expected_clusters = virtual_size.div_ceil(cluster_size);
    let expected_l1 = expected_clusters.div_ceil(l2_entries);
    if u64::from(l1_size) < expected_l1 {
        return Err(format!(
            "qcow2: L1 size {l1_size} is too small for virtual size {virtual_size} (needs at least {expected_l1})"
        ));
    }
    if u64::from(l1_size) > QCOW2_MAX_L1_ENTRIES {
        return Err(format!(
            "qcow2: L1 size {l1_size} exceeds the {QCOW2_MAX_L1_ENTRIES} entry limit"
        ));
    }
    let l1_bytes = u64::from(l1_size)
        .checked_mul(8)
        .ok_or_else(|| "qcow2: L1 table size overflow".to_string())?;
    let mut l1_summary = Map::new();
    l1_summary.insert("table_offset".to_string(), json!(l1_table_offset));
    l1_summary.insert("entries".to_string(), json!(l1_size));
    if l1_size > 0 {
        if l1_table_offset == 0 {
            return Err("qcow2: L1 table offset is zero".to_string());
        }
        let l1_end = l1_table_offset
            .checked_add(l1_bytes)
            .ok_or_else(|| "qcow2: L1 table range overflow".to_string())?;
        if l1_end > file_len {
            return Err(format!(
                "qcow2: L1 table range {l1_table_offset}..{l1_end} exceeds the {file_len} byte file"
            ));
        }
        let start = usize::try_from(l1_table_offset)
            .map_err(|_| "qcow2: L1 table offset exceeds addressable memory".to_string())?;
        let length = usize::try_from(l1_bytes)
            .map_err(|_| "qcow2: L1 table size exceeds addressable memory".to_string())?;
        let l1_table = read_slice(bytes, start, length)
            .ok_or_else(|| "qcow2: truncated L1 table".to_string())?;
        let mut copied_entries = 0u64;
        let mut nonzero_entries = 0u64;
        let mut out_of_range_entries = 0u64;
        for index in 0..l1_size as usize {
            let raw = read_u64_be(l1_table, index * 8).unwrap_or(0);
            let copied = raw & QCOW2_OFLAG_COPIED != 0;
            let offset = raw & QCOW2_OFFSET_MASK;
            if copied {
                copied_entries += 1;
            }
            if offset != 0 {
                nonzero_entries += 1;
                if offset >= file_len || !offset.is_multiple_of(cluster_size) {
                    out_of_range_entries += 1;
                }
            }
        }
        l1_summary.insert("copied_entries".to_string(), json!(copied_entries));
        l1_summary.insert("nonzero_entries".to_string(), json!(nonzero_entries));
        l1_summary.insert(
            "out_of_range_entries".to_string(),
            json!(out_of_range_entries),
        );
        l1_summary.insert(
            "table_sha256".to_string(),
            Value::String(sha256_hex(l1_table)),
        );
    } else {
        l1_summary.insert("copied_entries".to_string(), json!(0));
        l1_summary.insert("nonzero_entries".to_string(), json!(0));
        l1_summary.insert("out_of_range_entries".to_string(), json!(0));
        l1_summary.insert("table_sha256".to_string(), Value::Null);
    }

    let refcount_table_bytes = u64::from(refcount_table_clusters)
        .checked_mul(cluster_size)
        .ok_or_else(|| "qcow2: refcount table size overflow".to_string())?;
    let mut refcount = Map::new();
    refcount.insert("table_offset".to_string(), json!(refcount_table_offset));
    refcount.insert("table_clusters".to_string(), json!(refcount_table_clusters));
    refcount.insert("order".to_string(), json!(refcount_order));
    refcount.insert("bits".to_string(), json!(1u32 << refcount_order));
    if refcount_table_clusters == 0 {
        refcount.insert("entries_scanned".to_string(), json!(0));
        refcount.insert("nonzero_entries".to_string(), json!(0));
        refcount.insert("out_of_range_entries".to_string(), json!(0));
        refcount.insert("truncated".to_string(), Value::Bool(false));
        refcount.insert("table_sha256".to_string(), Value::Null);
    } else {
        if refcount_table_offset == 0 {
            return Err("qcow2: refcount table offset is zero".to_string());
        }
        let refcount_end = refcount_table_offset
            .checked_add(refcount_table_bytes)
            .ok_or_else(|| "qcow2: refcount table range overflow".to_string())?;
        if refcount_end > file_len {
            return Err(format!(
                "qcow2: refcount table range {refcount_table_offset}..{refcount_end} exceeds the {file_len} byte file"
            ));
        }
        let total_entries = refcount_table_bytes / 8;
        let to_scan = total_entries.min(QCOW2_MAX_REFCOUNT_ENTRIES);
        let start = usize::try_from(refcount_table_offset)
            .map_err(|_| "qcow2: refcount table offset exceeds addressable memory".to_string())?;
        let scan_bytes = usize::try_from(to_scan.saturating_mul(8))
            .map_err(|_| "qcow2: refcount scan size exceeds addressable memory".to_string())?;
        let table = read_slice(bytes, start, scan_bytes)
            .ok_or_else(|| "qcow2: truncated refcount table".to_string())?;
        let mut nonzero_entries = 0u64;
        let mut out_of_range_entries = 0u64;
        for index in 0..to_scan as usize {
            let raw = read_u64_be(table, index * 8).unwrap_or(0);
            if raw == 0 {
                continue;
            }
            nonzero_entries += 1;
            if raw != 1 && (raw >= file_len || !raw.is_multiple_of(cluster_size)) {
                out_of_range_entries += 1;
            }
        }
        refcount.insert("entries_total".to_string(), json!(total_entries));
        refcount.insert("entries_scanned".to_string(), json!(to_scan));
        refcount.insert("nonzero_entries".to_string(), json!(nonzero_entries));
        refcount.insert(
            "out_of_range_entries".to_string(),
            json!(out_of_range_entries),
        );
        refcount.insert(
            "truncated".to_string(),
            Value::Bool(to_scan < total_entries),
        );
        refcount.insert("table_sha256".to_string(), Value::String(sha256_hex(table)));
    }

    let mut snapshots = Vec::new();
    if nb_snapshots > QCOW2_MAX_SNAPSHOTS {
        return Err(format!(
            "qcow2: snapshot count {nb_snapshots} exceeds the {QCOW2_MAX_SNAPSHOTS} limit"
        ));
    }
    if nb_snapshots > 0 {
        if snapshots_offset == 0 {
            return Err(
                "qcow2: snapshot count is nonzero but snapshot table offset is zero".to_string(),
            );
        }
        let table_bytes = u64::from(nb_snapshots)
            .checked_mul(8)
            .ok_or_else(|| "qcow2: snapshot table size overflow".to_string())?;
        let table_end = snapshots_offset
            .checked_add(table_bytes)
            .ok_or_else(|| "qcow2: snapshot table range overflow".to_string())?;
        if table_end > file_len {
            return Err(format!(
                "qcow2: snapshot table range {snapshots_offset}..{table_end} exceeds the {file_len} byte file"
            ));
        }
        let table_start = usize::try_from(snapshots_offset)
            .map_err(|_| "qcow2: snapshot table offset exceeds addressable memory".to_string())?;
        let table_len = usize::try_from(table_bytes)
            .map_err(|_| "qcow2: snapshot table size exceeds addressable memory".to_string())?;
        let table = read_slice(bytes, table_start, table_len)
            .ok_or_else(|| "qcow2: truncated snapshot table".to_string())?;
        for index in 0..nb_snapshots as usize {
            let offset = read_u64_be(table, index * 8).unwrap_or(0);
            if offset.checked_add(40).is_none_or(|end| end > file_len) {
                return Err(format!(
                    "qcow2: snapshot {index} header at {offset} is outside the file"
                ));
            }
            let start = usize::try_from(offset)
                .map_err(|_| "qcow2: snapshot offset exceeds addressable memory".to_string())?;
            let header = read_slice(bytes, start, 40)
                .ok_or_else(|| "qcow2: truncated snapshot header".to_string())?;
            let l1_table_offset = read_u64_be(header, 0).unwrap_or(0);
            let l1_size = read_u32_be(header, 8).unwrap_or(0);
            let id_size = usize::from(read_u16_be(header, 12).unwrap_or(0));
            let name_size = usize::from(read_u16_be(header, 14).unwrap_or(0));
            if id_size > QCOW2_MAX_STRING_BYTES || name_size > QCOW2_MAX_STRING_BYTES {
                return Err(format!(
                    "qcow2: snapshot {index} id/name exceeds the {QCOW2_MAX_STRING_BYTES} byte limit"
                ));
            }
            let date_sec = read_u32_be(header, 16).unwrap_or(0);
            let date_nsec = read_u32_be(header, 20).unwrap_or(0);
            let vm_clock_nsec = read_u64_be(header, 24).unwrap_or(0);
            let vm_state_size = read_u32_be(header, 32).unwrap_or(0);
            let extra_data_size = read_u32_be(header, 36).unwrap_or(0) as usize;
            if extra_data_size > QCOW2_MAX_EXTRA_DATA_BYTES {
                return Err(format!(
                    "qcow2: snapshot {index} extra data exceeds the {QCOW2_MAX_EXTRA_DATA_BYTES} byte limit"
                ));
            }
            let id_offset = offset
                .checked_add(40)
                .ok_or_else(|| "qcow2: snapshot id offset overflow".to_string())?;
            let name_offset = id_offset
                .checked_add(id_size as u64)
                .ok_or_else(|| "qcow2: snapshot name offset overflow".to_string())?;
            let extra_offset = name_offset
                .checked_add(name_size as u64)
                .ok_or_else(|| "qcow2: snapshot extra offset overflow".to_string())?;
            let end = extra_offset
                .checked_add(extra_data_size as u64)
                .ok_or_else(|| "qcow2: snapshot range overflow".to_string())?;
            if end > file_len {
                return Err(format!(
                    "qcow2: snapshot {index} data extends past the end of the file"
                ));
            }
            let id_start = usize::try_from(id_offset)
                .map_err(|_| "qcow2: snapshot id offset exceeds addressable memory".to_string())?;
            let name_start = usize::try_from(name_offset).map_err(|_| {
                "qcow2: snapshot name offset exceeds addressable memory".to_string()
            })?;
            let id_raw = read_slice(bytes, id_start, id_size).unwrap_or(&[]);
            let name_raw = read_slice(bytes, name_start, name_size).unwrap_or(&[]);
            let id_end = id_raw.iter().position(|&b| b == 0).unwrap_or(id_raw.len());
            let name_end = name_raw
                .iter()
                .position(|&b| b == 0)
                .unwrap_or(name_raw.len());
            snapshots.push(json!({
                "index": index,
                "offset": offset,
                "l1_table_offset": l1_table_offset,
                "l1_size": l1_size,
                "id": String::from_utf8_lossy(&id_raw[..id_end]),
                "name": String::from_utf8_lossy(&name_raw[..name_end]),
                "date_sec": date_sec,
                "date_nsec": date_nsec,
                "vm_clock_nsec": vm_clock_nsec,
                "vm_state_size": vm_state_size,
                "extra_data_size": extra_data_size,
            }));
        }
    }

    let crypt_name = match crypt_method {
        0 => "none",
        1 => "aes",
        2 => "luks",
        _ => "unknown",
    };
    let compression_name = match compression_type_code {
        0 => "zlib",
        1 => "zstd",
        _ => "unknown",
    };
    let incompatible_known = 0x1f;
    let compatible_known = 0x3;
    let autoclear_known = 0x3;

    Ok(json!({
        "format": "qcow2",
        "version": version,
        "cluster_bits": cluster_bits,
        "cluster_size": cluster_size,
        "virtual_size": virtual_size,
        "crypt_method": {
            "code": crypt_method,
            "name": crypt_name,
        },
        "backing_file": backing_file,
        "backing_file_offset": backing_file_offset,
        "backing_file_size": backing_file_size,
        "l1": Value::Object(l1_summary),
        "refcount": Value::Object(refcount),
        "snapshots": snapshots,
        "snapshot_count": nb_snapshots,
        "header_length": header_length,
        "compression_type": compression_name,
        "compression_type_code": compression_type_code,
        "features": {
            "incompatible": {
                "raw": incompatible_features,
                "dirty": incompatible_features & 0x1 != 0,
                "corrupt": incompatible_features & 0x2 != 0,
                "data_file": incompatible_features & 0x4 != 0,
                "compression_type": incompatible_features & 0x8 != 0,
                "extended_l2": incompatible_features & 0x10 != 0,
                "unknown_bits": incompatible_features & !incompatible_known,
            },
            "compatible": {
                "raw": compatible_features,
                "lazy_refcounts": compatible_features & 0x1 != 0,
                "no_backing_file": compatible_features & 0x2 != 0,
                "unknown_bits": compatible_features & !compatible_known,
            },
            "autoclear": {
                "raw": autoclear_features,
                "bitmaps": autoclear_features & 0x1 != 0,
                "data_file_raw": autoclear_features & 0x2 != 0,
                "unknown_bits": autoclear_features & !autoclear_known,
            },
        },
    }))
}

// ===========================================================================
// Android sparse images
// ===========================================================================

const ANDROID_SPARSE_MAGIC: u32 = 0xed26_ff3a;
const ANDROID_SPARSE_RAW: u16 = 0xcac1;
const ANDROID_SPARSE_FILL: u16 = 0xcac2;
const ANDROID_SPARSE_DONT_CARE: u16 = 0xcac3;
const ANDROID_SPARSE_CRC32: u16 = 0xcac4;
const MAX_SPARSE_CHUNKS: u32 = 1_000_000;
const MAX_SPARSE_REPORTED_CHUNKS: usize = 1024;
const MAX_SPARSE_BLOCK_SIZE: u32 = 16 * 1024 * 1024;
const MAX_SPARSE_HEADER_SIZE: u16 = 4096;
const MAX_SPARSE_CHUNK_HEADER_SIZE: u16 = 4096;
const MAX_SPARSE_RAW_HASH_BYTES: u64 = 16 * 1024 * 1024;
const MAX_SPARSE_EXPANDED_DIGEST_BYTES: u64 = 4 * 1024 * 1024;
const MAX_SPARSE_DISTINCT_FILLS: usize = 256;

struct Crc32Ieee {
    state: u32,
}

impl Crc32Ieee {
    fn new() -> Self {
        Self { state: 0xffff_ffff }
    }

    fn update(&mut self, data: &[u8]) {
        self.state = crc32_ieee_feed(self.state, data);
    }

    fn finalize(&self) -> u32 {
        !self.state
    }
}

fn feed_fill_to_digest(
    digest: &mut Sha256,
    crc: &mut Crc32Ieee,
    pattern: [u8; 4],
    mut remaining: u64,
) {
    let mut buffer = [0u8; 4096];
    for chunk in buffer.as_chunks_mut::<4>().0 {
        chunk.copy_from_slice(&pattern);
    }
    while remaining > 0 {
        let take = usize::try_from(remaining.min(buffer.len() as u64)).unwrap_or(buffer.len());
        digest.update(&buffer[..take]);
        crc.update(&buffer[..take]);
        remaining -= take as u64;
    }
}

fn feed_zeros_to_digest(digest: &mut Sha256, crc: &mut Crc32Ieee, mut remaining: u64) {
    let zeros = [0u8; 4096];
    while remaining > 0 {
        let take = usize::try_from(remaining.min(zeros.len() as u64)).unwrap_or(zeros.len());
        digest.update(&zeros[..take]);
        crc.update(&zeros[..take]);
        remaining -= take as u64;
    }
}

pub fn parse_android_sparse(bytes: &[u8]) -> Result<Value, String> {
    if bytes.len() < 28 {
        return Err("android-sparse: file is smaller than the 28-byte header".to_string());
    }
    let magic =
        read_u32_le(bytes, 0).ok_or_else(|| "android-sparse: truncated magic".to_string())?;
    if magic != ANDROID_SPARSE_MAGIC {
        return Err(format!(
            "android-sparse: bad magic 0x{magic:08x} (expected 0x{ANDROID_SPARSE_MAGIC:08x})"
        ));
    }
    let major_version = read_u16_le(bytes, 4)
        .ok_or_else(|| "android-sparse: truncated major version".to_string())?;
    let minor_version = read_u16_le(bytes, 6)
        .ok_or_else(|| "android-sparse: truncated minor version".to_string())?;
    if major_version != 1 {
        return Err(format!(
            "android-sparse: unsupported major version {major_version}"
        ));
    }
    let file_header_size =
        read_u16_le(bytes, 8).ok_or_else(|| "android-sparse: truncated header size".to_string())?;
    let chunk_header_size = read_u16_le(bytes, 10)
        .ok_or_else(|| "android-sparse: truncated chunk header size".to_string())?;
    if !(28..=MAX_SPARSE_HEADER_SIZE).contains(&file_header_size) {
        return Err(format!(
            "android-sparse: invalid file header size {file_header_size}"
        ));
    }
    if usize::from(file_header_size) > bytes.len() {
        return Err("android-sparse: file header extends past the file".to_string());
    }
    if !(12..=MAX_SPARSE_CHUNK_HEADER_SIZE).contains(&chunk_header_size) {
        return Err(format!(
            "android-sparse: invalid chunk header size {chunk_header_size}"
        ));
    }
    let block_size =
        read_u32_le(bytes, 12).ok_or_else(|| "android-sparse: truncated block size".to_string())?;
    if block_size == 0 || !block_size.is_multiple_of(4) || block_size > MAX_SPARSE_BLOCK_SIZE {
        return Err(format!("android-sparse: invalid block size {block_size}"));
    }
    let total_blocks = read_u32_le(bytes, 16)
        .ok_or_else(|| "android-sparse: truncated total blocks".to_string())?;
    let total_chunks = read_u32_le(bytes, 20)
        .ok_or_else(|| "android-sparse: truncated total chunks".to_string())?;
    if total_chunks > MAX_SPARSE_CHUNKS {
        return Err(format!(
            "android-sparse: chunk count {total_chunks} exceeds the {MAX_SPARSE_CHUNKS} chunk limit"
        ));
    }
    let image_checksum = read_u32_le(bytes, 24)
        .ok_or_else(|| "android-sparse: truncated image checksum".to_string())?;

    let file_len = bytes.len() as u64;
    let mut cursor = u64::from(file_header_size);
    let mut output_blocks = 0u64;
    let mut raw_chunks = 0u64;
    let mut fill_chunks = 0u64;
    let mut dont_care_chunks = 0u64;
    let mut crc32_chunks = 0u64;
    let mut raw_blocks = 0u64;
    let mut fill_blocks = 0u64;
    let mut dont_care_blocks = 0u64;
    let mut raw_data_bytes = 0u64;
    let mut expanded_bytes = 0u64;
    let mut fill_values: BTreeMap<String, u64> = BTreeMap::new();
    let mut fill_values_truncated = false;
    let mut chunk_reports = Vec::new();
    let mut raw_hash_budget = MAX_SPARSE_RAW_HASH_BYTES;
    let mut digest = Sha256::new();
    let mut digest_bytes = 0u64;
    let mut crc = Crc32Ieee::new();

    for index in 0..total_chunks {
        let chunk_header_end = cursor
            .checked_add(u64::from(chunk_header_size))
            .ok_or_else(|| "android-sparse: chunk header offset overflow".to_string())?;
        if chunk_header_end > file_len {
            return Err(format!(
                "android-sparse: chunk {index} header at {cursor} is truncated"
            ));
        }
        let chunk_header_start = usize::try_from(cursor)
            .map_err(|_| "android-sparse: chunk offset exceeds addressable memory".to_string())?;
        let chunk_header_len = usize::from(chunk_header_size);
        let header = read_slice(bytes, chunk_header_start, chunk_header_len)
            .ok_or_else(|| "android-sparse: truncated chunk header".to_string())?;
        let chunk_type = read_u16_le(header, 0).unwrap_or(0);
        let chunk_sz = read_u32_le(header, 4).unwrap_or(0);
        let total_sz = read_u32_le(header, 8).unwrap_or(0);
        if u64::from(total_sz) < u64::from(chunk_header_size) {
            return Err(format!(
                "android-sparse: chunk {index} total size {total_sz} is smaller than its header"
            ));
        }
        let chunk_end = cursor
            .checked_add(u64::from(total_sz))
            .ok_or_else(|| "android-sparse: chunk size overflow".to_string())?;
        if chunk_end > file_len {
            return Err(format!(
                "android-sparse: chunk {index} range {cursor}..{chunk_end} exceeds the {file_len} byte file"
            ));
        }
        let payload_start = chunk_header_end;
        let payload_len = u64::from(total_sz) - u64::from(chunk_header_size);
        let payload_start_usize = usize::try_from(payload_start)
            .map_err(|_| "android-sparse: payload offset exceeds addressable memory".to_string())?;
        let payload_len_usize = usize::try_from(payload_len)
            .map_err(|_| "android-sparse: payload size exceeds addressable memory".to_string())?;
        let payload = read_slice(bytes, payload_start_usize, payload_len_usize)
            .ok_or_else(|| "android-sparse: truncated chunk payload".to_string())?;
        let output_data_bytes = u64::from(chunk_sz)
            .checked_mul(u64::from(block_size))
            .ok_or_else(|| "android-sparse: expanded chunk size overflow".to_string())?;

        let mut chunk_report = if chunk_reports.len() < MAX_SPARSE_REPORTED_CHUNKS {
            let mut report = Map::new();
            report.insert("index".to_string(), json!(index));
            report.insert("type_code".to_string(), json!(chunk_type));
            report.insert("file_offset".to_string(), json!(cursor));
            report.insert("total_size".to_string(), json!(total_sz));
            report.insert("output_blocks".to_string(), json!(chunk_sz));
            Some(report)
        } else {
            None
        };

        match chunk_type {
            ANDROID_SPARSE_RAW => {
                let expected_total = u64::from(chunk_header_size)
                    .checked_add(output_data_bytes)
                    .ok_or_else(|| "android-sparse: RAW chunk size overflow".to_string())?;
                if u64::from(total_sz) != expected_total {
                    return Err(format!(
                        "android-sparse: RAW chunk {index} has total size {total_sz}, expected {expected_total}"
                    ));
                }
                raw_chunks += 1;
                raw_blocks += u64::from(chunk_sz);
                raw_data_bytes = raw_data_bytes.saturating_add(output_data_bytes);
                expanded_bytes = expanded_bytes
                    .checked_add(output_data_bytes)
                    .ok_or_else(|| "android-sparse: expanded size overflow".to_string())?;
                output_blocks += u64::from(chunk_sz);
                let remaining_digest = MAX_SPARSE_EXPANDED_DIGEST_BYTES
                    .saturating_sub(digest_bytes)
                    .min(output_data_bytes);
                let digest_take = usize::try_from(remaining_digest.min(payload.len() as u64))
                    .unwrap_or(payload.len());
                digest.update(&payload[..digest_take]);
                crc.update(&payload[..digest_take]);
                digest_bytes += digest_take as u64;
                if let Some(report) = chunk_report.as_mut() {
                    report.insert("type".to_string(), Value::String("raw".to_string()));
                    report.insert("data_bytes".to_string(), json!(output_data_bytes));
                    if u64::from(chunk_sz) == 0 {
                        report.insert("sha256".to_string(), Value::String(sha256_hex(&[])));
                    } else if (payload.len() as u64) <= raw_hash_budget {
                        report.insert("sha256".to_string(), Value::String(sha256_hex(payload)));
                    } else {
                        report.insert("sha256_omitted".to_string(), Value::Bool(true));
                    }
                }
                if u64::from(chunk_sz) != 0 && (payload.len() as u64) <= raw_hash_budget {
                    raw_hash_budget -= payload.len() as u64;
                }
            }
            ANDROID_SPARSE_FILL => {
                if payload.len() != 4 {
                    return Err(format!(
                        "android-sparse: FILL chunk {index} payload must be 4 bytes, got {}",
                        payload.len()
                    ));
                }
                let fill_raw = read_u32_le(payload, 0).unwrap_or(0);
                let expected_total = u64::from(chunk_header_size)
                    .checked_add(4)
                    .ok_or_else(|| "android-sparse: FILL chunk size overflow".to_string())?;
                if u64::from(total_sz) != expected_total {
                    return Err(format!(
                        "android-sparse: FILL chunk {index} has total size {total_sz}, expected {expected_total}"
                    ));
                }
                fill_chunks += 1;
                fill_blocks += u64::from(chunk_sz);
                expanded_bytes = expanded_bytes
                    .checked_add(output_data_bytes)
                    .ok_or_else(|| "android-sparse: expanded size overflow".to_string())?;
                output_blocks += u64::from(chunk_sz);
                let remaining_digest = MAX_SPARSE_EXPANDED_DIGEST_BYTES
                    .saturating_sub(digest_bytes)
                    .min(output_data_bytes);
                feed_fill_to_digest(
                    &mut digest,
                    &mut crc,
                    fill_raw.to_le_bytes(),
                    remaining_digest,
                );
                digest_bytes += remaining_digest;
                let fill_hex = format!("0x{fill_raw:08x}");
                if let Some(count) = fill_values.get_mut(&fill_hex) {
                    *count = count.saturating_add(1);
                } else if fill_values.len() < MAX_SPARSE_DISTINCT_FILLS {
                    fill_values.insert(fill_hex.clone(), 1);
                } else {
                    fill_values_truncated = true;
                }
                if let Some(report) = chunk_report.as_mut() {
                    report.insert("type".to_string(), Value::String("fill".to_string()));
                    report.insert("data_bytes".to_string(), json!(output_data_bytes));
                    report.insert("fill_value".to_string(), Value::String(fill_hex));
                }
            }
            ANDROID_SPARSE_DONT_CARE => {
                if u64::from(total_sz) != u64::from(chunk_header_size) {
                    return Err(format!(
                        "android-sparse: DONT_CARE chunk {index} has unexpected payload size {payload_len}"
                    ));
                }
                dont_care_chunks += 1;
                dont_care_blocks += u64::from(chunk_sz);
                expanded_bytes = expanded_bytes
                    .checked_add(output_data_bytes)
                    .ok_or_else(|| "android-sparse: expanded size overflow".to_string())?;
                output_blocks += u64::from(chunk_sz);
                let remaining_digest = MAX_SPARSE_EXPANDED_DIGEST_BYTES
                    .saturating_sub(digest_bytes)
                    .min(output_data_bytes);
                feed_zeros_to_digest(&mut digest, &mut crc, remaining_digest);
                digest_bytes += remaining_digest;
                if let Some(report) = chunk_report.as_mut() {
                    report.insert("type".to_string(), Value::String("dont_care".to_string()));
                    report.insert("data_bytes".to_string(), json!(output_data_bytes));
                }
            }
            ANDROID_SPARSE_CRC32 => {
                if chunk_sz != 0 {
                    return Err(format!(
                        "android-sparse: CRC32 chunk {index} must have zero block count"
                    ));
                }
                if payload.len() != 4 {
                    return Err(format!(
                        "android-sparse: CRC32 chunk {index} payload must be 4 bytes, got {}",
                        payload.len()
                    ));
                }
                let stored_crc = read_u32_le(payload, 0).unwrap_or(0);
                crc32_chunks += 1;
                if let Some(report) = chunk_report.as_mut() {
                    report.insert("type".to_string(), Value::String("crc32".to_string()));
                    report.insert(
                        "crc32".to_string(),
                        Value::String(format!("0x{stored_crc:08x}")),
                    );
                }
            }
            other => {
                return Err(format!(
                    "android-sparse: chunk {index} has unsupported type 0x{other:04x}"
                ));
            }
        }
        if let Some(report) = chunk_report {
            chunk_reports.push(Value::Object(report));
        }
        cursor = chunk_end;
    }

    if output_blocks != u64::from(total_blocks) {
        return Err(format!(
            "android-sparse: chunk block total {output_blocks} does not match header total_blocks {total_blocks}"
        ));
    }
    let trailing_bytes = file_len.saturating_sub(cursor);
    let checksum_valid =
        if image_checksum != 0 && expanded_bytes <= MAX_SPARSE_EXPANDED_DIGEST_BYTES {
            Value::Bool(crc.finalize() == image_checksum)
        } else {
            Value::Null
        };
    let digest_truncated = expanded_bytes > digest_bytes;
    let fill_values_json: Map<String, Value> = fill_values
        .into_iter()
        .map(|(key, count)| (key, json!(count)))
        .collect();

    Ok(json!({
        "format": "android-sparse",
        "major_version": major_version,
        "minor_version": minor_version,
        "file_header_size": file_header_size,
        "chunk_header_size": chunk_header_size,
        "block_size": block_size,
        "total_blocks": total_blocks,
        "total_chunks": total_chunks,
        "image_checksum": image_checksum,
        "checksum_valid": checksum_valid,
        "trailing_bytes": trailing_bytes,
        "summary": {
            "chunk_count": total_chunks,
            "raw_chunks": raw_chunks,
            "fill_chunks": fill_chunks,
            "dont_care_chunks": dont_care_chunks,
            "crc32_chunks": crc32_chunks,
            "raw_blocks": raw_blocks,
            "fill_blocks": fill_blocks,
            "dont_care_blocks": dont_care_blocks,
            "output_blocks": output_blocks,
            "raw_data_bytes": raw_data_bytes,
            "expanded_bytes": expanded_bytes,
            "fill_values": Value::Object(fill_values_json),
            "fill_values_truncated": fill_values_truncated,
            "expanded_sha256": hex_bytes(&digest.finalize()),
            "expanded_digest_bytes": digest_bytes,
            "digest_truncated": digest_truncated,
        },
        "chunks": chunk_reports,
        "chunks_truncated": (total_chunks as usize) > MAX_SPARSE_REPORTED_CHUNKS,
    }))
}

// ===========================================================================
// EROFS
// ===========================================================================

const EROFS_SUPER_OFFSET: usize = 1024;
const EROFS_SUPER_BASE_SIZE: usize = 128;
const EROFS_SUPER_EXT_SLOT: usize = 16;
const EROFS_MAX_EXT_SLOTS: usize = 1024;
const MAX_EROFS_DIR_BYTES: u64 = 8 * 1024 * 1024;
const MAX_EROFS_DIR_ENTRIES: usize = 8192;
const MAX_EROFS_DIR_NAME_BYTES: usize = 1024 * 1024;

fn erofs_feature_names(value: u32, names: &[(u32, &str)]) -> Vec<Value> {
    names
        .iter()
        .filter(|(bit, _)| value & bit != 0)
        .map(|(_, name)| Value::String((*name).to_string()))
        .collect()
}

fn erofs_file_type(code: u8) -> &'static str {
    match code {
        0 => "unknown",
        1 => "regular",
        2 => "directory",
        3 => "char_device",
        4 => "block_device",
        5 => "fifo",
        6 => "socket",
        7 => "symlink",
        _ => "unknown",
    }
}

fn erofs_mode_type(mode: u16) -> &'static str {
    match mode & 0xf000 {
        0x1000 => "fifo",
        0x2000 => "char_device",
        0x4000 => "directory",
        0x6000 => "block_device",
        0x8000 => "regular",
        0xa000 => "symlink",
        0xc000 => "socket",
        _ => "unknown",
    }
}

fn erofs_data_layout_name(code: u8) -> &'static str {
    match code {
        0 => "flat_plain",
        1 => "compressed_full",
        2 => "flat_inline",
        3 => "compressed_compact",
        4 => "chunk_based",
        _ => "unknown",
    }
}

pub fn parse_erofs(bytes: &[u8]) -> Result<Value, String> {
    if bytes.len() < EROFS_SUPER_OFFSET + EROFS_SUPER_BASE_SIZE {
        return Err("erofs: file is too small for the superblock at offset 1024".to_string());
    }
    let superblock = read_slice(bytes, EROFS_SUPER_OFFSET, EROFS_SUPER_BASE_SIZE)
        .ok_or_else(|| "erofs: truncated superblock".to_string())?;
    if read_slice(superblock, 0, 4) != Some(b"\xe2\xe1\xf5\xe0".as_slice()) {
        return Err("erofs: bad superblock magic (expected 0xE0F5E1E2)".to_string());
    }
    let checksum = read_u32_le(superblock, 4).unwrap_or(0);
    let feature_compat = read_u32_le(superblock, 8).unwrap_or(0);
    let blkszbits = read_u8(superblock, 12).unwrap_or(0);
    let sb_extslots = usize::from(read_u8(superblock, 13).unwrap_or(0));
    if !(9..=16).contains(&blkszbits) {
        return Err(format!(
            "erofs: blkszbits {blkszbits} is outside the supported range 9..=16"
        ));
    }
    if sb_extslots > EROFS_MAX_EXT_SLOTS {
        return Err(format!(
            "erofs: sb_extslots {sb_extslots} exceeds the {EROFS_MAX_EXT_SLOTS} slot limit"
        ));
    }
    let superblock_size = EROFS_SUPER_BASE_SIZE
        .checked_add(
            sb_extslots
                .checked_mul(EROFS_SUPER_EXT_SLOT)
                .ok_or_else(|| "erofs: superblock size overflow".to_string())?,
        )
        .ok_or_else(|| "erofs: superblock size overflow".to_string())?;
    let superblock_end = EROFS_SUPER_OFFSET
        .checked_add(superblock_size)
        .ok_or_else(|| "erofs: superblock range overflow".to_string())?;
    if superblock_end > bytes.len() {
        return Err(format!(
            "erofs: extended superblock ({superblock_size} bytes) exceeds the {} byte file",
            bytes.len()
        ));
    }
    let block_size = 1u64 << blkszbits;
    let rootnid_2b = read_u16_le(superblock, 14).unwrap_or(0);
    let inos = read_u64_le(superblock, 16).unwrap_or(0);
    let epoch = read_u64_le(superblock, 24).unwrap_or(0);
    let fixed_nsec = read_u32_le(superblock, 32).unwrap_or(0);
    let blocks_lo = read_u32_le(superblock, 36).unwrap_or(0);
    let meta_blkaddr = read_u32_le(superblock, 40).unwrap_or(0);
    let xattr_blkaddr = read_u32_le(superblock, 44).unwrap_or(0);
    let uuid = read_slice(superblock, 48, 16).ok_or_else(|| "erofs: truncated UUID".to_string())?;
    let volume_raw =
        read_slice(superblock, 64, 16).ok_or_else(|| "erofs: truncated volume name".to_string())?;
    let volume_name = decode_fixed_string(volume_raw);
    let feature_incompat = read_u32_le(superblock, 80).unwrap_or(0);
    let available_compr_algs = read_u16_le(superblock, 84).unwrap_or(0);
    let extra_devices = read_u16_le(superblock, 86).unwrap_or(0);
    let devt_slotoff = read_u16_le(superblock, 88).unwrap_or(0);
    let dirblkbits_raw = read_u8(superblock, 90).unwrap_or(0);
    let xattr_prefix_count = read_u8(superblock, 91).unwrap_or(0);
    let xattr_prefix_start = read_u32_le(superblock, 92).unwrap_or(0);
    let packed_nid = read_u64_le(superblock, 96).unwrap_or(0);
    let build_time = read_u32_le(superblock, 108).unwrap_or(0);
    let rootnid_8b = read_u64_le(superblock, 112).unwrap_or(0);
    let has_48bit = feature_incompat & 0x80 != 0;
    let root_nid = if has_48bit {
        rootnid_8b
    } else {
        u64::from(rootnid_2b)
    };
    let blocks = if has_48bit {
        u64::from(blocks_lo) | (u64::from(rootnid_2b) << 32)
    } else {
        u64::from(blocks_lo)
    };
    let dirblkbits = if dirblkbits_raw == 0 {
        blkszbits
    } else {
        dirblkbits_raw
    };
    if !(9..=20).contains(&dirblkbits) {
        return Err(format!(
            "erofs: dirblkbits {dirblkbits} is outside the supported range 9..=20"
        ));
    }
    let dir_block_size = 1u64 << dirblkbits;

    let compat_names: [(u32, &str); 6] = [
        (0x1, "sb_chksum"),
        (0x2, "mtime"),
        (0x4, "xattr_filter"),
        (0x8, "shared_ea_in_metabox"),
        (0x10, "plain_xattr_pfx"),
        (0x20, "ishare_xattrs"),
    ];
    let incompat_names: [(u32, &str); 9] = [
        (0x1, "lz4_0padding"),
        (0x2, "big_pcluster"),
        (0x4, "chunked_file"),
        (0x8, "device_table"),
        (0x10, "ztailpacking"),
        (0x20, "fragments"),
        (0x40, "xattr_prefixes"),
        (0x80, "48bit"),
        (0x100, "metabox"),
    ];
    let compat_known = 0x3f;
    let incompat_known = 0x1ff;

    let inode_slot = 32u64;
    if root_nid & (1u64 << 63) != 0 {
        return Err("erofs: metabox root inode is not supported".to_string());
    }
    let inode_offset_u64 = u64::from(meta_blkaddr)
        .checked_mul(block_size)
        .and_then(|base| {
            root_nid
                .checked_mul(inode_slot)
                .and_then(|offset| base.checked_add(offset))
        })
        .ok_or_else(|| "erofs: root inode offset overflow".to_string())?;
    if inode_offset_u64
        .checked_add(32)
        .is_none_or(|end| end > bytes.len() as u64)
    {
        return Err(format!(
            "erofs: root inode at {inode_offset_u64} is outside the {} byte file",
            bytes.len()
        ));
    }
    let inode_offset = usize::try_from(inode_offset_u64)
        .map_err(|_| "erofs: root inode offset exceeds addressable memory".to_string())?;
    let inode_prefix = read_slice(bytes, inode_offset, 32)
        .ok_or_else(|| "erofs: truncated root inode".to_string())?;
    let i_format = read_u16_le(inode_prefix, 0).unwrap_or(0);
    if i_format & !0x1f != 0 {
        return Err(format!(
            "erofs: unsupported root inode i_format 0x{i_format:04x}"
        ));
    }
    let inode_version = i_format & 1;
    let datalayout = ((i_format >> 1) & 0x7) as u8;
    if datalayout >= 5 {
        return Err(format!(
            "erofs: unsupported root inode data layout {datalayout}"
        ));
    }
    let inode_size = if inode_version == 0 { 32usize } else { 64usize };
    let inode_bytes = read_slice(bytes, inode_offset, inode_size)
        .ok_or_else(|| "erofs: truncated extended root inode".to_string())?;
    let i_xattr_icount = read_u16_le(inode_bytes, 2).unwrap_or(0);
    let mode = read_u16_le(inode_bytes, 4).unwrap_or(0);
    let i_nb = read_u16_le(inode_bytes, 6).unwrap_or(0);
    let inode_type = erofs_mode_type(mode);
    let is_dir = inode_type == "directory";
    let (size, uid, gid, nlink, mtime, nsec, i_u, ino, startblk_hi) = if inode_version == 0 {
        let size = u64::from(read_u32_le(inode_bytes, 8).unwrap_or(0));
        let mtime_relative = read_u32_le(inode_bytes, 12).unwrap_or(0);
        let i_u = read_u32_le(inode_bytes, 16).unwrap_or(0);
        let ino = read_u32_le(inode_bytes, 20).unwrap_or(0);
        let uid = u32::from(read_u16_le(inode_bytes, 24).unwrap_or(0));
        let gid = u32::from(read_u16_le(inode_bytes, 26).unwrap_or(0));
        let nlink = if !is_dir && i_format & 0x10 != 0 {
            1u64
        } else {
            u64::from(i_nb)
        };
        let startblk_hi = if !is_dir && i_format & 0x10 != 0 {
            i_nb
        } else {
            0
        };
        (
            size,
            uid,
            gid,
            nlink,
            epoch.saturating_add(u64::from(mtime_relative)),
            fixed_nsec,
            i_u,
            ino,
            startblk_hi,
        )
    } else {
        let size = read_u64_le(inode_bytes, 8).unwrap_or(0);
        let i_u = read_u32_le(inode_bytes, 16).unwrap_or(0);
        let ino = read_u32_le(inode_bytes, 20).unwrap_or(0);
        let uid = read_u32_le(inode_bytes, 24).unwrap_or(0);
        let gid = read_u32_le(inode_bytes, 28).unwrap_or(0);
        let mtime = read_u64_le(inode_bytes, 32).unwrap_or(0);
        let nsec = read_u32_le(inode_bytes, 40).unwrap_or(0);
        let nlink = u64::from(read_u32_le(inode_bytes, 44).unwrap_or(0));
        let startblk_hi = i_nb;
        (size, uid, gid, nlink, mtime, nsec, i_u, ino, startblk_hi)
    };
    let xattr_isize = if i_xattr_icount == 0 {
        0usize
    } else {
        12usize
            .checked_add(
                4usize
                    .checked_mul(usize::from(i_xattr_icount).saturating_sub(1))
                    .ok_or_else(|| "erofs: xattr size overflow".to_string())?,
            )
            .ok_or_else(|| "erofs: xattr size overflow".to_string())?
    };
    let start_block = u64::from(i_u) | (u64::from(startblk_hi) << 32);

    let root_inode = json!({
        "offset": inode_offset_u64,
        "nid": root_nid,
        "inode_version": if inode_version == 0 { "compact" } else { "extended" },
        "inode_size": inode_size,
        "format": i_format,
        "type": inode_type,
        "mode": format!("{:04o}", mode & 0o7777),
        "mode_raw": mode,
        "uid": uid,
        "gid": gid,
        "nlink": nlink,
        "size": size,
        "mtime": mtime,
        "mtime_nsec": nsec,
        "datalayout": erofs_data_layout_name(datalayout),
        "datalayout_code": datalayout,
        "start_block": start_block,
        "startblk_hi": startblk_hi,
        "i_u": i_u,
        "inode_number": ino,
        "xattr_icount": i_xattr_icount,
        "xattr_size": xattr_isize,
        "dot_omitted": is_dir && i_format & 0x10 != 0,
    });

    let root_directory = if is_dir {
        extract_erofs_directory(
            bytes,
            inode_offset,
            inode_size,
            xattr_isize,
            datalayout,
            size,
            start_block,
            block_size,
            dir_block_size,
        )?
    } else {
        Value::Null
    };

    Ok(json!({
        "format": "erofs",
        "magic": "0xe0f5e1e2",
        "version": 1,
        "superblock": {
            "offset": EROFS_SUPER_OFFSET,
            "size": superblock_size,
            "checksum": checksum,
            "blkszbits": blkszbits,
            "block_size": block_size,
            "dirblkbits": dirblkbits_raw,
            "dir_block_size": dir_block_size,
            "sb_extslots": sb_extslots,
            "root_nid": root_nid,
            "inos": inos,
            "blocks": blocks,
            "blocks_lo": blocks_lo,
            "meta_blkaddr": meta_blkaddr,
            "xattr_blkaddr": xattr_blkaddr,
            "epoch": epoch,
            "fixed_nsec": fixed_nsec,
            "build_time": build_time,
            "uuid": format_uuid_be(uuid),
            "volume_name": volume_name,
            "extra_devices": extra_devices,
            "devt_slotoff": devt_slotoff,
            "available_compr_algs": available_compr_algs,
            "xattr_prefix_count": xattr_prefix_count,
            "xattr_prefix_start": xattr_prefix_start,
            "packed_nid": packed_nid,
            "feature_compat": {
                "raw": feature_compat,
                "names": erofs_feature_names(feature_compat, &compat_names),
                "unknown_bits": feature_compat & !compat_known,
            },
            "feature_incompat": {
                "raw": feature_incompat,
                "names": erofs_feature_names(feature_incompat, &incompat_names),
                "unknown_bits": feature_incompat & !incompat_known,
            },
        },
        "root_inode": root_inode,
        "root_directory": root_directory,
    }))
}

#[allow(clippy::too_many_arguments)]
fn extract_erofs_directory(
    bytes: &[u8],
    inode_offset: usize,
    inode_size: usize,
    xattr_isize: usize,
    datalayout: u8,
    dir_size: u64,
    start_block: u64,
    block_size: u64,
    dir_block_size: u64,
) -> Result<Value, String> {
    if dir_size > MAX_EROFS_DIR_BYTES {
        return Err(format!(
            "erofs: root directory size {dir_size} exceeds the {MAX_EROFS_DIR_BYTES} byte limit"
        ));
    }
    let data = match datalayout {
        0 => {
            let offset = start_block
                .checked_mul(block_size)
                .ok_or_else(|| "erofs: directory data offset overflow".to_string())?;
            let end = offset
                .checked_add(dir_size)
                .ok_or_else(|| "erofs: directory data range overflow".to_string())?;
            if end > bytes.len() as u64 {
                return Err(format!(
                    "erofs: root directory data {offset}..{end} exceeds the {} byte file",
                    bytes.len()
                ));
            }
            let start = usize::try_from(offset)
                .map_err(|_| "erofs: directory offset exceeds addressable memory".to_string())?;
            let length = usize::try_from(dir_size)
                .map_err(|_| "erofs: directory size exceeds addressable memory".to_string())?;
            read_slice(bytes, start, length)
                .ok_or_else(|| "erofs: truncated root directory data".to_string())?
                .to_vec()
        }
        2 => {
            let mut data = Vec::new();
            let total = usize::try_from(dir_size)
                .map_err(|_| "erofs: directory size exceeds addressable memory".to_string())?;
            let full_blocks = dir_size / block_size;
            let tail = dir_size % block_size;
            if full_blocks > 0 {
                let offset = start_block
                    .checked_mul(block_size)
                    .ok_or_else(|| "erofs: directory data offset overflow".to_string())?;
                let full_bytes = full_blocks
                    .checked_mul(block_size)
                    .ok_or_else(|| "erofs: directory data size overflow".to_string())?;
                let end = offset
                    .checked_add(full_bytes)
                    .ok_or_else(|| "erofs: directory data range overflow".to_string())?;
                if end > bytes.len() as u64 {
                    return Err(format!(
                        "erofs: root directory blocks {offset}..{end} exceed the {} byte file",
                        bytes.len()
                    ));
                }
                let start = usize::try_from(offset).map_err(|_| {
                    "erofs: directory offset exceeds addressable memory".to_string()
                })?;
                let length = usize::try_from(full_bytes)
                    .map_err(|_| "erofs: directory size exceeds addressable memory".to_string())?;
                let slice = read_slice(bytes, start, length)
                    .ok_or_else(|| "erofs: truncated root directory blocks".to_string())?;
                data.extend_from_slice(slice);
            }
            if tail > 0 {
                let inline_offset = inode_offset
                    .checked_add(inode_size)
                    .and_then(|offset| offset.checked_add(xattr_isize))
                    .ok_or_else(|| "erofs: inline directory offset overflow".to_string())?;
                let tail_len = usize::try_from(tail).map_err(|_| {
                    "erofs: inline directory size exceeds addressable memory".to_string()
                })?;
                let end = inline_offset
                    .checked_add(tail_len)
                    .ok_or_else(|| "erofs: inline directory range overflow".to_string())?;
                if end > bytes.len() {
                    return Err(format!(
                        "erofs: inline root directory data {inline_offset}..{end} exceeds the {} byte file",
                        bytes.len()
                    ));
                }
                let slice = read_slice(bytes, inline_offset, tail_len)
                    .ok_or_else(|| "erofs: truncated inline directory data".to_string())?;
                data.extend_from_slice(slice);
            }
            if data.len() > total {
                data.truncate(total);
            }
            data
        }
        other => {
            return Ok(json!({
                "supported": false,
                "data_layout": erofs_data_layout_name(other),
                "data_layout_code": other,
                "entries": [],
                "entry_count": 0,
                "truncated": false,
                "note": "directory data layout is compressed or chunk-based and is not decoded",
            }));
        }
    };

    let dir_block_size_usize = usize::try_from(dir_block_size)
        .map_err(|_| "erofs: directory block size exceeds addressable memory".to_string())?;
    if dir_block_size_usize < 12 {
        return Err("erofs: directory block size is smaller than a dirent".to_string());
    }
    let block_count = if data.is_empty() {
        0
    } else {
        data.len().div_ceil(dir_block_size_usize)
    };
    let mut entries = Vec::new();
    let mut name_bytes_total = 0usize;
    let mut truncated = false;
    'blocks: for block_index in 0..block_count {
        let block_start = block_index
            .checked_mul(dir_block_size_usize)
            .ok_or_else(|| "erofs: directory block offset overflow".to_string())?;
        if block_start >= data.len() {
            break;
        }
        let block_end = block_start
            .saturating_add(dir_block_size_usize)
            .min(data.len());
        let block = &data[block_start..block_end];
        if block.len() < 12 {
            if block.iter().all(|&byte| byte == 0) {
                continue;
            }
            return Err(format!(
                "erofs: directory block {block_index} is truncated ({} bytes)",
                block.len()
            ));
        }
        let mask = dir_block_size_usize.saturating_sub(1);
        let first_nameoff = usize::from(read_u16_le(block, 8).unwrap_or(0)) & mask;
        let dirent_count = first_nameoff / 12;
        if dirent_count == 0 {
            if block.iter().all(|&byte| byte == 0) {
                continue;
            }
            return Err(format!(
                "erofs: directory block {block_index} has no entries"
            ));
        }
        if dirent_count
            .checked_mul(12)
            .is_none_or(|end| end > block.len())
            || first_nameoff > block.len()
        {
            return Err(format!(
                "erofs: directory block {block_index} dirent area exceeds the block"
            ));
        }
        for dirent_index in 0..dirent_count {
            if entries.len() >= MAX_EROFS_DIR_ENTRIES
                || name_bytes_total >= MAX_EROFS_DIR_NAME_BYTES
            {
                truncated = true;
                break 'blocks;
            }
            let dirent_offset = dirent_index * 12;
            let nid = read_u64_le(block, dirent_offset).unwrap_or(0);
            let nameoff_raw = read_u16_le(block, dirent_offset + 8).unwrap_or(0);
            let name_start = usize::from(nameoff_raw) & mask;
            let file_type = block.get(dirent_offset + 10).copied().unwrap_or(0);
            let name_end = if dirent_index + 1 < dirent_count {
                let next_raw = read_u16_le(block, (dirent_index + 1) * 12 + 8).unwrap_or(0);
                usize::from(next_raw) & mask
            } else {
                block.len()
            };
            if name_start < first_nameoff
                || name_start > name_end
                || name_end > block.len()
                || name_start >= block.len()
            {
                return Err(format!(
                    "erofs: directory entry {dirent_index} in block {block_index} has invalid name bounds"
                ));
            }
            let raw_name = &block[name_start..name_end];
            let name_len = raw_name
                .iter()
                .position(|&byte| byte == 0)
                .unwrap_or(raw_name.len());
            let name_bytes = &raw_name[..name_len];
            if name_bytes.len() > 255 {
                return Err(format!(
                    "erofs: directory entry name exceeds 255 bytes in block {block_index}"
                ));
            }
            if name_bytes.contains(&b'/') {
                return Err(format!(
                    "erofs: directory entry name contains '/' in block {block_index}"
                ));
            }
            name_bytes_total = name_bytes_total.saturating_add(name_bytes.len());
            let name = String::from_utf8_lossy(name_bytes).to_string();
            entries.push(json!({
                "name": name,
                "nid": nid,
                "file_type": erofs_file_type(file_type),
                "file_type_code": file_type,
            }));
        }
    }

    Ok(json!({
        "supported": true,
        "data_layout": erofs_data_layout_name(datalayout),
        "data_layout_code": datalayout,
        "data_size": dir_size,
        "block_size": dir_block_size,
        "block_count": block_count,
        "entries": entries,
        "entry_count": entries.len(),
        "truncated": truncated,
    }))
}

#[cfg(test)]
#[path = "../../tests/unit/diff/disk_images.rs"]
mod tests;
