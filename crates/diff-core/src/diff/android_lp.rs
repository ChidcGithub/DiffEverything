//! Bounded Android dynamic-partition (liblp) metadata parser.
//!
//! Parses the reserved `super` partition header layout used by AOSP
//! `fs_mgr/liblp`: the primary/backup `LpMetadataGeometry` at byte offsets
//! 4096 and 8192, primary/backup metadata slots starting at byte offset
//! 12288, the versioned `LpMetadataHeader` (1.0/128-byte and 1.2/256-byte
//! forms), SHA-256 checksums over geometry/header/tables, and the partition,
//! extent, group and block-device tables. All table offsets, entry counts and
//! ranges are checked before slicing; malformed images return an error and
//! fall back to binary comparison.

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

const LP_SECTOR_SIZE: u64 = 512;
const LP_PARTITION_RESERVED_BYTES: u64 = 4096;
const LP_METADATA_GEOMETRY_SIZE: u64 = 4096;
const LP_PRIMARY_GEOMETRY_OFFSET: u64 = LP_PARTITION_RESERVED_BYTES;
const LP_BACKUP_GEOMETRY_OFFSET: u64 = LP_PRIMARY_GEOMETRY_OFFSET + LP_METADATA_GEOMETRY_SIZE;
const LP_FIRST_METADATA_OFFSET: u64 = LP_PARTITION_RESERVED_BYTES + LP_METADATA_GEOMETRY_SIZE * 2;

const LP_GEOMETRY_MAGIC: u32 = 0x616c_4467;
const LP_HEADER_MAGIC: u32 = 0x414c_5030;
const LP_GEOMETRY_STRUCT_SIZE: u32 = 52;
const LP_METADATA_MAJOR_VERSION: u16 = 10;
const LP_METADATA_MINOR_VERSION_MAX: u16 = 2;
const LP_HEADER_SIZE_V1_0: u32 = 128;
const LP_HEADER_SIZE_V1_2: u32 = 256;
const LP_PARTITION_ENTRY_SIZE: u32 = 52;
const LP_EXTENT_ENTRY_SIZE: u32 = 24;
const LP_GROUP_ENTRY_SIZE: u32 = 48;
const LP_BLOCK_DEVICE_ENTRY_SIZE: u32 = 64;

const LP_MAX_SLOTS: u32 = 16;
const LP_MAX_METADATA_SIZE: u32 = 16 * 1024 * 1024;
const LP_MAX_PARTITIONS: u32 = 4096;
const LP_MAX_EXTENTS: u32 = 65_536;
const LP_MAX_GROUPS: u32 = 1024;
const LP_MAX_BLOCK_DEVICES: u32 = 256;

fn read_slice(bytes: &[u8], offset: u64, len: usize) -> Option<&[u8]> {
    let offset = usize::try_from(offset).ok()?;
    let end = offset.checked_add(len)?;
    bytes.get(offset..end)
}

fn read_u16_le(bytes: &[u8], offset: usize) -> Option<u16> {
    let end = offset.checked_add(2)?;
    let slice: [u8; 2] = bytes.get(offset..end)?.try_into().ok()?;
    Some(u16::from_le_bytes(slice))
}

fn read_u32_le(bytes: &[u8], offset: usize) -> Option<u32> {
    let end = offset.checked_add(4)?;
    let slice: [u8; 4] = bytes.get(offset..end)?.try_into().ok()?;
    Some(u32::from_le_bytes(slice))
}

fn read_u64_le(bytes: &[u8], offset: usize) -> Option<u64> {
    let end = offset.checked_add(8)?;
    let slice: [u8; 8] = bytes.get(offset..end)?.try_into().ok()?;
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

fn decode_name(bytes: &[u8]) -> String {
    let end = bytes
        .iter()
        .position(|&byte| byte == 0)
        .unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).trim().to_string()
}

#[derive(Debug, Clone)]
struct LpGeometry {
    metadata_max_size: u32,
    metadata_slot_count: u32,
    logical_block_size: u32,
}

