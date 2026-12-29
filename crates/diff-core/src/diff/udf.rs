//! Bounded ECMA-167/UDF filesystem image metadata parser.
//!
//! Supports UDF detection through the Volume Recognition Sequence
//! (`BEA01`/`NSR02`/`NSR03`/`TEA01` in 2048-byte sectors starting at sector
//! 16) and/or a validated Anchor Volume Descriptor Pointer at sector 256 or
//! 16. Volume descriptors (Primary, Partition, Logical Volume, Implementation
//! Use, Unallocated Space and Terminating) are parsed with descriptor tag
//! identifier/checksum/location validation. The root File Set Descriptor,
//! root File Entry and bounded root File Identifier Descriptor directory
//! entries are decoded when present; file payloads are never extracted and
//! subdirectories are not recursed into.

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

const UDF_SECTOR_SIZE: usize = 2048;
const UDF_VRS_START_SECTOR: usize = 16;
const UDF_VRS_MAX_SECTORS: usize = 32;
const UDF_ANCHOR_SECTORS: [u64; 2] = [256, 16];
const UDF_MAX_VDS_SECTORS: usize = 64;
const UDF_MAX_PARTITION_MAPS: usize = 64;
const UDF_MAX_PARTITIONS: usize = 64;
const UDF_MAX_UNALLOCATED_EXTENTS: usize = 64;
const UDF_MAX_DIRECTORY_ENTRIES: usize = 1024;
const UDF_MAX_DIRECTORY_BYTES: usize = 256 * 1024;
const UDF_MAX_EXTENTS: usize = 64;
const UDF_MAX_TOTAL_ENTRIES: usize = 4096;
const UDF_MAX_DEPTH: usize = 8;
const UDF_MAX_DIRECTORIES: usize = 128;
const UDF_MAX_CHUNKS: usize = 4096;
const UDF_MAX_PAYLOAD_BYTES: usize = 2 * 1024 * 1024;
const UDF_MAX_FILE_PAYLOAD_BYTES: usize = 512 * 1024;
const UDF_PREVIEW_BYTES: usize = 64;
const UDF_MAX_PATH_BYTES: usize = 1024;

const TAG_IDENT_PVD: u16 = 0x0001;
const TAG_IDENT_AVDP: u16 = 0x0002;
const TAG_IDENT_VDP: u16 = 0x0003;
const TAG_IDENT_IUVD: u16 = 0x0004;
const TAG_IDENT_PD: u16 = 0x0005;
const TAG_IDENT_LVD: u16 = 0x0006;
const TAG_IDENT_USD: u16 = 0x0007;
const TAG_IDENT_TD: u16 = 0x0008;
const TAG_IDENT_FSD: u16 = 0x0100;
const TAG_IDENT_FID: u16 = 0x0101;
const TAG_IDENT_FE: u16 = 0x0105;
const TAG_IDENT_EFE: u16 = 0x010a;

fn read_slice(bytes: &[u8], offset: usize, len: usize) -> Option<&[u8]> {
    let end = offset.checked_add(len)?;
    bytes.get(offset..end)
}

fn read_u8(bytes: &[u8], offset: usize) -> Option<u8> {
    bytes.get(offset).copied()
}

fn read_u16_le(bytes: &[u8], offset: usize) -> Option<u16> {
    let slice: [u8; 2] = read_slice(bytes, offset, 2)?.try_into().ok()?;
    Some(u16::from_le_bytes(slice))
}

fn read_u32_le(bytes: &[u8], offset: usize) -> Option<u32> {
    let slice: [u8; 4] = read_slice(bytes, offset, 4)?.try_into().ok()?;
    Some(u32::from_le_bytes(slice))
}

fn read_u64_le(bytes: &[u8], offset: usize) -> Option<u64> {
    let slice: [u8; 8] = read_slice(bytes, offset, 8)?.try_into().ok()?;
    Some(u64::from_le_bytes(slice))
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut output = String::with_capacity(bytes.len().saturating_mul(2));
    for byte in bytes {
        let _ = write!(output, "{byte:02x}");
    }
    output
}

fn align4(value: usize) -> Option<usize> {
    value.checked_add(3).map(|value| value & !3)
}

fn crc_itu_t(data: &[u8]) -> u16 {
    let mut crc = 0u16;
    for &byte in data {
        crc ^= u16::from(byte) << 8;
        for _ in 0..8 {
            if crc & 0x8000 != 0 {
                crc = (crc << 1) ^ 0x1021;
            } else {
                crc <<= 1;
            }
        }
    }
    crc
}

#[derive(Debug, Clone)]
struct UdfTag {
    identifier: u16,
    version: u16,
    checksum: u8,
    reserved: u8,
    serial_number: u16,
    crc: u16,
    crc_length: u16,
    location: u32,
    crc_valid: bool,
}

impl UdfTag {
    fn to_json(&self) -> Value {
        json!({
            "identifier": self.identifier,
            "identifier_hex": format!("0x{:04x}", self.identifier),
            "version": self.version,
            "checksum": self.checksum,
            "checksum_valid": true,
            "reserved": self.reserved,
            "serial_number": self.serial_number,
            "crc": self.crc,
            "crc_length": self.crc_length,
            "crc_valid": self.crc_valid,
            "location": self.location,
        })
    }
}

fn parse_udf_tag(block: &[u8]) -> Result<UdfTag, String> {
    if block.len() < 16 {
        return Err("udf: descriptor tag is truncated".to_string());
    }
    let identifier =
        read_u16_le(block, 0).ok_or_else(|| "udf: truncated tag identifier".to_string())?;
    let version = read_u16_le(block, 2).ok_or_else(|| "udf: truncated tag version".to_string())?;
    let checksum = read_u8(block, 4).ok_or_else(|| "udf: truncated tag checksum".to_string())?;
    let reserved =
        read_u8(block, 5).ok_or_else(|| "udf: truncated tag reserved byte".to_string())?;
    let serial_number =
        read_u16_le(block, 6).ok_or_else(|| "udf: truncated tag serial number".to_string())?;
    let crc = read_u16_le(block, 8).ok_or_else(|| "udf: truncated tag CRC".to_string())?;
    let crc_length =
        read_u16_le(block, 10).ok_or_else(|| "udf: truncated tag CRC length".to_string())?;
    let location =
        read_u32_le(block, 12).ok_or_else(|| "udf: truncated tag location".to_string())?;
    let mut computed = 0u8;
    for (index, &byte) in block.iter().take(16).enumerate() {
        if index != 4 {
            computed = computed.wrapping_add(byte);
        }
    }
    if computed != checksum {
        return Err(format!(
            "udf: descriptor tag checksum mismatch at block {location} (stored 0x{checksum:02x}, computed 0x{computed:02x})"
        ));
    }
    let crc_length_usize = usize::from(crc_length);
    let crc_valid = match crc_length_usize.checked_add(16) {
        Some(end) if end <= block.len() => crc_itu_t(&block[16..end]) == crc,
        _ => false,
    };
    Ok(UdfTag {
        identifier,
        version,
        checksum,
        reserved,
        serial_number,
        crc,
        crc_length,
        location,
        crc_valid,
    })
}

fn validate_udf_tag(block: &[u8], expected_location: u32) -> Result<UdfTag, String> {
    let tag = parse_udf_tag(block)?;
    if tag.location != expected_location {
        return Err(format!(
            "udf: descriptor tag location {} does not match expected {expected_location}",
            tag.location
        ));
    }
    Ok(tag)
}

// ---------------------------------------------------------------------------
// Detection helpers
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct UdfVrs {
    present: bool,
    descriptors: Vec<String>,
    nsr_version: Option<String>,
}

fn udf_volume_recognition(bytes: &[u8]) -> UdfVrs {
    let mut stage = 0u8;
    let mut descriptors = Vec::new();
    let mut nsr_version = None;
    for sector in UDF_VRS_START_SECTOR..UDF_VRS_MAX_SECTORS {
        let Some(base) = sector.checked_mul(UDF_SECTOR_SIZE) else {
            break;
        };
        let Some(ident) = read_slice(bytes, base.saturating_add(1), 5) else {
            break;
        };
        match ident {
            b"BEA01" => {
                stage = 1;
                descriptors.clear();
                descriptors.push("BEA01".to_string());
            }
            b"NSR02" | b"NSR03" if stage == 1 => {
                let text = String::from_utf8_lossy(ident).to_string();
                stage = 2;
                nsr_version = Some(text.clone());
                descriptors.push(text);
            }
            b"TEA01" if stage == 2 => {
                descriptors.push("TEA01".to_string());
                stage = 3;
                break;
            }
            _ => {}
        }
    }
    UdfVrs {
        present: stage == 3,
        descriptors,
        nsr_version,
    }
}

#[derive(Debug, Clone)]
struct UdfExtentAd {
    length: u32,
    location: u32,
}

impl UdfExtentAd {
    fn to_json(&self) -> Value {
        json!({
            "extent_length": self.length,
            "location": self.location,
        })
    }
}

fn parse_extent_ad(block: &[u8], offset: usize) -> Option<UdfExtentAd> {
    Some(UdfExtentAd {
        length: read_u32_le(block, offset)?,
        location: read_u32_le(block, offset.checked_add(4)?)?,
    })
}

fn parse_long_ad(block: &[u8], offset: usize) -> Option<UdfLongAd> {
    let raw_length = read_u32_le(block, offset)?;
    let logical_block = read_u32_le(block, offset.checked_add(4)?)?;
    let partition_ref = read_u16_le(block, offset.checked_add(8)?)?;
    let imp_use = read_slice(block, offset.checked_add(10)?, 6)?;
    Some(UdfLongAd {
        length: raw_length & 0x3fff_ffff,
        extent_type: (raw_length >> 30) as u8,
        logical_block,
        partition_ref,
        imp_use_hex: hex(imp_use),
    })
}

#[derive(Debug, Clone)]
struct UdfLongAd {
    length: u32,
    extent_type: u8,
    logical_block: u32,
    partition_ref: u16,
    imp_use_hex: String,
}

impl UdfLongAd {
    fn to_json(&self) -> Value {
        json!({
            "extent_length": self.length,
            "extent_type": self.extent_type,
            "logical_block": self.logical_block,
            "partition_ref": self.partition_ref,
            "implementation_use_hex": self.imp_use_hex,
        })
    }
}

#[derive(Debug, Clone)]
struct UdfAnchor {
    sector: u64,
    tag: UdfTag,
    main: UdfExtentAd,
    reserve: UdfExtentAd,
}