fn parse_lp_geometry_at(bytes: &[u8], offset: u64) -> Result<(LpGeometry, Value), String> {
    let offset_usize = usize::try_from(offset)
        .map_err(|_| "lp: geometry offset does not fit in address space".to_string())?;
    let end = offset_usize
        .checked_add(LP_GEOMETRY_STRUCT_SIZE as usize)
        .ok_or_else(|| "lp: geometry range overflow".to_string())?;
    let raw = bytes
        .get(offset_usize..end)
        .ok_or_else(|| format!("lp: geometry at offset {offset} is truncated"))?;
    let magic = read_u32_le(raw, 0).ok_or_else(|| "lp: truncated geometry magic".to_string())?;
    if magic != LP_GEOMETRY_MAGIC {
        return Err(format!(
            "lp: invalid geometry magic 0x{magic:08x} at offset {offset}"
        ));
    }
    let struct_size =
        read_u32_le(raw, 4).ok_or_else(|| "lp: truncated geometry struct size".to_string())?;
    if struct_size != LP_GEOMETRY_STRUCT_SIZE {
        return Err(format!(
            "lp: invalid geometry struct size {struct_size} (expected {LP_GEOMETRY_STRUCT_SIZE})"
        ));
    }
    let stored_checksum = raw
        .get(8..40)
        .ok_or_else(|| "lp: truncated geometry checksum".to_string())?;
    let mut temp = [0u8; LP_GEOMETRY_STRUCT_SIZE as usize];
    temp.copy_from_slice(raw);
    temp[8..40].fill(0);
    let computed = Sha256::digest(temp);
    if computed.as_slice() != stored_checksum {
        return Err(format!("lp: geometry checksum mismatch at offset {offset}"));
    }
    let metadata_max_size =
        read_u32_le(raw, 40).ok_or_else(|| "lp: truncated metadata max size".to_string())?;
    let metadata_slot_count =
        read_u32_le(raw, 44).ok_or_else(|| "lp: truncated metadata slot count".to_string())?;
    let logical_block_size =
        read_u32_le(raw, 48).ok_or_else(|| "lp: truncated logical block size".to_string())?;
    if metadata_max_size == 0
        || metadata_max_size > LP_MAX_METADATA_SIZE
        || u64::from(metadata_max_size) % LP_SECTOR_SIZE != 0
    {
        return Err(format!("lp: invalid metadata max size {metadata_max_size}"));
    }
    if metadata_slot_count == 0 || metadata_slot_count > LP_MAX_SLOTS {
        return Err(format!(
            "lp: invalid metadata slot count {metadata_slot_count}"
        ));
    }
    if !(512..=1024 * 1024).contains(&logical_block_size) || !logical_block_size.is_power_of_two() {
        return Err(format!(
            "lp: invalid logical block size {logical_block_size}"
        ));
    }
    let value = json!({
        "offset": offset,
        "present": true,
        "valid": true,
        "magic": format!("0x{magic:08x}"),
        "struct_size": struct_size,
        "checksum_valid": true,
        "metadata_max_size": metadata_max_size,
        "metadata_slot_count": metadata_slot_count,
        "logical_block_size": logical_block_size,
    });
    Ok((
        LpGeometry {
            metadata_max_size,
            metadata_slot_count,
            logical_block_size,
        },
        value,
    ))
}

fn geometry_failure_json(bytes: &[u8], offset: u64, error: String) -> Value {
    let present = u64::try_from(bytes.len())
        .map(|len| len >= offset.saturating_add(LP_GEOMETRY_STRUCT_SIZE as u64))
        .unwrap_or(false);
    json!({
        "offset": offset,
        "present": present,
        "valid": false,
        "magic": format!("0x{LP_GEOMETRY_MAGIC:08x}"),
        "struct_size": LP_GEOMETRY_STRUCT_SIZE,
        "checksum_valid": false,
        "error": error,
    })
}

fn valid_lp_header_prefix(bytes: &[u8], offset: u64) -> bool {
    let Ok(offset_usize) = usize::try_from(offset) else {
        return false;
    };
    let Some(prefix) = bytes.get(offset_usize..offset_usize.saturating_add(128)) else {
        return false;
    };
    if read_u32_le(prefix, 0) != Some(LP_HEADER_MAGIC) {
        return false;
    }
    let major = read_u16_le(prefix, 4).unwrap_or(0);
    let minor = read_u16_le(prefix, 6).unwrap_or(0);
    let header_size = read_u32_le(prefix, 8).unwrap_or(0);
    let expected = if minor < 2 {
        LP_HEADER_SIZE_V1_0
    } else {
        LP_HEADER_SIZE_V1_2
    };
    if major != LP_METADATA_MAJOR_VERSION
        || minor > LP_METADATA_MINOR_VERSION_MAX
        || header_size != expected
    {
        return false;
    }
    let Some(header) = read_slice(bytes, offset, header_size as usize) else {
        return false;
    };
    let Some(stored_checksum) = header.get(12..44) else {
        return false;
    };
    let mut temp = header.to_vec();
    temp[12..44].fill(0);
    Sha256::digest(&temp).as_slice() == stored_checksum
}