fn find_udf_anchor(bytes: &[u8]) -> Result<UdfAnchor, String> {
    let mut errors = Vec::new();
    for sector in UDF_ANCHOR_SECTORS {
        let Some(offset) = sector.checked_mul(UDF_SECTOR_SIZE as u64) else {
            continue;
        };
        let Ok(offset) = usize::try_from(offset) else {
            continue;
        };
        let Some(block) = read_slice(bytes, offset, UDF_SECTOR_SIZE) else {
            errors.push(format!("sector {sector} is truncated"));
            continue;
        };
        let Ok(expected_location) = u32::try_from(sector) else {
            continue;
        };
        match validate_udf_tag(block, expected_location) {
            Ok(tag) if tag.identifier == TAG_IDENT_AVDP => {
                let main = parse_extent_ad(block, 16)
                    .ok_or_else(|| "udf: truncated anchor main extent".to_string())?;
                let reserve = parse_extent_ad(block, 24)
                    .ok_or_else(|| "udf: truncated anchor reserve extent".to_string())?;
                return Ok(UdfAnchor {
                    sector,
                    tag,
                    main,
                    reserve,
                });
            }
            Ok(tag) => errors.push(format!(
                "sector {sector} tag id {} is not an anchor",
                tag.identifier
            )),
            Err(error) => errors.push(format!("sector {sector}: {error}")),
        }
    }
    Err(format!(
        "udf: missing or invalid anchor volume descriptor pointer ({})",
        errors.join("; ")
    ))
}

fn vds_extent_valid(bytes: &[u8], extent: &UdfExtentAd) -> bool {
    if extent.length < UDF_SECTOR_SIZE as u32
        || !extent.length.is_multiple_of(UDF_SECTOR_SIZE as u32)
        || extent.location == 0
    {
        return false;
    }
    let Some(start) = u64::from(extent.location).checked_mul(UDF_SECTOR_SIZE as u64) else {
        return false;
    };
    let Some(end) = start.checked_add(u64::from(extent.length)) else {
        return false;
    };
    end <= bytes.len() as u64
}

fn has_anchor_candidate(bytes: &[u8]) -> bool {
    UDF_ANCHOR_SECTORS.iter().any(|&sector| {
        let Some(offset) = sector
            .checked_mul(UDF_SECTOR_SIZE as u64)
            .and_then(|offset| usize::try_from(offset).ok())
        else {
            return false;
        };
        read_slice(bytes, offset, UDF_SECTOR_SIZE)
            .is_some_and(|block| read_u16_le(block, 0) == Some(TAG_IDENT_AVDP))
    })
}

pub(crate) fn is_udf_volume(bytes: &[u8]) -> bool {
    if udf_volume_recognition(bytes).present {
        return true;
    }
    if !has_anchor_candidate(bytes) {
        return false;
    }
    let Ok(anchor) = find_udf_anchor(bytes) else {
        return false;
    };
    vds_extent_valid(bytes, &anchor.main) || vds_extent_valid(bytes, &anchor.reserve)
}

// ---------------------------------------------------------------------------
// Descriptor value decoders
// ---------------------------------------------------------------------------

fn decode_udf_payload(compression_id: u8, payload: &[u8]) -> String {
    let mut text = match compression_id {
        8 => payload
            .iter()
            .map(|&byte| char::from(byte))
            .collect::<String>(),
        16 => {
            let usable = payload.len() & !1;
            let mut units = Vec::with_capacity(usable / 2);
            for pair in payload[..usable].as_chunks::<2>().0 {
                units.push(u16::from_be_bytes(*pair));
            }
            String::from_utf16_lossy(&units)
        }
        _ => String::from_utf8_lossy(payload).into_owned(),
    };
    while text.ends_with('\0') {
        text.pop();
    }
    text
}

fn decode_udf_compressed(data: &[u8]) -> String {
    let Some((&compression_id, payload)) = data.split_first() else {
        return String::new();
    };
    decode_udf_payload(compression_id, payload)
}

fn decode_udf_dstring(field: &[u8]) -> String {
    if field.len() < 2 {
        return String::new();
    }
    let compression_id = field[0];
    let length = usize::from(field[1]);
    let available = field.len().saturating_sub(2);
    let taken = length.min(available);
    decode_udf_payload(compression_id, &field[2..2 + taken])
}

fn decode_fixed_text(bytes: &[u8]) -> String {
    let end = bytes
        .iter()
        .position(|&byte| byte == 0)
        .unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).trim().to_string()
}

fn parse_charspec(bytes: &[u8]) -> Option<Value> {
    let raw = read_slice(bytes, 0, 64)?;
    Some(json!({
        "type": raw.first().copied().unwrap_or(0),
        "information": decode_fixed_text(raw.get(1..).unwrap_or(&[])),
    }))
}

fn parse_regid(bytes: &[u8]) -> Option<Value> {
    let raw = read_slice(bytes, 0, 32)?;
    Some(json!({
        "flags": raw.first().copied().unwrap_or(0),
        "identifier": decode_fixed_text(raw.get(1..24).unwrap_or(&[])),
        "identifier_hex": hex(raw.get(1..24).unwrap_or(&[])),
        "suffix_hex": hex(raw.get(24..32).unwrap_or(&[])),
    }))
}

fn parse_domain_identifier(bytes: &[u8]) -> Option<Value> {
    let raw = read_slice(bytes, 0, 32)?;
    let suffix = raw.get(24..32).unwrap_or(&[]);
    let revision_raw = read_u16_le(suffix, 0).unwrap_or(0);
    let revision = format!("{}.{:02}", revision_raw >> 8, revision_raw & 0x00ff);
    let mut value = Map::new();
    value.insert(
        "flags".to_string(),
        json!(raw.first().copied().unwrap_or(0)),
    );
    value.insert(
        "identifier".to_string(),
        Value::String(decode_fixed_text(raw.get(1..24).unwrap_or(&[]))),
    );
    value.insert("revision_raw".to_string(), json!(revision_raw));
    value.insert("revision".to_string(), Value::String(revision));
    value.insert(
        "domain_flags".to_string(),
        json!(suffix.get(2).copied().unwrap_or(0)),
    );
    value.insert("suffix_hex".to_string(), Value::String(hex(suffix)));
    Some(Value::Object(value))
}

fn parse_udf_timestamp(bytes: &[u8]) -> Option<Value> {
    let raw = read_slice(bytes, 0, 12)?;
    let type_and_timezone = read_u16_le(raw, 0)?;
    let timestamp_type = (type_and_timezone >> 12) & 0x000f;
    let timezone_raw = type_and_timezone & 0x0fff;
    let timezone_minutes = if timezone_raw & 0x0800 != 0 {
        i32::from(timezone_raw) - 0x1000
    } else {
        i32::from(timezone_raw)
    };
    let year = i32::from(read_u16_le(raw, 2)?);
    let month = i32::from(read_u8(raw, 4)?);
    let day = i32::from(read_u8(raw, 5)?);
    let hour = i32::from(read_u8(raw, 6)?);
    let minute = i32::from(read_u8(raw, 7)?);
    let second = i32::from(read_u8(raw, 8)?);
    let centiseconds = i32::from(read_u8(raw, 9)?);
    let hundreds_microseconds = i32::from(read_u8(raw, 10)?);
    let microseconds = i32::from(read_u8(raw, 11)?);
    if year == 0
        || !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&minute)
        || !(0..=60).contains(&second)
    {
        return None;
    }
    let fraction_micros = centiseconds * 10_000 + hundreds_microseconds * 100 + microseconds;
    let fraction = if fraction_micros > 0 {
        format!(".{fraction_micros:06}")
    } else {
        String::new()
    };
    let iso = format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}{fraction}");
    Some(json!({
        "iso": iso,
        "type": timestamp_type,
        "timezone_minutes": timezone_minutes,
        "year": year,
        "month": month,
        "day": day,
        "hour": hour,
        "minute": minute,
        "second": second,
        "centiseconds": centiseconds,
        "hundreds_microseconds": hundreds_microseconds,
        "microseconds": microseconds,
    }))
}

// ---------------------------------------------------------------------------
// Volume descriptor parsers
// ---------------------------------------------------------------------------

struct ParsedPvd {
    value: Value,
    volume_identifier: String,
    volume_set_identifier: String,
}

fn parse_primary_descriptor(block: &[u8], tag: &UdfTag) -> Result<ParsedPvd, String> {
    let volume_descriptor_sequence_number = read_u32_le(block, 16).unwrap_or(0);
    let primary_volume_descriptor_number = read_u32_le(block, 20).unwrap_or(0);
    let volume_identifier = decode_udf_dstring(
        block
            .get(24..56)
            .ok_or_else(|| "udf: truncated PVD identifier".to_string())?,
    );
    let volume_sequence_number = read_u16_le(block, 56).unwrap_or(0);
    let maximum_volume_sequence_number = read_u16_le(block, 58).unwrap_or(0);
    let interchange_level = read_u16_le(block, 60).unwrap_or(0);
    let maximum_interchange_level = read_u16_le(block, 62).unwrap_or(0);
    let character_set_list = read_u32_le(block, 64).unwrap_or(0);
    let maximum_character_set_list = read_u32_le(block, 68).unwrap_or(0);
    let volume_set_identifier = decode_udf_dstring(
        block
            .get(72..200)
            .ok_or_else(|| "udf: truncated PVD volume set identifier".to_string())?,
    );
    let recording_date = block.get(376..388).and_then(parse_udf_timestamp);
    let value = json!({
        "tag": tag.to_json(),
        "volume_descriptor_sequence_number": volume_descriptor_sequence_number,
        "primary_volume_descriptor_number": primary_volume_descriptor_number,
        "volume_identifier": volume_identifier,
        "volume_sequence_number": volume_sequence_number,
        "maximum_volume_sequence_number": maximum_volume_sequence_number,
        "interchange_level": interchange_level,
        "maximum_interchange_level": maximum_interchange_level,
        "character_set_list": character_set_list,
        "maximum_character_set_list": maximum_character_set_list,
        "volume_set_identifier": volume_set_identifier,
        "descriptor_character_set": block.get(200..264).and_then(parse_charspec),
        "explanatory_character_set": block.get(264..328).and_then(parse_charspec),
        "volume_abstract": block.get(328..336).and_then(|bytes| {
            Some(json!({
                "extent_length": read_u32_le(bytes, 0)?,
                "location": read_u32_le(bytes, 4)?,
            }))
        }),
        "volume_copyright": block.get(336..344).and_then(|bytes| {
            Some(json!({
                "extent_length": read_u32_le(bytes, 0)?,
                "location": read_u32_le(bytes, 4)?,
            }))
        }),
        "application_identifier": parse_regid(block.get(344..376).unwrap_or(&[])),
        "recording_date_and_time": recording_date,
        "implementation_identifier": parse_regid(block.get(388..420).unwrap_or(&[])),
        "implementation_use_hex": hex(block.get(420..484).unwrap_or(&[])),
        "predecessor_volume_descriptor_sequence_location": read_u32_le(block, 484).unwrap_or(0),
        "flags": read_u16_le(block, 488).unwrap_or(0),
    });
    Ok(ParsedPvd {
        value,
        volume_identifier,
        volume_set_identifier,
    })
}

#[derive(Debug, Clone)]
struct UdfPartitionSummary {
    number: u16,
    start_location: u32,
}

struct ParsedPartition {
    value: Value,
    summary: UdfPartitionSummary,
}

fn parse_partition_descriptor(block: &[u8], tag: &UdfTag) -> Result<ParsedPartition, String> {
    let volume_descriptor_sequence_number = read_u32_le(block, 16).unwrap_or(0);
    let partition_flags = read_u16_le(block, 20).unwrap_or(0);
    let partition_number = read_u16_le(block, 22).unwrap_or(0);
    let partition_contents = block.get(24..56).and_then(parse_regid);
    let access_type = read_u32_le(block, 184).unwrap_or(0);
    let access_type_name = match access_type {
        0 => "none",
        1 => "read-only",
        2 => "write-once",
        3 => "rewritable",
        4 => "overwritable",
        _ => "unknown",
    };
    let partition_starting_location = read_u32_le(block, 188).unwrap_or(0);
    let partition_length = read_u32_le(block, 192).unwrap_or(0);
    let implementation_identifier = block.get(196..228).and_then(parse_regid);
    let value = json!({
        "tag": tag.to_json(),
        "volume_descriptor_sequence_number": volume_descriptor_sequence_number,
        "partition_flags": partition_flags,
        "partition_allocated": partition_flags & 0x0001 != 0,
        "partition_number": partition_number,
        "partition_contents": partition_contents,
        "partition_contents_use_hex": hex(block.get(56..184).unwrap_or(&[])),
        "access_type": access_type,
        "access_type_name": access_type_name,
        "partition_starting_location": partition_starting_location,
        "partition_length": partition_length,
        "implementation_identifier": implementation_identifier,
    });
    Ok(ParsedPartition {
        value,
        summary: UdfPartitionSummary {
            number: partition_number,
            start_location: partition_starting_location,
        },
    })
}

#[derive(Debug, Clone)]
struct UdfPartitionMap {
    partition_number: Option<u16>,
}

struct UdfLvdInfo {
    logical_block_size: u32,
    contents_use: UdfLongAd,
    partition_maps: Vec<UdfPartitionMap>,
}

struct ParsedLvd {
    value: Value,
    info: UdfLvdInfo,
    logical_volume_identifier: String,
}

fn parse_logical_volume_descriptor(block: &[u8], tag: &UdfTag) -> Result<ParsedLvd, String> {
    let volume_descriptor_sequence_number = read_u32_le(block, 16).unwrap_or(0);
    let descriptor_character_set = block.get(20..84).and_then(parse_charspec);
    let logical_volume_identifier = decode_udf_dstring(
        block
            .get(84..212)
            .ok_or_else(|| "udf: truncated LVD logical volume identifier".to_string())?,
    );
    let logical_block_size = read_u32_le(block, 212)
        .ok_or_else(|| "udf: truncated LVD logical block size".to_string())?;
    if !(512..=65_536).contains(&logical_block_size) || !logical_block_size.is_power_of_two() {
        return Err(format!(
            "udf: invalid logical volume block size {logical_block_size}"
        ));
    }
    let domain_identifier = block.get(216..248).and_then(parse_domain_identifier);
    let contents_use = parse_long_ad(block, 248)
        .ok_or_else(|| "udf: truncated LVD contents-use long_ad".to_string())?;
    let contents_use_hex = hex(block.get(248..264).unwrap_or(&[]));
    let map_table_length = read_u32_le(block, 264).unwrap_or(0);
    let number_of_partition_maps = read_u32_le(block, 268).unwrap_or(0);
    let implementation_identifier = block.get(272..304).and_then(parse_regid);
    let integrity_sequence_extent = parse_extent_ad(block, 432);

    let maps_start = 440usize;
    let available = block.len().saturating_sub(maps_start);
    let declared_length = usize::try_from(map_table_length).unwrap_or(usize::MAX);
    if map_table_length > 2048 {
        return Err(format!(
            "udf: partition map table length {map_table_length} exceeds descriptor size"
        ));
    }
    let map_bytes_available = declared_length.min(available);
    let mut partition_maps = Vec::new();
    let mut partition_maps_json = Vec::new();
    let mut maps_truncated = declared_length > available;
    let mut cursor = 0usize;
    let wanted_maps = usize::try_from(number_of_partition_maps).unwrap_or(usize::MAX);
    if wanted_maps > UDF_MAX_PARTITION_MAPS {
        maps_truncated = true;
    }
    let map_limit = wanted_maps.min(UDF_MAX_PARTITION_MAPS);
    for _ in 0..map_limit {
        let Some(header) = block.get(maps_start + cursor..maps_start + cursor + 2) else {
            maps_truncated = true;
            break;
        };
        let map_type = header.first().copied().unwrap_or(0);
        let map_length = usize::from(header.get(1).copied().unwrap_or(0));
        if map_length < 2 || cursor.saturating_add(map_length) > map_bytes_available {
            maps_truncated = true;
            break;
        }
        let map_slice = block
            .get(maps_start + cursor..maps_start + cursor + map_length)
            .unwrap_or(&[]);
        let (partition_number, partition_identifier) = match map_type {
            1 if map_length >= 6 => (read_u16_le(map_slice, 4), None),
            2 if map_length >= 40 => (
                read_u16_le(map_slice, 38),
                map_slice
                    .get(4..36)
                    .and_then(parse_regid)
                    .and_then(|value| {
                        value
                            .get("identifier")
                            .and_then(Value::as_str)
                            .map(str::to_string)
                    }),
            ),
            _ => (None, None),
        };
        let mut map_json = Map::new();
        map_json.insert("map_type".to_string(), json!(map_type));
        map_json.insert("map_length".to_string(), json!(map_length));
        map_json.insert("partition_number".to_string(), json!(partition_number));
        if let Some(identifier) = &partition_identifier {
            map_json.insert(
                "partition_identifier".to_string(),
                Value::String(identifier.clone()),
            );
        }
        partition_maps_json.push(Value::Object(map_json));
        partition_maps.push(UdfPartitionMap { partition_number });
        cursor = cursor.saturating_add(map_length);
    }
    if wanted_maps > partition_maps.len() {
        maps_truncated = true;
    }

    let value = json!({
        "tag": tag.to_json(),
        "volume_descriptor_sequence_number": volume_descriptor_sequence_number,
        "descriptor_character_set": descriptor_character_set,
        "logical_volume_identifier": logical_volume_identifier,
        "logical_block_size": logical_block_size,
        "domain_identifier": domain_identifier,
        "contents_use": contents_use.to_json(),
        "contents_use_hex": contents_use_hex,
        "map_table_length": map_table_length,
        "number_of_partition_maps": number_of_partition_maps,
        "partition_maps": partition_maps_json,
        "partition_maps_truncated": maps_truncated,
        "implementation_identifier": implementation_identifier,
        "implementation_use_hex": hex(block.get(304..432).unwrap_or(&[])),
        "integrity_sequence_extent": integrity_sequence_extent.map(|extent| extent.to_json()),
    });
    Ok(ParsedLvd {
        value,
        info: UdfLvdInfo {
            logical_block_size,
            contents_use,
            partition_maps,
        },
        logical_volume_identifier,
    })
}

struct ParsedIuvd {
    value: Value,
    logical_volume_identifier: Option<String>,
}

fn parse_implementation_use_descriptor(block: &[u8], tag: &UdfTag) -> ParsedIuvd {
    let volume_descriptor_sequence_number = read_u32_le(block, 16).unwrap_or(0);
    let implementation_identifier = block.get(20..52).and_then(parse_regid);
    let imp_use = block.get(52..512).unwrap_or(&[]);
    let lvi_charset = imp_use.get(0..64).and_then(parse_charspec);
    let logical_volume_identifier = imp_use
        .get(64..192)
        .map(decode_udf_dstring)
        .filter(|text| !text.is_empty());
    let lv_info1 = imp_use.get(192..228).map(decode_udf_dstring);
    let lv_info2 = imp_use.get(228..264).map(decode_udf_dstring);
    let lv_info3 = imp_use.get(264..300).map(decode_udf_dstring);
    let inner_implementation_identifier = imp_use.get(300..332).and_then(parse_regid);
    let value = json!({
        "tag": tag.to_json(),
        "volume_descriptor_sequence_number": volume_descriptor_sequence_number,
        "implementation_identifier": implementation_identifier,
        "logical_volume_identifier": logical_volume_identifier,
        "lvi_charset": lvi_charset,
        "lv_info1": lv_info1,
        "lv_info2": lv_info2,
        "lv_info3": lv_info3,
        "inner_implementation_identifier": inner_implementation_identifier,
    });
    ParsedIuvd {
        value,
        logical_volume_identifier,
    }
}

fn parse_unallocated_space_descriptor(block: &[u8], tag: &UdfTag) -> (Value, bool) {
    let volume_descriptor_sequence_number = read_u32_le(block, 16).unwrap_or(0);
    let num_alloc_descs = read_u32_le(block, 20).unwrap_or(0);
    let available = block.len().saturating_sub(24) / 8;
    let declared = usize::try_from(num_alloc_descs).unwrap_or(usize::MAX);
    let mut truncated = false;
    if declared > available || declared > UDF_MAX_UNALLOCATED_EXTENTS {
        truncated = true;
    }
    let count = declared.min(available).min(UDF_MAX_UNALLOCATED_EXTENTS);
    let mut extents = Vec::with_capacity(count);
    for index in 0..count {
        let Some(offset) = index
            .checked_mul(8)
            .and_then(|offset| offset.checked_add(24))
        else {
            truncated = true;
            break;
        };
        let Some(extent) = parse_extent_ad(block, offset) else {
            truncated = true;
            break;
        };
        extents.push(extent.to_json());
    }
    let value = json!({
        "tag": tag.to_json(),
        "volume_descriptor_sequence_number": volume_descriptor_sequence_number,
        "number_of_allocation_descriptors": num_alloc_descs,
        "allocation_descriptors": extents,
        "truncated": truncated,
    });
    (value, truncated)
}