fn geometry_magic_at(bytes: &[u8], offset: u64) -> bool {
    usize::try_from(offset)
        .ok()
        .is_some_and(|offset| read_u32_le(bytes, offset) == Some(LP_GEOMETRY_MAGIC))
}

pub(crate) fn is_android_lp_volume(bytes: &[u8]) -> bool {
    if geometry_magic_at(bytes, LP_PRIMARY_GEOMETRY_OFFSET)
        && parse_lp_geometry_at(bytes, LP_PRIMARY_GEOMETRY_OFFSET).is_ok()
    {
        return true;
    }
    if geometry_magic_at(bytes, LP_BACKUP_GEOMETRY_OFFSET)
        && parse_lp_geometry_at(bytes, LP_BACKUP_GEOMETRY_OFFSET).is_ok()
    {
        return true;
    }
    valid_lp_header_prefix(bytes, LP_FIRST_METADATA_OFFSET)
}

#[derive(Debug, Clone, Copy)]
struct LpExtentInfo {
    num_sectors: u64,
    target_type: u32,
    target_data: u64,
    target_source: u32,
    within_block_device: bool,
}

#[derive(Debug, Clone, Copy)]
struct LpTableDescriptor {
    offset: u32,
    num_entries: u32,
    entry_size: u32,
}

impl LpTableDescriptor {
    fn parse(header: &[u8], offset: usize) -> Option<Self> {
        Some(Self {
            offset: read_u32_le(header, offset)?,
            num_entries: read_u32_le(header, offset.checked_add(4)?)?,
            entry_size: read_u32_le(header, offset.checked_add(8)?)?,
        })
    }

    fn to_json(self) -> Value {
        json!({
            "offset": self.offset,
            "num_entries": self.num_entries,
            "entry_size": self.entry_size,
        })
    }

    fn validate(
        &self,
        label: &str,
        tables_size: u32,
        expected_entry_size: u32,
        max_entries: u32,
    ) -> Result<(), String> {
        if self.num_entries > max_entries {
            return Err(format!(
                "lp: {label} table entry count {} exceeds the {max_entries} entry limit",
                self.num_entries
            ));
        }
        if self.num_entries > 0 && self.entry_size != expected_entry_size {
            return Err(format!(
                "lp: {label} table entry size {} does not match {expected_entry_size}",
                self.entry_size
            ));
        }
        let table_size = u64::from(self.num_entries)
            .checked_mul(u64::from(self.entry_size))
            .ok_or_else(|| format!("lp: {label} table size overflow"))?;
        if u64::from(self.offset) > u64::from(tables_size) {
            return Err(format!("lp: {label} table offset is outside table payload"));
        }
        let end = u64::from(self.offset)
            .checked_add(table_size)
            .ok_or_else(|| format!("lp: {label} table range overflow"))?;
        if end > u64::from(tables_size) {
            return Err(format!("lp: {label} table extends past table payload"));
        }
        Ok(())
    }

    fn slice<'a>(&self, tables: &'a [u8], label: &str) -> Result<&'a [u8], String> {
        let offset = usize::try_from(self.offset)
            .map_err(|_| format!("lp: {label} table offset does not fit in address space"))?;
        let byte_len = u64::from(self.num_entries)
            .checked_mul(u64::from(self.entry_size))
            .and_then(|len| usize::try_from(len).ok())
            .ok_or_else(|| format!("lp: {label} table size does not fit in address space"))?;
        let end = offset
            .checked_add(byte_len)
            .ok_or_else(|| format!("lp: {label} table range overflow"))?;
        tables
            .get(offset..end)
            .ok_or_else(|| format!("lp: {label} table range is truncated"))
    }
}