// ---------------------------------------------------------------------------
// Root File Set Descriptor / File Entry / directory entries
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct UdfAllocationDescriptor {
    kind: &'static str,
    length: u32,
    extent_type: u8,
    logical_block: u32,
    partition_ref: u16,
    recorded_length: Option<u32>,
    information_length: Option<u32>,
}

impl UdfAllocationDescriptor {
    fn to_json(&self) -> Value {
        json!({
            "kind": self.kind,
            "length": self.length,
            "extent_type": self.extent_type,
            "logical_block": self.logical_block,
            "partition_ref": self.partition_ref,
            "recorded_length": self.recorded_length,
            "information_length": self.information_length,
        })
    }
}

struct UdfFileEntryLayout {
    value: Value,
    information_length: u64,
    allocation_type: u8,
    alloc_desc_offset: usize,
    allocations: Vec<UdfAllocationDescriptor>,
    alloc_descs_truncated: bool,
}

fn parse_udf_file_entry(block: &[u8], tag: &UdfTag) -> Result<UdfFileEntryLayout, String> {
    let extended = tag.identifier == TAG_IDENT_EFE;
    let minimum = if extended { 216 } else { 176 };
    if block.len() < minimum {
        return Err("udf: file entry is truncated".to_string());
    }
    let file_type = read_u8(block, 27).unwrap_or(0);
    let icb_flags = read_u16_le(block, 34).unwrap_or(0);
    let allocation_type = (icb_flags & 0x0007) as u8;
    let allocation_type_name = match allocation_type {
        0 => "short_ad",
        1 => "long_ad",
        2 => "extended_ad",
        3 => "in_icb",
        _ => "unknown",
    };
    let uid = read_u32_le(block, 36).unwrap_or(0);
    let gid = read_u32_le(block, 40).unwrap_or(0);
    let permissions = read_u32_le(block, 44).unwrap_or(0);
    let file_link_count = read_u16_le(block, 48).unwrap_or(0);
    let record_format = read_u8(block, 50).unwrap_or(0);
    let record_display_attributes = read_u8(block, 51).unwrap_or(0);
    let record_length = read_u32_le(block, 52).unwrap_or(0);
    let information_length = read_u64_le(block, 56).unwrap_or(0);
    let (
        object_size,
        logical_blocks_recorded,
        access_offset,
        modification_offset,
        create_offset,
        attribute_offset,
        extended_attr_icb_offset,
        implementation_id_offset,
        unique_id_offset,
        length_ea_offset,
        length_ad_offset,
    ) = if extended {
        (
            Some(read_u64_le(block, 64).unwrap_or(0)),
            read_u64_le(block, 72).unwrap_or(0),
            80usize,
            92usize,
            Some(104usize),
            116usize,
            136usize,
            168usize,
            200usize,
            208usize,
            212usize,
        )
    } else {
        (
            None,
            read_u64_le(block, 64).unwrap_or(0),
            72usize,
            84usize,
            None,
            96usize,
            112usize,
            128usize,
            160usize,
            168usize,
            172usize,
        )
    };
    let access_time = block
        .get(access_offset..access_offset + 12)
        .and_then(parse_udf_timestamp);
    let modification_time = block
        .get(modification_offset..modification_offset + 12)
        .and_then(parse_udf_timestamp);
    let create_time = create_offset
        .and_then(|offset| block.get(offset..offset + 12))
        .and_then(parse_udf_timestamp);
    let attribute_time = block
        .get(attribute_offset..attribute_offset + 12)
        .and_then(parse_udf_timestamp);
    let checkpoint = if extended {
        read_u32_le(block, 128).unwrap_or(0)
    } else {
        read_u32_le(block, 108).unwrap_or(0)
    };
    let extended_attr_icb = block
        .get(extended_attr_icb_offset..extended_attr_icb_offset + 16)
        .and_then(|bytes| parse_long_ad(bytes, 0));
    let stream_directory_icb = if extended {
        block
            .get(152..168)
            .and_then(|bytes| parse_long_ad(bytes, 0))
    } else {
        None
    };
    let implementation_identifier = block
        .get(implementation_id_offset..implementation_id_offset + 32)
        .and_then(parse_regid);
    let unique_id = read_u64_le(block, unique_id_offset).unwrap_or(0);
    let length_extended_attr = read_u32_le(block, length_ea_offset).unwrap_or(0);
    let length_alloc_descs = read_u32_le(block, length_ad_offset).unwrap_or(0);
    let header_size = minimum;
    let alloc_desc_offset = usize::try_from(length_extended_attr)
        .ok()
        .and_then(|length| header_size.checked_add(length))
        .ok_or_else(|| "udf: file entry extended attribute offset overflow".to_string())?;
    if alloc_desc_offset > block.len() {
        return Err("udf: file entry extended attributes exceed block".to_string());
    }
    let file_type_name = match file_type {
        0 => "undefined",
        1 => "unallocated-space-entry",
        2 => "partition-integrity-entry",
        3 => "indirect-entry",
        4 => "directory",
        5 => "regular",
        6 => "block-device",
        7 => "character-device",
        8 => "extended-attribute",
        9 => "fifo",
        10 => "socket",
        11 => "terminal-entry",
        12 => "symlink",
        13 => "stream-directory",
        _ => "unknown",
    };

    let mut allocations = Vec::new();
    let mut alloc_descs_truncated = false;
    if allocation_type != 3 {
        let descriptor_size = match allocation_type {
            0 => 8usize,
            1 => 16usize,
            2 => 20usize,
            _ => {
                alloc_descs_truncated = true;
                0
            }
        };
        if descriptor_size > 0 {
            let Ok(length_alloc_descs_usize) = usize::try_from(length_alloc_descs) else {
                return Err(
                    "udf: allocation descriptor length does not fit in address space".to_string(),
                );
            };
            let alloc_desc_end = alloc_desc_offset
                .checked_add(length_alloc_descs_usize)
                .ok_or_else(|| "udf: allocation descriptor range overflow".to_string())?;
            if alloc_desc_end > block.len() {
                return Err("udf: allocation descriptors exceed file entry block".to_string());
            }
            if !length_alloc_descs_usize.is_multiple_of(descriptor_size) {
                alloc_descs_truncated = true;
            }
            let declared_count = length_alloc_descs_usize / descriptor_size;
            if declared_count > UDF_MAX_EXTENTS {
                alloc_descs_truncated = true;
            }
            for index in 0..declared_count.min(UDF_MAX_EXTENTS) {
                let Some(offset) = index
                    .checked_mul(descriptor_size)
                    .and_then(|offset| offset.checked_add(alloc_desc_offset))
                else {
                    alloc_descs_truncated = true;
                    break;
                };
                let Some(slice) = block.get(offset..offset.saturating_add(descriptor_size)) else {
                    alloc_descs_truncated = true;
                    break;
                };
                match allocation_type {
                    0 => {
                        let raw_length = read_u32_le(slice, 0).unwrap_or(0);
                        allocations.push(UdfAllocationDescriptor {
                            kind: "short_ad",
                            length: raw_length & 0x3fff_ffff,
                            extent_type: (raw_length >> 30) as u8,
                            logical_block: read_u32_le(slice, 4).unwrap_or(0),
                            partition_ref: 0,
                            recorded_length: None,
                            information_length: None,
                        });
                    }
                    1 => {
                        if let Some(long) = parse_long_ad(slice, 0) {
                            allocations.push(UdfAllocationDescriptor {
                                kind: "long_ad",
                                length: long.length,
                                extent_type: long.extent_type,
                                logical_block: long.logical_block,
                                partition_ref: long.partition_ref,
                                recorded_length: None,
                                information_length: None,
                            });
                        }
                    }
                    2 => {
                        let raw_length = read_u32_le(slice, 0).unwrap_or(0);
                        allocations.push(UdfAllocationDescriptor {
                            kind: "extended_ad",
                            length: raw_length & 0x3fff_ffff,
                            extent_type: (raw_length >> 30) as u8,
                            logical_block: read_u32_le(slice, 12).unwrap_or(0),
                            partition_ref: read_u16_le(slice, 16).unwrap_or(0),
                            recorded_length: read_u32_le(slice, 4),
                            information_length: read_u32_le(slice, 8),
                        });
                    }
                    _ => {}
                }
            }
        }
    }

    let mut entry = Map::new();
    entry.insert("tag".to_string(), tag.to_json());
    entry.insert("file_type".to_string(), json!(file_type));
    entry.insert(
        "file_type_name".to_string(),
        Value::String(file_type_name.to_string()),
    );
    entry.insert("icb_flags".to_string(), json!(icb_flags));
    entry.insert(
        "allocation_type".to_string(),
        Value::String(allocation_type_name.to_string()),
    );
    entry.insert("allocation_type_code".to_string(), json!(allocation_type));
    entry.insert("uid".to_string(), json!(uid));
    entry.insert("gid".to_string(), json!(gid));
    entry.insert("permissions".to_string(), json!(permissions));
    entry.insert("file_link_count".to_string(), json!(file_link_count));
    entry.insert("record_format".to_string(), json!(record_format));
    entry.insert(
        "record_display_attributes".to_string(),
        json!(record_display_attributes),
    );
    entry.insert("record_length".to_string(), json!(record_length));
    entry.insert("information_length".to_string(), json!(information_length));
    if let Some(size) = object_size {
        entry.insert("object_size".to_string(), json!(size));
    }
    entry.insert(
        "logical_blocks_recorded".to_string(),
        json!(logical_blocks_recorded),
    );
    entry.insert(
        "access_time".to_string(),
        access_time.unwrap_or(Value::Null),
    );
    entry.insert(
        "modification_time".to_string(),
        modification_time.unwrap_or(Value::Null),
    );
    entry.insert(
        "attribute_time".to_string(),
        attribute_time.unwrap_or(Value::Null),
    );
    if let Some(create) = create_time {
        entry.insert("create_time".to_string(), create);
    }
    entry.insert("checkpoint".to_string(), json!(checkpoint));
    entry.insert(
        "extended_attribute_icb".to_string(),
        extended_attr_icb
            .map(|value| value.to_json())
            .unwrap_or(Value::Null),
    );
    if let Some(stream) = stream_directory_icb {
        entry.insert("stream_directory_icb".to_string(), stream.to_json());
    }
    entry.insert(
        "implementation_identifier".to_string(),
        implementation_identifier.unwrap_or(Value::Null),
    );
    entry.insert("unique_id".to_string(), json!(unique_id));
    entry.insert(
        "length_extended_attributes".to_string(),
        json!(length_extended_attr),
    );
    entry.insert(
        "length_allocation_descriptors".to_string(),
        json!(length_alloc_descs),
    );
    entry.insert(
        "allocation_descriptors".to_string(),
        Value::Array(
            allocations
                .iter()
                .map(UdfAllocationDescriptor::to_json)
                .collect(),
        ),
    );
    entry.insert(
        "allocation_descriptors_truncated".to_string(),
        Value::Bool(alloc_descs_truncated),
    );
    Ok(UdfFileEntryLayout {
        value: Value::Object(entry),
        information_length,
        allocation_type,
        alloc_desc_offset,
        allocations,
        alloc_descs_truncated,
    })
}

fn resolve_partition(
    partitions: &[UdfPartitionSummary],
    lvd: &UdfLvdInfo,
    partition_ref: u16,
) -> Option<UdfPartitionSummary> {
    let reference_index = usize::from(partition_ref);
    if let Some(map) = lvd.partition_maps.get(reference_index)
        && let Some(number) = map.partition_number
        && let Some(found) = partitions
            .iter()
            .find(|partition| partition.number == number)
    {
        return Some(found.clone());
    }
    if let Some(found) = partitions
        .iter()
        .find(|partition| partition.number == partition_ref)
    {
        return Some(found.clone());
    }
    if let Some(found) = partitions.get(reference_index) {
        return Some(found.clone());
    }
    if partitions.len() == 1 {
        return partitions.first().cloned();
    }
    None
}

fn partition_block_offset(
    bytes_len: usize,
    partition: &UdfPartitionSummary,
    logical_block_size: u32,
    logical_block: u32,
) -> Option<usize> {
    let partition_start =
        u64::from(partition.start_location).checked_mul(UDF_SECTOR_SIZE as u64)?;
    let relative = u64::from(logical_block).checked_mul(u64::from(logical_block_size))?;
    let offset = partition_start.checked_add(relative)?;
    let end = offset.checked_add(u64::from(logical_block_size))?;
    if end > bytes_len as u64 {
        return None;
    }
    usize::try_from(offset).ok()
}

#[derive(Debug, Clone)]
struct UdfFidEntry {
    map: Map<String, Value>,
    name: String,
    directory: bool,
    deleted: bool,
    parent: bool,
    icb: Option<UdfLongAd>,
}

struct UdfDirectoryParse {
    entries: Vec<UdfFidEntry>,
    truncated: bool,
}

fn parse_udf_directory_entries(data: &[u8], entry_limit: usize) -> UdfDirectoryParse {
    let mut entries = Vec::new();
    let mut offset = 0usize;
    let mut truncated = false;
    while offset < data.len() {
        if entries.len() >= entry_limit {
            truncated = true;
            break;
        }
        let Some(remaining) = data.len().checked_sub(offset) else {
            break;
        };
        if remaining < 38 {
            if data
                .get(offset..)
                .is_some_and(|tail| tail.iter().any(|&byte| byte != 0))
            {
                truncated = true;
            }
            break;
        }
        let Some(header) = data.get(offset..offset.saturating_add(38)) else {
            truncated = true;
            break;
        };
        let tag = match parse_udf_tag(header) {
            Ok(tag) => tag,
            Err(_) => {
                truncated = true;
                break;
            }
        };
        if tag.identifier != TAG_IDENT_FID {
            truncated = true;
            break;
        }
        let file_version_number = read_u16_le(header, 16).unwrap_or(0);
        let file_characteristics = read_u8(header, 18).unwrap_or(0);
        let length_file_ident = usize::from(read_u8(header, 19).unwrap_or(0));
        let icb = parse_long_ad(header, 20);
        let length_imp_use = usize::from(read_u16_le(header, 36).unwrap_or(0));
        let Some(record_length) = 38usize
            .checked_add(length_imp_use)
            .and_then(|value| value.checked_add(length_file_ident))
            .and_then(align4)
        else {
            truncated = true;
            break;
        };
        if record_length < 38
            || offset
                .checked_add(record_length)
                .is_none_or(|end| end > data.len())
        {
            truncated = true;
            break;
        }
        let Some(record) = data.get(offset..offset + record_length) else {
            truncated = true;
            break;
        };
        let imp_use_start = 38usize;
        let imp_use_end = imp_use_start.saturating_add(length_imp_use);
        let name_start = imp_use_end;
        let name_end = name_start.saturating_add(length_file_ident);
        let name = record
            .get(name_start..name_end)
            .map(decode_udf_compressed)
            .unwrap_or_default();
        let hidden = file_characteristics & 0x01 != 0;
        let directory = file_characteristics & 0x02 != 0;
        let deleted = file_characteristics & 0x04 != 0;
        let parent = file_characteristics & 0x08 != 0;
        let metadata = file_characteristics & 0x10 != 0;
        let mut entry = Map::new();
        entry.insert("name".to_string(), Value::String(name.clone()));
        entry.insert(
            "file_version_number".to_string(),
            json!(file_version_number),
        );
        entry.insert(
            "file_characteristics".to_string(),
            json!(file_characteristics),
        );
        entry.insert("hidden".to_string(), Value::Bool(hidden));
        entry.insert("directory".to_string(), Value::Bool(directory));
        entry.insert("deleted".to_string(), Value::Bool(deleted));
        entry.insert("parent".to_string(), Value::Bool(parent));
        entry.insert("metadata".to_string(), Value::Bool(metadata));
        entry.insert(
            "icb".to_string(),
            icb.as_ref().map(UdfLongAd::to_json).unwrap_or(Value::Null),
        );
        entry.insert(
            "implementation_use_hex".to_string(),
            Value::String(hex(record.get(imp_use_start..imp_use_end).unwrap_or(&[]))),
        );
        entry.insert(
            "raw_sha256".to_string(),
            Value::String(hex(&Sha256::digest(record))),
        );
        entries.push(UdfFidEntry {
            map: entry,
            name,
            directory,
            deleted,
            parent,
            icb,
        });
        offset = offset.saturating_add(record_length);
    }
    UdfDirectoryParse { entries, truncated }
}

struct UdfDataRead {
    data: Vec<u8>,
    truncated: bool,
    cycle: bool,
    extents: Vec<Value>,
    chunks: usize,
}

#[allow(clippy::too_many_arguments)]
fn read_udf_file_data(
    bytes: &[u8],
    block: &[u8],
    file_entry: &UdfFileEntryLayout,
    icb_partition_ref: u16,
    lvd: &UdfLvdInfo,
    partitions: &[UdfPartitionSummary],
    logical_block_size: u32,
    max_bytes: usize,
    max_chunks: usize,
) -> UdfDataRead {
    let declared = file_entry.information_length;
    let max_u64 = u64::try_from(max_bytes).unwrap_or(u64::MAX);
    let target_length_u64 = declared.min(max_u64);
    let Ok(target_length_usize) = usize::try_from(target_length_u64) else {
        return UdfDataRead {
            data: Vec::new(),
            truncated: true,
            cycle: false,
            extents: Vec::new(),
            chunks: 0,
        };
    };
    let mut truncated = file_entry.alloc_descs_truncated || declared > target_length_u64;
    let mut cycle = false;
    let mut data = Vec::new();
    let mut extent_values = Vec::new();
    let mut visited_blocks: BTreeSet<(u16, u32)> = BTreeSet::new();
    let mut chunks = 0usize;

    match file_entry.allocation_type {
        3 => {
            if target_length_usize > 0 && max_chunks == 0 {
                truncated = true;
            } else {
                let start = file_entry.alloc_desc_offset;
                let available = block.len().saturating_sub(start);
                let take = target_length_usize.min(available);
                if take < target_length_usize {
                    truncated = true;
                }
                if let Some(slice) = block.get(start..start.saturating_add(take)) {
                    data.extend_from_slice(slice);
                }
                if take > 0 {
                    chunks = 1;
                }
            }
        }
        0..=2 => {
            for allocation in &file_entry.allocations {
                if data.len() >= target_length_usize {
                    break;
                }
                if allocation.extent_type != 0 {
                    truncated = true;
                    break;
                }
                if chunks >= max_chunks {
                    truncated = true;
                    break;
                }
                chunks += 1;
                let partition_ref = if allocation.kind == "short_ad" {
                    icb_partition_ref
                } else {
                    allocation.partition_ref
                };
                let Some(partition) = resolve_partition(partitions, lvd, partition_ref) else {
                    truncated = true;
                    break;
                };
                if !visited_blocks.insert((partition_ref, allocation.logical_block)) {
                    cycle = true;
                    break;
                }
                let Some(partition_start) =
                    u64::from(partition.start_location).checked_mul(UDF_SECTOR_SIZE as u64)
                else {
                    truncated = true;
                    break;
                };
                let Some(relative) =
                    u64::from(allocation.logical_block).checked_mul(u64::from(logical_block_size))
                else {
                    truncated = true;
                    break;
                };
                let Some(absolute) = partition_start.checked_add(relative) else {
                    truncated = true;
                    break;
                };
                let Ok(absolute) = usize::try_from(absolute) else {
                    truncated = true;
                    break;
                };
                let remaining = target_length_usize.saturating_sub(data.len());
                let Ok(extent_length) = usize::try_from(allocation.length) else {
                    truncated = true;
                    break;
                };
                let take = extent_length.min(remaining);
                let Some(slice) = bytes.get(absolute..absolute.saturating_add(take)) else {
                    truncated = true;
                    break;
                };
                data.extend_from_slice(slice);
                let mut extent_json = Map::new();
                extent_json.insert(
                    "kind".to_string(),
                    Value::String(allocation.kind.to_string()),
                );
                extent_json.insert("logical_block".to_string(), json!(allocation.logical_block));
                extent_json.insert("partition_ref".to_string(), json!(partition_ref));
                extent_json.insert("extent_length".to_string(), json!(allocation.length));
                extent_json.insert("copied_bytes".to_string(), json!(take));
                extent_values.push(Value::Object(extent_json));
            }
            if data.len() < target_length_usize {
                truncated = true;
            }
        }
        _ => {
            truncated = true;
        }
    }

    UdfDataRead {
        data,
        truncated,
        cycle,
        extents: extent_values,
        chunks,
    }
}