fn parse_lp_slot(bytes: &[u8], offset: u64, geometry: &LpGeometry) -> Result<Value, String> {
    let header_offset = offset;
    let Some(prefix) = read_slice(bytes, header_offset, LP_HEADER_SIZE_V1_0 as usize) else {
        return Err(format!(
            "lp: metadata header at offset {offset} is truncated"
        ));
    };
    let magic =
        read_u32_le(prefix, 0).ok_or_else(|| "lp: truncated metadata header magic".to_string())?;
    if magic != LP_HEADER_MAGIC {
        return Err(format!(
            "lp: invalid metadata header magic 0x{magic:08x} at offset {offset}"
        ));
    }
    let major_version =
        read_u16_le(prefix, 4).ok_or_else(|| "lp: truncated metadata major version".to_string())?;
    let minor_version =
        read_u16_le(prefix, 6).ok_or_else(|| "lp: truncated metadata minor version".to_string())?;
    if major_version != LP_METADATA_MAJOR_VERSION || minor_version > LP_METADATA_MINOR_VERSION_MAX {
        return Err(format!(
            "lp: unsupported metadata version {major_version}.{minor_version}"
        ));
    }
    let header_size =
        read_u32_le(prefix, 8).ok_or_else(|| "lp: truncated metadata header size".to_string())?;
    let expected_header_size = if minor_version < 2 {
        LP_HEADER_SIZE_V1_0
    } else {
        LP_HEADER_SIZE_V1_2
    };
    if header_size != expected_header_size {
        return Err(format!(
            "lp: metadata header size {header_size} does not match version {major_version}.{minor_version} (expected {expected_header_size})"
        ));
    }
    let header = read_slice(bytes, header_offset, header_size as usize)
        .ok_or_else(|| format!("lp: metadata header at offset {offset} is truncated"))?;
    let stored_header_checksum = header
        .get(12..44)
        .ok_or_else(|| "lp: truncated header checksum".to_string())?;
    let mut header_temp = header.to_vec();
    header_temp[12..44].fill(0);
    if Sha256::digest(&header_temp).as_slice() != stored_header_checksum {
        return Err(format!(
            "lp: metadata header checksum mismatch at offset {offset}"
        ));
    }
    let tables_size =
        read_u32_le(header, 44).ok_or_else(|| "lp: truncated tables size".to_string())?;
    let stored_tables_checksum = header
        .get(48..80)
        .ok_or_else(|| "lp: truncated tables checksum".to_string())?;
    let flags = if header_size >= 132 {
        read_u32_le(header, 128).unwrap_or(0)
    } else {
        0
    };
    if tables_size > geometry.metadata_max_size {
        return Err(format!(
            "lp: tables size {tables_size} exceeds metadata max size {}",
            geometry.metadata_max_size
        ));
    }
    if u64::from(header_size)
        .checked_add(u64::from(tables_size))
        .is_none_or(|total| total > u64::from(geometry.metadata_max_size))
    {
        return Err(format!(
            "lp: header and tables ({} + {tables_size}) exceed metadata max size {}",
            header_size, geometry.metadata_max_size
        ));
    }
    let tables_offset = header_offset
        .checked_add(u64::from(header_size))
        .ok_or_else(|| "lp: tables offset overflow".to_string())?;
    let tables = read_slice(bytes, tables_offset, tables_size as usize)
        .ok_or_else(|| format!("lp: metadata tables at offset {offset} are truncated"))?;
    if Sha256::digest(tables).as_slice() != stored_tables_checksum {
        return Err(format!(
            "lp: metadata tables checksum mismatch at offset {offset}"
        ));
    }

    let partitions_desc = LpTableDescriptor::parse(header, 80)
        .ok_or_else(|| "lp: truncated partition table descriptor".to_string())?;
    let extents_desc = LpTableDescriptor::parse(header, 92)
        .ok_or_else(|| "lp: truncated extent table descriptor".to_string())?;
    let groups_desc = LpTableDescriptor::parse(header, 104)
        .ok_or_else(|| "lp: truncated group table descriptor".to_string())?;
    let block_devices_desc = LpTableDescriptor::parse(header, 116)
        .ok_or_else(|| "lp: truncated block device table descriptor".to_string())?;

    partitions_desc.validate(
        "partition",
        tables_size,
        LP_PARTITION_ENTRY_SIZE,
        LP_MAX_PARTITIONS,
    )?;
    extents_desc.validate("extent", tables_size, LP_EXTENT_ENTRY_SIZE, LP_MAX_EXTENTS)?;
    groups_desc.validate("group", tables_size, LP_GROUP_ENTRY_SIZE, LP_MAX_GROUPS)?;
    block_devices_desc.validate(
        "block device",
        tables_size,
        LP_BLOCK_DEVICE_ENTRY_SIZE,
        LP_MAX_BLOCK_DEVICES,
    )?;

    let partition_table = partitions_desc.slice(tables, "partition")?;
    let extent_table = extents_desc.slice(tables, "extent")?;
    let group_table = groups_desc.slice(tables, "group")?;
    let block_device_table = block_devices_desc.slice(tables, "block device")?;

    let mut block_devices = Vec::new();
    let mut block_device_sizes: Vec<u64> = Vec::new();
    for index in 0..block_devices_desc.num_entries as usize {
        let offset_in_table = index
            .checked_mul(block_devices_desc.entry_size as usize)
            .ok_or_else(|| "lp: block device entry offset overflow".to_string())?;
        let entry = block_device_table
            .get(
                offset_in_table
                    ..offset_in_table.saturating_add(LP_BLOCK_DEVICE_ENTRY_SIZE as usize),
            )
            .ok_or_else(|| "lp: truncated block device entry".to_string())?;
        let flags = read_u32_le(entry, 60).unwrap_or(0);
        let size = read_u64_le(entry, 16).unwrap_or(0);
        block_device_sizes.push(size);
        block_devices.push(json!({
            "index": index,
            "first_logical_sector": read_u64_le(entry, 0).unwrap_or(0),
            "alignment": read_u32_le(entry, 8).unwrap_or(0),
            "alignment_offset": read_u32_le(entry, 12).unwrap_or(0),
            "size": size,
            "partition_name": decode_name(entry.get(24..60).unwrap_or(&[])),
            "flags": flags,
            "slot_suffixed": flags & 0x1 != 0,
        }));
    }
    let block_device_count = block_devices_desc.num_entries as usize;

    let mut extents = Vec::new();
    let mut extent_infos: Vec<LpExtentInfo> = Vec::new();
    for index in 0..extents_desc.num_entries as usize {
        let offset_in_table = index
            .checked_mul(extents_desc.entry_size as usize)
            .ok_or_else(|| "lp: extent entry offset overflow".to_string())?;
        let entry = extent_table
            .get(offset_in_table..offset_in_table.saturating_add(LP_EXTENT_ENTRY_SIZE as usize))
            .ok_or_else(|| "lp: truncated extent entry".to_string())?;
        let num_sectors = read_u64_le(entry, 0).unwrap_or(0);
        let target_type = read_u32_le(entry, 8).unwrap_or(0);
        let target_data = read_u64_le(entry, 12).unwrap_or(0);
        let target_source = read_u32_le(entry, 20).unwrap_or(0);
        let target_type_name = match target_type {
            0 => {
                if target_source as usize >= block_device_count {
                    return Err(format!(
                        "lp: linear extent {index} target source {target_source} is outside the block device table"
                    ));
                }
                "linear"
            }
            1 => "zero",
            other => {
                return Err(format!(
                    "lp: extent {index} has unsupported target type {other}"
                ));
            }
        };
        let (target_byte_start, target_byte_end) = if target_type == 0 {
            (
                target_data.checked_mul(LP_SECTOR_SIZE),
                target_data
                    .checked_add(num_sectors)
                    .and_then(|end| end.checked_mul(LP_SECTOR_SIZE)),
            )
        } else {
            (None, None)
        };
        let within_block_device = if target_type == 0 {
            let device_size = block_device_sizes
                .get(target_source as usize)
                .copied()
                .unwrap_or(0);
            target_byte_end.is_some_and(|end| end <= device_size)
        } else {
            true
        };
        extent_infos.push(LpExtentInfo {
            num_sectors,
            target_type,
            target_data,
            target_source,
            within_block_device,
        });
        extents.push(json!({
            "index": index,
            "num_sectors": num_sectors,
            "target_type": target_type,
            "target_type_name": target_type_name,
            "target_data": target_data,
            "target_source": target_source,
            "target_byte_start": target_byte_start,
            "target_byte_end": target_byte_end,
            "within_block_device": within_block_device,
        }));
    }
    let extent_count = extents_desc.num_entries as u64;

    let mut linear_extents = 0u64;
    let mut zero_extents = 0u64;
    let mut total_sectors: Option<u64> = Some(0);
    let mut out_of_bounds_extents = 0u64;
    let mut all_sources: BTreeSet<u32> = BTreeSet::new();
    let mut min_linear_target_sector: Option<u64> = None;
    let mut max_linear_end_sector: Option<u64> = None;
    for info in &extent_infos {
        match info.target_type {
            0 => {
                linear_extents += 1;
                all_sources.insert(info.target_source);
                min_linear_target_sector = Some(
                    min_linear_target_sector
                        .map(|current| current.min(info.target_data))
                        .unwrap_or(info.target_data),
                );
                if let Some(end) = info.target_data.checked_add(info.num_sectors) {
                    max_linear_end_sector = Some(
                        max_linear_end_sector
                            .map(|current| current.max(end))
                            .unwrap_or(end),
                    );
                }
            }
            1 => zero_extents += 1,
            _ => {}
        }
        if !info.within_block_device {
            out_of_bounds_extents += 1;
        }
        total_sectors = total_sectors.and_then(|current| current.checked_add(info.num_sectors));
    }
    let total_bytes = total_sectors.and_then(|sectors| sectors.checked_mul(LP_SECTOR_SIZE));
    let extent_size_overflow =
        total_sectors.is_none() || (total_sectors.is_some() && total_bytes.is_none());

    let mut groups = Vec::new();
    for index in 0..groups_desc.num_entries as usize {
        let offset_in_table = index
            .checked_mul(groups_desc.entry_size as usize)
            .ok_or_else(|| "lp: group entry offset overflow".to_string())?;
        let entry = group_table
            .get(offset_in_table..offset_in_table.saturating_add(LP_GROUP_ENTRY_SIZE as usize))
            .ok_or_else(|| "lp: truncated group entry".to_string())?;
        let flags = read_u32_le(entry, 36).unwrap_or(0);
        groups.push(json!({
            "index": index,
            "name": decode_name(entry.get(0..36).unwrap_or(&[])),
            "flags": flags,
            "slot_suffixed": flags & 0x1 != 0,
            "maximum_size": read_u64_le(entry, 40).unwrap_or(0),
        }));
    }
    let group_count = groups_desc.num_entries as u64;

    let mut partitions = Vec::new();
    for index in 0..partitions_desc.num_entries as usize {
        let offset_in_table = index
            .checked_mul(partitions_desc.entry_size as usize)
            .ok_or_else(|| "lp: partition entry offset overflow".to_string())?;
        let entry = partition_table
            .get(offset_in_table..offset_in_table.saturating_add(LP_PARTITION_ENTRY_SIZE as usize))
            .ok_or_else(|| "lp: truncated partition entry".to_string())?;
        let attributes = read_u32_le(entry, 36).unwrap_or(0);
        let first_extent_index = read_u32_le(entry, 40).unwrap_or(0);
        let num_extents = read_u32_le(entry, 44).unwrap_or(0);
        let group_index = read_u32_le(entry, 48).unwrap_or(0);
        let extent_end = u64::from(first_extent_index)
            .checked_add(u64::from(num_extents))
            .ok_or_else(|| "lp: partition extent range overflow".to_string())?;
        if extent_end > extent_count {
            return Err(format!(
                "lp: partition {index} extents {first_extent_index}+{num_extents} exceed extent table"
            ));
        }
        if group_count > 0 && u64::from(group_index) >= group_count {
            return Err(format!(
                "lp: partition {index} group index {group_index} exceeds group table"
            ));
        }
        let mut attribute_names = Vec::new();
        for (mask, name) in [
            (0x1u32, "readonly"),
            (0x2, "slot_suffixed"),
            (0x4, "updated"),
            (0x8, "disabled"),
        ] {
            if attributes & mask != 0 {
                attribute_names.push(Value::String(name.to_string()));
            }
        }
        let partition_extents = usize::try_from(first_extent_index)
            .ok()
            .zip(usize::try_from(num_extents).ok())
            .and_then(|(start, count)| start.checked_add(count).map(|end| (start, end)))
            .and_then(|(start, end)| extent_infos.get(start..end))
            .unwrap_or(&[]);
        let mut partition_linear = 0u64;
        let mut partition_zero = 0u64;
        let mut partition_total_sectors: Option<u64> = Some(0);
        let mut partition_out_of_bounds = 0u64;
        let mut partition_sources: BTreeSet<u32> = BTreeSet::new();
        let mut partition_max_linear_end: Option<u64> = None;
        for info in partition_extents {
            match info.target_type {
                0 => {
                    partition_linear += 1;
                    partition_sources.insert(info.target_source);
                    if let Some(end) = info.target_data.checked_add(info.num_sectors) {
                        partition_max_linear_end = Some(
                            partition_max_linear_end
                                .map(|current| current.max(end))
                                .unwrap_or(end),
                        );
                    }
                }
                1 => partition_zero += 1,
                _ => {}
            }
            if !info.within_block_device {
                partition_out_of_bounds += 1;
            }
            partition_total_sectors =
                partition_total_sectors.and_then(|current| current.checked_add(info.num_sectors));
        }
        let partition_total_bytes =
            partition_total_sectors.and_then(|sectors| sectors.checked_mul(LP_SECTOR_SIZE));
        let partition_sources: Vec<u32> = partition_sources.into_iter().collect();
        partitions.push(json!({
            "index": index,
            "name": decode_name(entry.get(0..36).unwrap_or(&[])),
            "attributes": attributes,
            "attribute_names": attribute_names,
            "first_extent_index": first_extent_index,
            "num_extents": num_extents,
            "group_index": group_index,
            "extent_summary": {
                "extent_count": num_extents,
                "linear_extents": partition_linear,
                "zero_extents": partition_zero,
                "total_sectors": partition_total_sectors,
                "total_bytes": partition_total_bytes,
                "block_device_sources": partition_sources,
                "out_of_bounds_extents": partition_out_of_bounds,
                "max_linear_end_sector": partition_max_linear_end,
            },
        }));
    }

    let all_sources: Vec<u32> = all_sources.into_iter().collect();
    Ok(json!({
        "offset": offset,
        "header": {
            "offset": offset,
            "magic": format!("0x{magic:08x}"),
            "major_version": major_version,
            "minor_version": minor_version,
            "header_size": header_size,
            "flags": flags,
            "tables_size": tables_size,
            "header_checksum": hex(stored_header_checksum),
            "tables_checksum": hex(stored_tables_checksum),
            "header_checksum_valid": true,
            "tables_checksum_valid": true,
            "table_descriptors": {
                "partitions": partitions_desc.to_json(),
                "extents": extents_desc.to_json(),
                "groups": groups_desc.to_json(),
                "block_devices": block_devices_desc.to_json(),
            },
        },
        "partitions": partitions,
        "extents": extents,
        "groups": groups,
        "block_devices": block_devices,
        "extent_summary": {
            "extent_count": extent_count,
            "linear_extents": linear_extents,
            "zero_extents": zero_extents,
            "total_sectors": total_sectors,
            "total_bytes": total_bytes,
            "size_overflow": extent_size_overflow,
            "block_device_sources": all_sources,
            "out_of_bounds_extents": out_of_bounds_extents,
            "min_linear_target_sector": min_linear_target_sector,
            "max_linear_end_sector": max_linear_end_sector,
        },
        "payload_analysis": "metadata_only",
    }))
}

pub fn parse_android_lp(bytes: &[u8]) -> Result<Value, String> {
    let primary = parse_lp_geometry_at(bytes, LP_PRIMARY_GEOMETRY_OFFSET);
    let backup = parse_lp_geometry_at(bytes, LP_BACKUP_GEOMETRY_OFFSET);
    let primary_json = match &primary {
        Ok((_, value)) => value.clone(),
        Err(error) => geometry_failure_json(bytes, LP_PRIMARY_GEOMETRY_OFFSET, error.clone()),
    };
    let backup_json = match &backup {
        Ok((_, value)) => value.clone(),
        Err(error) => geometry_failure_json(bytes, LP_BACKUP_GEOMETRY_OFFSET, error.clone()),
    };
    let (geometry_source, geometry) = match (&primary, &backup) {
        (Ok((geometry, _)), _) => ("primary", geometry.clone()),
        (Err(_), Ok((geometry, _))) => ("backup", geometry.clone()),
        (Err(primary_error), Err(backup_error)) => {
            return Err(format!(
                "lp: no valid geometry (primary: {primary_error}; backup: {backup_error})"
            ));
        }
    };

    let metadata_max_size = u64::from(geometry.metadata_max_size);
    let slot_count = geometry.metadata_slot_count;
    let backup_metadata_base = LP_FIRST_METADATA_OFFSET
        .checked_add(
            metadata_max_size
                .checked_mul(u64::from(slot_count))
                .ok_or_else(|| "lp: metadata slot range overflow".to_string())?,
        )
        .ok_or_else(|| "lp: metadata slot range overflow".to_string())?;

    let mut slots = Vec::new();
    let mut selected_slot: Option<u64> = None;
    for slot in 0..slot_count {
        let slot_index = u64::from(slot);
        let primary_offset = LP_FIRST_METADATA_OFFSET
            .checked_add(
                metadata_max_size
                    .checked_mul(slot_index)
                    .ok_or_else(|| "lp: primary slot offset overflow".to_string())?,
            )
            .ok_or_else(|| "lp: primary slot offset overflow".to_string())?;
        let backup_offset = backup_metadata_base
            .checked_add(
                metadata_max_size
                    .checked_mul(slot_index)
                    .ok_or_else(|| "lp: backup slot offset overflow".to_string())?,
            )
            .ok_or_else(|| "lp: backup slot offset overflow".to_string())?;
        let primary_result = parse_lp_slot(bytes, primary_offset, &geometry);
        let backup_result = parse_lp_slot(bytes, backup_offset, &geometry);
        let primary_status = match &primary_result {
            Ok(_) => json!({"offset": primary_offset, "present": true, "valid": true}),
            Err(error) => {
                json!({"offset": primary_offset, "present": false, "valid": false, "error": error})
            }
        };
        let backup_status = match &backup_result {
            Ok(_) => json!({"offset": backup_offset, "present": true, "valid": true}),
            Err(error) => {
                json!({"offset": backup_offset, "present": false, "valid": false, "error": error})
            }
        };
        let (selected_source, selected_value, error_text) = match (&primary_result, &backup_result)
        {
            (Ok(value), _) => ("primary", Some(value.clone()), None),
            (Err(_), Ok(value)) => ("backup", Some(value.clone()), None),
            (Err(primary_error), Err(backup_error)) => (
                "none",
                None,
                Some(format!("primary: {primary_error}; backup: {backup_error}")),
            ),
        };
        if selected_value.is_some() && selected_slot.is_none() {
            selected_slot = Some(slot_index);
        }
        let mut slot_json = Map::new();
        slot_json.insert("slot".to_string(), json!(slot));
        slot_json.insert("primary_offset".to_string(), json!(primary_offset));
        slot_json.insert("backup_offset".to_string(), json!(backup_offset));
        slot_json.insert("primary".to_string(), primary_status);
        slot_json.insert("backup".to_string(), backup_status);
        slot_json.insert(
            "selected_source".to_string(),
            Value::String(selected_source.to_string()),
        );
        slot_json.insert("valid".to_string(), Value::Bool(selected_value.is_some()));
        match selected_value {
            Some(value) => {
                slot_json.insert(
                    "header".to_string(),
                    value.get("header").cloned().unwrap_or(Value::Null),
                );
                slot_json.insert(
                    "partitions".to_string(),
                    value
                        .get("partitions")
                        .cloned()
                        .unwrap_or_else(|| Value::Array(Vec::new())),
                );
                slot_json.insert(
                    "extents".to_string(),
                    value
                        .get("extents")
                        .cloned()
                        .unwrap_or_else(|| Value::Array(Vec::new())),
                );
                slot_json.insert(
                    "groups".to_string(),
                    value
                        .get("groups")
                        .cloned()
                        .unwrap_or_else(|| Value::Array(Vec::new())),
                );
                slot_json.insert(
                    "block_devices".to_string(),
                    value
                        .get("block_devices")
                        .cloned()
                        .unwrap_or_else(|| Value::Array(Vec::new())),
                );
                slot_json.insert(
                    "extent_summary".to_string(),
                    value.get("extent_summary").cloned().unwrap_or(Value::Null),
                );
                slot_json.insert(
                    "payload_analysis".to_string(),
                    value
                        .get("payload_analysis")
                        .cloned()
                        .unwrap_or(Value::Null),
                );
                slot_json.insert("error".to_string(), Value::Null);
            }
            None => {
                slot_json.insert("header".to_string(), Value::Null);
                slot_json.insert("partitions".to_string(), Value::Array(Vec::new()));
                slot_json.insert("extents".to_string(), Value::Array(Vec::new()));
                slot_json.insert("groups".to_string(), Value::Array(Vec::new()));
                slot_json.insert("block_devices".to_string(), Value::Array(Vec::new()));
                slot_json.insert("extent_summary".to_string(), Value::Null);
                slot_json.insert("payload_analysis".to_string(), Value::Null);
                slot_json.insert(
                    "error".to_string(),
                    Value::String(
                        error_text.unwrap_or_else(|| "lp: invalid metadata slot".to_string()),
                    ),
                );
            }
        }
        slots.push(Value::Object(slot_json));
    }

    let Some(selected_slot) = selected_slot else {
        return Err("lp: no valid primary or backup metadata slot".to_string());
    };

    Ok(json!({
        "format": "android-lp",
        "image_sha256": hex(&Sha256::digest(bytes)),
        "geometry": {
            "primary_offset": LP_PRIMARY_GEOMETRY_OFFSET,
            "backup_offset": LP_BACKUP_GEOMETRY_OFFSET,
            "source": geometry_source,
            "metadata_max_size": geometry.metadata_max_size,
            "metadata_slot_count": geometry.metadata_slot_count,
            "logical_block_size": geometry.logical_block_size,
            "primary": primary_json,
            "backup": backup_json,
        },
        "metadata": {
            "selected_slot": selected_slot,
            "slot_count": geometry.metadata_slot_count,
            "slots": slots,
        },
        "truncated": false,
    }))
}

#[cfg(test)]
#[path = "../../tests/unit/diff/android_lp.rs"]
mod tests;