fn read_udf_icb_block<'a>(
    bytes: &'a [u8],
    lvd: &UdfLvdInfo,
    partitions: &[UdfPartitionSummary],
    logical_block_size: u32,
    icb: &UdfLongAd,
) -> Result<(&'a [u8], UdfTag), String> {
    if icb.extent_type != 0 {
        return Err(format!(
            "udf: ICB extent type {} is not a recorded allocation",
            icb.extent_type
        ));
    }
    let partition = resolve_partition(partitions, lvd, icb.partition_ref)
        .ok_or_else(|| "udf: ICB partition reference is not defined".to_string())?;
    let offset = partition_block_offset(
        bytes.len(),
        &partition,
        logical_block_size,
        icb.logical_block,
    )
    .ok_or_else(|| "udf: ICB block is out of bounds".to_string())?;
    let block = read_slice(bytes, offset, logical_block_size as usize)
        .ok_or_else(|| "udf: ICB block is out of bounds".to_string())?;
    let tag = validate_udf_tag(block, icb.logical_block)?;
    Ok((block, tag))
}

fn udf_icb_key(
    lvd: &UdfLvdInfo,
    partitions: &[UdfPartitionSummary],
    icb: &UdfLongAd,
) -> (u16, u32) {
    let partition = resolve_partition(partitions, lvd, icb.partition_ref)
        .map(|found| found.number)
        .unwrap_or(icb.partition_ref);
    (partition, icb.logical_block)
}

fn validate_udf_name(name: &str) -> Result<(), &'static str> {
    if name.is_empty() {
        return Err("empty_name");
    }
    if name == "." || name == ".." {
        return Err("dot_segment");
    }
    if name.contains('/') || name.contains('\\') {
        return Err("path_separator");
    }
    if name.contains('\0') {
        return Err("nul_character");
    }
    if name.chars().any(|character| (character as u32) < 0x20) {
        return Err("control_character");
    }
    Ok(())
}

fn udf_preview_text(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len());
    for &byte in bytes.iter().take(UDF_PREVIEW_BYTES) {
        if (0x20..=0x7e).contains(&byte) {
            text.push(char::from(byte));
        } else {
            text.push('.');
        }
    }
    text
}

struct UdfContext<'a> {
    bytes: &'a [u8],
    lvd: &'a UdfLvdInfo,
    partitions: &'a [UdfPartitionSummary],
    logical_block_size: u32,
}

struct UdfTraversal {
    entries_seen: usize,
    directories_seen: usize,
    chunks_read: usize,
    payload_bytes_read: usize,
    visited_directories: BTreeSet<(u16, u32)>,
    flat_entries: Vec<Value>,
    rejected: Vec<Value>,
    truncated: bool,
    cycle: bool,
    depth_truncated: bool,
    entries_truncated: bool,
    directories_truncated: bool,
    payload_truncated: bool,
    chunks_truncated: bool,
}

fn udf_file_payload_error(error: &str, declared_size: u64) -> Value {
    json!({
        "available": false,
        "declared_size": declared_size,
        "bytes_read": 0,
        "sha256": null,
        "preview_hex": null,
        "preview_text": null,
        "truncated": true,
        "cycle": false,
        "chunks": 0,
        "extents": [],
        "error": error,
    })
}

fn process_udf_file_entry(
    icb: &UdfLongAd,
    path: &str,
    map: &mut Map<String, Value>,
    state: &mut UdfTraversal,
    context: &UdfContext<'_>,
) {
    let mut declared_size = 0u64;
    let result: Result<Value, String> = (|| {
        let (block, tag) = read_udf_icb_block(
            context.bytes,
            context.lvd,
            context.partitions,
            context.logical_block_size,
            icb,
        )?;
        if tag.identifier != TAG_IDENT_FE && tag.identifier != TAG_IDENT_EFE {
            return Err(format!(
                "udf: expected file entry tag, found 0x{:04x}",
                tag.identifier
            ));
        }
        let file_entry = parse_udf_file_entry(block, &tag)?;
        let declared = file_entry.information_length;
        declared_size = declared;
        let remaining_total = UDF_MAX_PAYLOAD_BYTES.saturating_sub(state.payload_bytes_read);
        let budget_u64 = declared
            .min(UDF_MAX_FILE_PAYLOAD_BYTES as u64)
            .min(remaining_total as u64);
        let target = usize::try_from(budget_u64).unwrap_or(0);
        let max_chunks = UDF_MAX_CHUNKS.saturating_sub(state.chunks_read);
        let data_read = if budget_u64 > 0 && max_chunks == 0 {
            state.chunks_truncated = true;
            UdfDataRead {
                data: Vec::new(),
                truncated: true,
                cycle: false,
                extents: Vec::new(),
                chunks: 0,
            }
        } else {
            read_udf_file_data(
                context.bytes,
                block,
                &file_entry,
                icb.partition_ref,
                context.lvd,
                context.partitions,
                context.logical_block_size,
                target,
                max_chunks,
            )
        };
        let truncated = budget_u64 < declared
            || data_read.truncated
            || (data_read.data.len() as u64) < budget_u64;
        if budget_u64 < declared {
            state.payload_truncated = true;
        }
        if data_read.cycle {
            state.cycle = true;
        }
        state.chunks_read = state.chunks_read.saturating_add(data_read.chunks);
        if state.chunks_read >= UDF_MAX_CHUNKS && data_read.truncated {
            state.chunks_truncated = true;
        }
        state.payload_bytes_read = state
            .payload_bytes_read
            .saturating_add(data_read.data.len());
        if truncated {
            state.truncated = true;
        }
        let digest = hex(&Sha256::digest(&data_read.data));
        let preview_len = data_read.data.len().min(UDF_PREVIEW_BYTES);
        let preview = data_read.data.get(..preview_len).unwrap_or(&[]);
        let preview_hex = hex(preview);
        let preview_text = udf_preview_text(preview);
        let bytes_read = data_read.data.len();
        let chunks = data_read.chunks;
        let cycle = data_read.cycle;
        let extents = data_read.extents;
        map.insert("file_entry".to_string(), file_entry.value);
        state.flat_entries.push(json!({
            "path": path,
            "kind": "file",
            "declared_size": declared,
            "bytes_read": bytes_read,
            "sha256": digest.clone(),
            "preview_hex": preview_hex.clone(),
            "truncated": truncated,
            "cycle": cycle,
        }));
        Ok(json!({
            "available": true,
            "declared_size": declared,
            "bytes_read": bytes_read,
            "sha256": digest,
            "preview_hex": preview_hex,
            "preview_text": preview_text,
            "truncated": truncated,
            "cycle": cycle,
            "chunks": chunks,
            "extents": extents,
        }))
    })();
    match result {
        Ok(payload) => {
            map.insert("payload".to_string(), payload);
        }
        Err(error) => {
            state.truncated = true;
            let payload = udf_file_payload_error(&error, declared_size);
            map.insert("payload".to_string(), payload);
            state.flat_entries.push(json!({
                "path": path,
                "kind": "file",
                "available": false,
                "error": error,
                "truncated": true,
            }));
        }
    }
}

fn process_udf_directory_entry(
    icb: &UdfLongAd,
    path: &str,
    depth: usize,
    map: &mut Map<String, Value>,
    state: &mut UdfTraversal,
    context: &UdfContext<'_>,
) {
    let mut children = Vec::new();
    let children_truncated: bool;
    let mut depth_limited = false;
    let mut directory_cycle = false;
    let mut directory_error: Option<String> = None;
    let mut directory_entry_count = 0usize;
    let mut directory_data_bytes = 0usize;
    let mut directory_extents: Vec<Value> = Vec::new();

    let key = udf_icb_key(context.lvd, context.partitions, icb);
    if depth >= UDF_MAX_DEPTH {
        children_truncated = true;
        depth_limited = true;
        state.depth_truncated = true;
        state.truncated = true;
    } else if state.directories_seen >= UDF_MAX_DIRECTORIES {
        children_truncated = true;
        state.directories_truncated = true;
        state.truncated = true;
    } else if !state.visited_directories.insert(key) {
        directory_cycle = true;
        children_truncated = true;
        state.cycle = true;
        state.truncated = true;
    } else {
        let remaining_entries = UDF_MAX_TOTAL_ENTRIES.saturating_sub(state.entries_seen);
        if remaining_entries == 0 {
            children_truncated = true;
            state.entries_truncated = true;
            state.truncated = true;
        } else {
            state.directories_seen = state.directories_seen.saturating_add(1);
            match read_udf_icb_block(
                context.bytes,
                context.lvd,
                context.partitions,
                context.logical_block_size,
                icb,
            ) {
                Err(error) => {
                    directory_error = Some(error);
                    children_truncated = true;
                    state.truncated = true;
                }
                Ok((block, tag)) => {
                    if tag.identifier != TAG_IDENT_FE && tag.identifier != TAG_IDENT_EFE {
                        directory_error = Some(format!(
                            "udf: expected directory file entry tag, found 0x{:04x}",
                            tag.identifier
                        ));
                        children_truncated = true;
                        state.truncated = true;
                    } else {
                        match parse_udf_file_entry(block, &tag) {
                            Err(error) => {
                                directory_error = Some(error);
                                children_truncated = true;
                                state.truncated = true;
                            }
                            Ok(file_entry) => {
                                let file_type = file_entry
                                    .value
                                    .get("file_type")
                                    .and_then(Value::as_u64)
                                    .unwrap_or(0);
                                if file_type != 4 && file_type != 13 {
                                    directory_error = Some(format!(
                                        "udf: directory FID points to file type {file_type}"
                                    ));
                                    children_truncated = true;
                                    state.truncated = true;
                                    map.insert("file_entry".to_string(), file_entry.value);
                                } else {
                                    let max_chunks =
                                        UDF_MAX_CHUNKS.saturating_sub(state.chunks_read);
                                    let data_read =
                                        if max_chunks == 0 && file_entry.information_length > 0 {
                                            state.chunks_truncated = true;
                                            UdfDataRead {
                                                data: Vec::new(),
                                                truncated: true,
                                                cycle: false,
                                                extents: Vec::new(),
                                                chunks: 0,
                                            }
                                        } else {
                                            read_udf_file_data(
                                                context.bytes,
                                                block,
                                                &file_entry,
                                                icb.partition_ref,
                                                context.lvd,
                                                context.partitions,
                                                context.logical_block_size,
                                                UDF_MAX_DIRECTORY_BYTES,
                                                max_chunks,
                                            )
                                        };
                                    let UdfDataRead {
                                        data,
                                        truncated: data_truncated,
                                        cycle: data_cycle,
                                        extents,
                                        chunks,
                                    } = data_read;
                                    state.chunks_read = state.chunks_read.saturating_add(chunks);
                                    if state.chunks_read >= UDF_MAX_CHUNKS && data_truncated {
                                        state.chunks_truncated = true;
                                    }
                                    directory_extents = extents;
                                    let parse =
                                        parse_udf_directory_entries(&data, remaining_entries);
                                    directory_entry_count = parse.entries.len();
                                    directory_data_bytes = data.len();
                                    state.entries_seen =
                                        state.entries_seen.saturating_add(parse.entries.len());
                                    directory_cycle = data_cycle;
                                    children_truncated =
                                        data_truncated || parse.truncated || data_cycle;
                                    if data_cycle {
                                        state.cycle = true;
                                    }
                                    if data_truncated {
                                        state.truncated = true;
                                    }
                                    if parse.truncated {
                                        state.entries_truncated = true;
                                        state.truncated = true;
                                    }
                                    if children_truncated {
                                        state.truncated = true;
                                    }
                                    map.insert("file_entry".to_string(), file_entry.value);
                                    children = traverse_udf_entries(
                                        parse.entries,
                                        path,
                                        depth + 1,
                                        state,
                                        context,
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    map.insert(
        "children_truncated".to_string(),
        Value::Bool(children_truncated),
    );
    map.insert("depth_limited".to_string(), Value::Bool(depth_limited));
    map.insert("directory_cycle".to_string(), Value::Bool(directory_cycle));
    map.insert(
        "directory_entry_count".to_string(),
        json!(directory_entry_count),
    );
    map.insert(
        "directory_data_bytes".to_string(),
        json!(directory_data_bytes),
    );
    map.insert(
        "directory_extents".to_string(),
        Value::Array(directory_extents),
    );
    map.insert("children".to_string(), Value::Array(children));
    if let Some(error) = directory_error {
        map.insert("directory_error".to_string(), Value::String(error));
    }
    state.flat_entries.push(json!({
        "path": path,
        "kind": "directory",
        "entry_count": directory_entry_count,
        "data_bytes": directory_data_bytes,
        "truncated": children_truncated,
        "cycle": directory_cycle,
    }));
}

fn traverse_udf_entries(
    entries: Vec<UdfFidEntry>,
    parent_path: &str,
    depth: usize,
    state: &mut UdfTraversal,
    context: &UdfContext<'_>,
) -> Vec<Value> {
    let mut results = Vec::with_capacity(entries.len());
    for entry in entries {
        let UdfFidEntry {
            mut map,
            name,
            directory,
            deleted,
            parent,
            icb,
        } = entry;
        if parent || name == "." || name == ".." {
            results.push(Value::Object(map));
            continue;
        }
        let path_result = validate_udf_name(&name).and_then(|_| {
            let candidate = if parent_path.is_empty() {
                name.clone()
            } else {
                format!("{parent_path}/{name}")
            };
            if candidate.len() > UDF_MAX_PATH_BYTES {
                Err("path_too_long")
            } else {
                Ok(candidate)
            }
        });
        let path = match path_result {
            Ok(path) => path,
            Err(reason) => {
                map.insert("path_valid".to_string(), Value::Bool(false));
                map.insert("path_error".to_string(), Value::String(reason.to_string()));
                state.rejected.push(json!({
                    "parent": parent_path,
                    "name": name,
                    "reason": reason,
                }));
                results.push(Value::Object(map));
                continue;
            }
        };
        map.insert("path_valid".to_string(), Value::Bool(true));
        map.insert("path".to_string(), Value::String(path.clone()));
        if deleted {
            map.insert(
                "traversal_skipped".to_string(),
                Value::String("deleted".to_string()),
            );
            results.push(Value::Object(map));
            continue;
        }
        let Some(icb) = icb else {
            state.truncated = true;
            if directory {
                map.insert(
                    "directory_error".to_string(),
                    Value::String("udf: FID has no ICB".to_string()),
                );
                map.insert("children_truncated".to_string(), Value::Bool(true));
                map.insert("children".to_string(), Value::Array(Vec::new()));
                state.flat_entries.push(json!({
                    "path": path,
                    "kind": "directory",
                    "entry_count": 0,
                    "data_bytes": 0,
                    "truncated": true,
                    "cycle": false,
                }));
            } else {
                let error = "udf: FID has no ICB";
                map.insert("payload".to_string(), udf_file_payload_error(error, 0));
                state.flat_entries.push(json!({
                    "path": path,
                    "kind": "file",
                    "available": false,
                    "error": error,
                    "truncated": true,
                }));
            }
            results.push(Value::Object(map));
            continue;
        };
        if directory {
            process_udf_directory_entry(&icb, &path, depth, &mut map, state, context);
        } else {
            process_udf_file_entry(&icb, &path, &mut map, state, context);
        }
        results.push(Value::Object(map));
    }
    results
}

fn try_parse_udf_root(
    bytes: &[u8],
    lvd: &UdfLvdInfo,
    partitions: &[UdfPartitionSummary],
) -> Result<(Value, Value), String> {
    let contents_use = &lvd.contents_use;
    if contents_use.length == 0 {
        return Err("udf: logical volume contents-use long_ad has zero length".to_string());
    }
    let fsd_partition = resolve_partition(partitions, lvd, contents_use.partition_ref)
        .ok_or_else(|| "udf: contents-use partition reference is not defined".to_string())?;
    let logical_block_size = lvd.logical_block_size;
    let fsd_offset = partition_block_offset(
        bytes.len(),
        &fsd_partition,
        logical_block_size,
        contents_use.logical_block,
    )
    .ok_or_else(|| "udf: file set descriptor block is out of bounds".to_string())?;
    let fsd_block = read_slice(bytes, fsd_offset, logical_block_size as usize)
        .ok_or_else(|| "udf: file set descriptor block is out of bounds".to_string())?;
    let fsd_tag = validate_udf_tag(fsd_block, contents_use.logical_block)?;
    if fsd_tag.identifier != TAG_IDENT_FSD {
        return Err(format!(
            "udf: expected file set descriptor tag 0x0100, found 0x{:04x}",
            fsd_tag.identifier
        ));
    }
    let fsd_recording_date = fsd_block.get(16..28).and_then(parse_udf_timestamp);
    let root_icb = parse_long_ad(fsd_block, 400)
        .ok_or_else(|| "udf: truncated file set descriptor root ICB".to_string())?;
    let fsd_value = json!({
        "tag": fsd_tag.to_json(),
        "recording_date_and_time": fsd_recording_date,
        "interchange_level": read_u16_le(fsd_block, 28).unwrap_or(0),
        "maximum_interchange_level": read_u16_le(fsd_block, 30).unwrap_or(0),
        "file_set_number": read_u32_le(fsd_block, 40).unwrap_or(0),
        "file_set_descriptor_number": read_u32_le(fsd_block, 44).unwrap_or(0),
        "logical_volume_identifier": fsd_block.get(112..240).map(decode_udf_dstring).unwrap_or_default(),
        "file_set_identifier": fsd_block.get(304..336).map(decode_udf_dstring).unwrap_or_default(),
        "root_directory_icb": root_icb.to_json(),
        "domain_identifier": fsd_block.get(416..448).and_then(parse_domain_identifier),
        "next_extent": fsd_block.get(448..464).and_then(|raw| parse_long_ad(raw, 0)).map(|value| value.to_json()),
        "stream_directory_icb": fsd_block.get(464..480).and_then(|raw| parse_long_ad(raw, 0)).map(|value| value.to_json()),
    });

    let root_partition = resolve_partition(partitions, lvd, root_icb.partition_ref)
        .ok_or_else(|| "udf: root ICB partition reference is not defined".to_string())?;
    let root_offset = partition_block_offset(
        bytes.len(),
        &root_partition,
        logical_block_size,
        root_icb.logical_block,
    )
    .ok_or_else(|| "udf: root file entry block is out of bounds".to_string())?;
    let root_block = read_slice(bytes, root_offset, logical_block_size as usize)
        .ok_or_else(|| "udf: root file entry block is out of bounds".to_string())?;
    let root_tag = validate_udf_tag(root_block, root_icb.logical_block)?;
    if root_tag.identifier != TAG_IDENT_FE && root_tag.identifier != TAG_IDENT_EFE {
        return Err(format!(
            "udf: expected root file entry tag, found 0x{:04x}",
            root_tag.identifier
        ));
    }
    let file_entry = parse_udf_file_entry(root_block, &root_tag)?;
    let directory_mode = match file_entry.allocation_type {
        0 => "short_ad",
        1 => "long_ad",
        2 => "extended_ad",
        3 => "in_icb",
        _ => "unknown",
    };
    let data_read = read_udf_file_data(
        bytes,
        root_block,
        &file_entry,
        root_icb.partition_ref,
        lvd,
        partitions,
        logical_block_size,
        UDF_MAX_DIRECTORY_BYTES,
        UDF_MAX_CHUNKS,
    );
    let UdfDataRead {
        data: directory_data,
        truncated: data_truncated,
        cycle: directory_cycle,
        extents: extent_values,
        chunks: directory_chunks,
    } = data_read;
    let directory_data_bytes = directory_data.len();
    let directory_data_sha256 = hex(&Sha256::digest(&directory_data));
    let parsed = parse_udf_directory_entries(&directory_data, UDF_MAX_DIRECTORY_ENTRIES);
    let root_entry_count = parsed.entries.len();
    let directory_truncated = data_truncated || parsed.truncated;

    let mut state = UdfTraversal {
        entries_seen: parsed.entries.len(),
        directories_seen: 1,
        chunks_read: directory_chunks,
        payload_bytes_read: 0,
        visited_directories: BTreeSet::from([udf_icb_key(lvd, partitions, &root_icb)]),
        flat_entries: Vec::new(),
        rejected: Vec::new(),
        truncated: false,
        cycle: false,
        depth_truncated: false,
        entries_truncated: false,
        directories_truncated: false,
        payload_truncated: false,
        chunks_truncated: false,
    };
    let context = UdfContext {
        bytes,
        lvd,
        partitions,
        logical_block_size,
    };
    let entries = traverse_udf_entries(parsed.entries, "", 0, &mut state, &context);

    state.flat_entries.sort_by(|left, right| {
        let left_path = left.get("path").and_then(Value::as_str).unwrap_or("");
        let right_path = right.get("path").and_then(Value::as_str).unwrap_or("");
        left_path.cmp(right_path)
    });
    state.rejected.sort_by(|left, right| {
        let key = |value: &Value| {
            format!(
                "{}|{}|{}",
                value.get("parent").and_then(Value::as_str).unwrap_or(""),
                value.get("name").and_then(Value::as_str).unwrap_or(""),
                value.get("reason").and_then(Value::as_str).unwrap_or(""),
            )
        };
        key(left).cmp(&key(right))
    });
    let file_count = state
        .flat_entries
        .iter()
        .filter(|entry| entry.get("kind").and_then(Value::as_str) == Some("file"))
        .count();
    let directory_count = state
        .flat_entries
        .iter()
        .filter(|entry| entry.get("kind").and_then(Value::as_str) == Some("directory"))
        .count();
    let filesystem_truncated = state.truncated;

    let root = json!({
        "available": true,
        "file_set_descriptor": fsd_value,
        "root_icb": root_icb.to_json(),
        "file_entry": file_entry.value,
        "directory_mode": directory_mode,
        "directory_extents": extent_values,
        "directory_entry_count": root_entry_count,
        "directory_entries": entries,
        "directory_data_bytes": directory_data_bytes,
        "directory_data_sha256": directory_data_sha256,
        "directory_truncated": directory_truncated,
        "directory_cycle": directory_cycle,
    });
    let filesystem = json!({
        "entries": state.flat_entries,
        "entry_count": file_count + directory_count,
        "file_count": file_count,
        "directory_count": directory_count,
        "entries_visited": state.entries_seen,
        "directories_visited": state.directories_seen,
        "payload_bytes_read": state.payload_bytes_read,
        "chunks_read": state.chunks_read,
        "rejected_path_count": state.rejected.len(),
        "rejected_paths": state.rejected,
        "cycle": state.cycle,
        "depth_truncated": state.depth_truncated,
        "entries_truncated": state.entries_truncated,
        "directories_truncated": state.directories_truncated,
        "payload_truncated": state.payload_truncated,
        "chunks_truncated": state.chunks_truncated,
        "truncated": filesystem_truncated,
        "limits": {
            "max_depth": UDF_MAX_DEPTH,
            "max_total_entries": UDF_MAX_TOTAL_ENTRIES,
            "max_directories": UDF_MAX_DIRECTORIES,
            "max_chunks": UDF_MAX_CHUNKS,
            "max_payload_bytes": UDF_MAX_PAYLOAD_BYTES,
            "max_file_payload_bytes": UDF_MAX_FILE_PAYLOAD_BYTES,
            "max_directory_bytes": UDF_MAX_DIRECTORY_BYTES,
            "preview_bytes": UDF_PREVIEW_BYTES,
        },
    });
    Ok((root, filesystem))
}

// ---------------------------------------------------------------------------
// Public entry point
// ---------------------------------------------------------------------------

pub fn parse_udf(bytes: &[u8]) -> Result<Value, String> {
    let vrs = udf_volume_recognition(bytes);
    let anchor = find_udf_anchor(bytes)?;
    let (start_sector, extent_length, sectors_to_parse, mut vds_truncated, used_reserve_extent) =
        if vds_extent_valid(bytes, &anchor.main) {
            let declared = u64::from(anchor.main.length) / UDF_SECTOR_SIZE as u64;
            let sectors = usize::try_from(declared.min(UDF_MAX_VDS_SECTORS as u64))
                .map_err(|_| "udf: descriptor sequence length overflow".to_string())?;
            (
                u64::from(anchor.main.location),
                u64::from(anchor.main.length),
                sectors,
                declared > UDF_MAX_VDS_SECTORS as u64,
                false,
            )
        } else if vds_extent_valid(bytes, &anchor.reserve) {
            let declared = u64::from(anchor.reserve.length) / UDF_SECTOR_SIZE as u64;
            let sectors = usize::try_from(declared.min(UDF_MAX_VDS_SECTORS as u64))
                .map_err(|_| "udf: descriptor sequence length overflow".to_string())?;
            (
                u64::from(anchor.reserve.location),
                u64::from(anchor.reserve.length),
                sectors,
                declared > UDF_MAX_VDS_SECTORS as u64,
                true,
            )
        } else {
            return Err("udf: anchor volume descriptor sequence extent is invalid".to_string());
        };
    if sectors_to_parse == 0 {
        return Err("udf: empty volume descriptor sequence".to_string());
    }

    let mut primary: Option<Value> = None;
    let mut volume_identifier: Option<String> = None;
    let mut volume_set_identifier: Option<String> = None;
    let mut partitions_json = Vec::new();
    let mut partitions_summary: Vec<UdfPartitionSummary> = Vec::new();
    let mut logical_volume: Option<Value> = None;
    let mut lvd_info: Option<UdfLvdInfo> = None;
    let mut logical_volume_identifier: Option<String> = None;
    let mut implementation_use = Vec::new();
    let mut implementation_use_lv_identifier: Option<String> = None;
    let mut unallocated_space = Vec::new();
    let mut volume_descriptor_pointers = Vec::new();
    let mut terminating: Option<Value> = None;
    let mut unknown_descriptor_ids: Vec<u16> = Vec::new();
    let mut descriptor_count = 0usize;
    let mut saw_pvd = false;
    let mut saw_lvd = false;

    for index in 0..sectors_to_parse {
        let sector = start_sector
            .checked_add(index as u64)
            .ok_or_else(|| "udf: descriptor sequence sector overflow".to_string())?;
        let offset = sector
            .checked_mul(UDF_SECTOR_SIZE as u64)
            .and_then(|offset| usize::try_from(offset).ok())
            .ok_or_else(|| "udf: descriptor sequence offset overflow".to_string())?;
        let block = read_slice(bytes, offset, UDF_SECTOR_SIZE)
            .ok_or_else(|| "udf: descriptor sequence block is out of bounds".to_string())?;
        let expected_location = u32::try_from(sector)
            .map_err(|_| "udf: descriptor sequence location overflow".to_string())?;
        let tag = validate_udf_tag(block, expected_location)?;
        descriptor_count += 1;
        match tag.identifier {
            TAG_IDENT_PVD => {
                saw_pvd = true;
                let parsed = parse_primary_descriptor(block, &tag)?;
                if volume_identifier.is_none() {
                    volume_identifier = Some(parsed.volume_identifier);
                }
                if volume_set_identifier.is_none() {
                    volume_set_identifier = Some(parsed.volume_set_identifier);
                }
                primary = Some(parsed.value);
            }
            TAG_IDENT_AVDP => {}
            TAG_IDENT_VDP => {
                volume_descriptor_pointers.push(json!({
                    "tag": tag.to_json(),
                    "volume_descriptor_sequence_number": read_u32_le(block, 16).unwrap_or(0),
                    "next_volume_descriptor_sequence_extent": parse_extent_ad(block, 20).map(|extent| extent.to_json()),
                }));
            }
            TAG_IDENT_IUVD => {
                let parsed = parse_implementation_use_descriptor(block, &tag);
                if implementation_use_lv_identifier.is_none() {
                    implementation_use_lv_identifier = parsed.logical_volume_identifier;
                }
                implementation_use.push(parsed.value);
            }
            TAG_IDENT_PD => {
                if partitions_json.len() >= UDF_MAX_PARTITIONS {
                    vds_truncated = true;
                } else {
                    let parsed = parse_partition_descriptor(block, &tag)?;
                    partitions_json.push(parsed.value);
                    partitions_summary.push(parsed.summary);
                }
            }
            TAG_IDENT_LVD => {
                saw_lvd = true;
                let parsed = parse_logical_volume_descriptor(block, &tag)?;
                logical_volume_identifier = Some(parsed.logical_volume_identifier.clone());
                lvd_info = Some(parsed.info);
                logical_volume = Some(parsed.value);
            }
            TAG_IDENT_USD => {
                let (value, truncated) = parse_unallocated_space_descriptor(block, &tag);
                if truncated {
                    vds_truncated = true;
                }
                unallocated_space.push(value);
            }
            TAG_IDENT_TD => {
                terminating = Some(json!({"tag": tag.to_json()}));
                break;
            }
            other => unknown_descriptor_ids.push(other),
        }
    }

    if !saw_pvd {
        return Err("udf: primary volume descriptor is missing".to_string());
    }
    if !saw_lvd {
        return Err("udf: logical volume descriptor is missing".to_string());
    }
    if terminating.is_none() {
        vds_truncated = true;
    }

    let logical_volume_identifier = logical_volume_identifier
        .filter(|text| !text.is_empty())
        .or(implementation_use_lv_identifier);
    let logical_block_size = lvd_info.as_ref().map(|info| info.logical_block_size);
    let domain_identifier = logical_volume
        .as_ref()
        .and_then(|value| value.get("domain_identifier"))
        .cloned();
    let implementation_identifier = logical_volume
        .as_ref()
        .and_then(|value| value.get("implementation_identifier"))
        .cloned();

    let (root, filesystem) = match lvd_info.as_ref() {
        Some(info) => match try_parse_udf_root(bytes, info, &partitions_summary) {
            Ok((root, filesystem)) => (root, filesystem),
            Err(error) => (
                json!({
                    "available": false,
                    "error": error,
                }),
                json!({
                    "available": false,
                    "entries": [],
                    "entry_count": 0,
                    "file_count": 0,
                    "directory_count": 0,
                    "truncated": true,
                    "error": error,
                }),
            ),
        },
        None => {
            let error = "udf: logical volume descriptor is missing";
            (
                json!({
                    "available": false,
                    "error": error,
                }),
                json!({
                    "available": false,
                    "entries": [],
                    "entry_count": 0,
                    "file_count": 0,
                    "directory_count": 0,
                    "truncated": true,
                    "error": error,
                }),
            )
        }
    };

    Ok(json!({
        "format": "udf",
        "image_sha256": hex(&Sha256::digest(bytes)),
        "volume_recognition": {
            "present": vrs.present,
            "descriptors": vrs.descriptors,
            "nsr_version": vrs.nsr_version,
        },
        "anchor": {
            "sector": anchor.sector,
            "tag": anchor.tag.to_json(),
            "main_volume_descriptor_sequence": anchor.main.to_json(),
            "reserve_volume_descriptor_sequence": anchor.reserve.to_json(),
        },
        "volume_descriptor_sequence": {
            "location": start_sector,
            "extent_length": extent_length,
            "used_reserve_extent": used_reserve_extent,
            "descriptor_count": descriptor_count,
            "truncated": vds_truncated,
            "primary": primary,
            "partitions": partitions_json,
            "logical_volume": logical_volume,
            "implementation_use": implementation_use,
            "unallocated_space": unallocated_space,
            "volume_descriptor_pointers": volume_descriptor_pointers,
            "terminating": terminating,
            "unknown_descriptor_ids": unknown_descriptor_ids,
        },
        "volume_identifier": volume_identifier,
        "volume_set_identifier": volume_set_identifier,
        "logical_volume_identifier": logical_volume_identifier,
        "logical_block_size": logical_block_size,
        "domain_identifier": domain_identifier,
        "implementation_identifier": implementation_identifier,
        "root": root,
        "filesystem": filesystem,
        "truncated": vds_truncated,
    }))
}

#[cfg(test)]
#[path = "../../tests/unit/diff/udf.rs"]
mod tests;
