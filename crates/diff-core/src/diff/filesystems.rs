//! Bounded FAT12/16/32, NTFS and HFS/HFS+ filesystem image metadata parsers.
//!
//! These parsers intentionally stay at the metadata layer: boot sectors/volume
//! headers, FAT allocation summaries and root directory entries, the first
//! bounded $MFT records, and HFS+ volume/B-tree header metadata. File payloads
//! are never extracted and no recursive directory walk is attempted. Every
//! offset, count and allocation is capped or checked so malformed images fail
//! cleanly and fall back to binary comparison. See `docs/FORMAT-EVALUATIONS.md`.

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

const SECTOR_SIZE: usize = 512;
const FAT_MAX_CLUSTERS: u64 = 262_144;
const FAT_MAX_ROOT_ENTRIES: usize = 4096;
const FAT32_MAX_ROOT_CLUSTERS: usize = 256;
const NTFS_MAX_RECORDS: usize = 128;
const NTFS_MAX_MFT_BYTES: usize = 4 * 1024 * 1024;
const NTFS_MAX_ATTRIBUTES: usize = 128;
const NTFS_MAX_RECORD_SIZE: usize = 64 * 1024;
const NTFS_MAX_RESIDENT_VALUE: u64 = 64 * 1024;
const HFS_PLUS_HEADER_OFFSET: usize = 1024;
const HFS_VOLUME_HEADER_SIZE: usize = 512;
const HFS_CLASSIC_MDB_SIZE: usize = 162;
const HFS_MAX_BTREE_NODE_SIZE: usize = 32 * 1024;
const HFS_MAX_FORK_EXTENTS: usize = 8;

// ---------------------------------------------------------------------------
// Detection helpers shared with `detect.rs`
// ---------------------------------------------------------------------------

pub(crate) fn is_ntfs_boot(bytes: &[u8]) -> bool {
    ntfs_boot_layout(bytes).is_ok()
}

pub(crate) fn is_fat_boot(bytes: &[u8], name_lower: &str) -> bool {
    let Ok(geometry) = fat_geometry(bytes) else {
        return false;
    };
    let label_is_fat = geometry
        .fs_type_label
        .to_ascii_uppercase()
        .starts_with("FAT");
    label_is_fat || has_fat_image_extension(name_lower)
}

fn has_fat_image_extension(name_lower: &str) -> bool {
    let ext = name_lower.rsplit_once('.').map(|(_, ext)| ext);
    matches!(ext, Some("fat" | "ima" | "img" | "vhd" | "dd"))
}

pub(crate) fn is_hfs_volume(bytes: &[u8]) -> bool {
    match read_u16_be(bytes, HFS_PLUS_HEADER_OFFSET) {
        Some(0x482b | 0x4858) => hfs_plus_layout(bytes).is_ok(),
        Some(0x4244) => hfs_classic_layout(bytes).is_ok(),
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// FAT12 / FAT16 / FAT32
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FatType {
    Fat12,
    Fat16,
    Fat32,
}

impl FatType {
    fn label(self) -> &'static str {
        match self {
            Self::Fat12 => "FAT12",
            Self::Fat16 => "FAT16",
            Self::Fat32 => "FAT32",
        }
    }
}

#[derive(Debug, Clone)]
struct FatGeometry {
    oem_id: String,
    bytes_per_sector: u16,
    sectors_per_cluster: u8,
    reserved_sectors: u16,
    fat_count: u8,
    root_entries: u16,
    total_sectors: u32,
    media: u8,
    fat_size_sectors: u32,
    hidden_sectors: u32,
    sectors_per_track: u16,
    head_count: u16,
    fat_type: FatType,
    cluster_count: u64,
    root_dir_sectors: u64,
    data_start_sector: u64,
    is_fat32_bpb: bool,
    drive_number: u8,
    boot_signature: u8,
    volume_id: u32,
    volume_label: String,
    fs_type_label: String,
    root_cluster: u32,
    fsinfo_sector: u16,
    backup_boot_sector: u16,
    fs_version: u16,
    ext_flags: u16,
    fat_size_16: u16,
    fat_size_32: u32,
}

impl FatGeometry {
    fn cluster_bytes(&self) -> Option<u64> {
        u64::from(self.bytes_per_sector).checked_mul(u64::from(self.sectors_per_cluster))
    }

    fn data_start_bytes(&self) -> Option<u64> {
        self.data_start_sector
            .checked_mul(u64::from(self.bytes_per_sector))
    }

    fn fat_start_bytes(&self) -> Option<u64> {
        u64::from(self.reserved_sectors).checked_mul(u64::from(self.bytes_per_sector))
    }

    fn first_data_cluster_limit(&self) -> u64 {
        self.cluster_count.saturating_add(2)
    }
}

fn fat_geometry(bytes: &[u8]) -> Result<FatGeometry, String> {
    if bytes.len() < SECTOR_SIZE {
        return Err("fat: boot sector is truncated".to_string());
    }
    if read_u8(bytes, 0) != Some(0xeb) && read_u8(bytes, 0) != Some(0xe9) {
        return Err("fat: invalid boot jump instruction".to_string());
    }
    if read_u16_le(bytes, 510) != Some(0xaa55) {
        return Err("fat: missing 0x55AA boot signature".to_string());
    }
    let oem_raw = bytes
        .get(3..11)
        .ok_or_else(|| "fat: missing OEM identifier".to_string())?;
    if oem_raw.is_empty() || !oem_raw.iter().all(|byte| (0x20..=0x7e).contains(byte)) {
        return Err("fat: non-printable OEM identifier".to_string());
    }
    let bytes_per_sector =
        read_u16_le(bytes, 11).ok_or_else(|| "fat: missing bytes per sector".to_string())?;
    if !matches!(bytes_per_sector, 512 | 1024 | 2048 | 4096) {
        return Err(format!("fat: invalid bytes per sector {bytes_per_sector}"));
    }
    let sectors_per_cluster =
        read_u8(bytes, 13).ok_or_else(|| "fat: missing sectors per cluster".to_string())?;
    if sectors_per_cluster == 0
        || !sectors_per_cluster.is_power_of_two()
        || sectors_per_cluster > 128
    {
        return Err(format!(
            "fat: invalid sectors per cluster {sectors_per_cluster}"
        ));
    }
    let reserved_sectors =
        read_u16_le(bytes, 14).ok_or_else(|| "fat: missing reserved sectors".to_string())?;
    if reserved_sectors == 0 {
        return Err("fat: reserved sector count is zero".to_string());
    }
    let fat_count = read_u8(bytes, 16).ok_or_else(|| "fat: missing FAT count".to_string())?;
    if !(1..=4).contains(&fat_count) {
        return Err(format!("fat: invalid FAT count {fat_count}"));
    }
    let root_entries =
        read_u16_le(bytes, 17).ok_or_else(|| "fat: missing root entry count".to_string())?;
    let total_sectors_16 =
        read_u16_le(bytes, 19).ok_or_else(|| "fat: missing total sectors (16)".to_string())?;
    let media = read_u8(bytes, 21).ok_or_else(|| "fat: missing media descriptor".to_string())?;
    if media != 0xf0 && media < 0xf8 {
        return Err(format!("fat: invalid media descriptor 0x{media:02x}"));
    }
    let fat_size_16 =
        read_u16_le(bytes, 22).ok_or_else(|| "fat: missing FAT size (16)".to_string())?;
    let sectors_per_track =
        read_u16_le(bytes, 24).ok_or_else(|| "fat: missing sectors per track".to_string())?;
    let head_count = read_u16_le(bytes, 26).ok_or_else(|| "fat: missing head count".to_string())?;
    let hidden_sectors =
        read_u32_le(bytes, 28).ok_or_else(|| "fat: missing hidden sectors".to_string())?;
    let total_sectors_32 =
        read_u32_le(bytes, 32).ok_or_else(|| "fat: missing total sectors (32)".to_string())?;
    let total_sectors = if total_sectors_16 != 0 {
        u32::from(total_sectors_16)
    } else {
        total_sectors_32
    };
    if total_sectors == 0 {
        return Err("fat: total sector count is zero".to_string());
    }
    let fat_size_32 = read_u32_le(bytes, 36).unwrap_or(0);
    let fat_size_sectors = if fat_size_16 != 0 {
        u32::from(fat_size_16)
    } else {
        fat_size_32
    };
    if fat_size_sectors == 0 {
        return Err("fat: FAT size is zero".to_string());
    }
    let is_fat32_bpb = fat_size_16 == 0 && fat_size_32 != 0 && root_entries == 0;
    if fat_size_16 == 0 && fat_size_32 != 0 && !is_fat32_bpb {
        return Err("fat: inconsistent FAT32 BPB fields".to_string());
    }
    if !is_fat32_bpb && fat_size_16 == 0 {
        return Err("fat: missing FAT size".to_string());
    }
    if is_fat32_bpb {
        if total_sectors_16 != 0 {
            return Err("fat: FAT32 has a nonzero 16-bit sector count".to_string());
        }
    } else if root_entries == 0 {
        return Err("fat: FAT12/16 root entry count is zero".to_string());
    }

    let root_cluster = read_u32_le(bytes, 44).unwrap_or(0);
    let fsinfo_sector = read_u16_le(bytes, 48).unwrap_or(0);
    let backup_boot_sector = read_u16_le(bytes, 50).unwrap_or(0);
    let fs_version = read_u16_le(bytes, 42).unwrap_or(0);
    let ext_flags = read_u16_le(bytes, 40).unwrap_or(0);
    let (drive_number, boot_signature, volume_id, volume_label, fs_type_label) = if is_fat32_bpb {
        if bytes.len() < 90 {
            return Err("fat: FAT32 BPB is truncated".to_string());
        }
        (
            read_u8(bytes, 64).unwrap_or(0),
            read_u8(bytes, 66).unwrap_or(0),
            read_u32_le(bytes, 67).unwrap_or(0),
            decode_fixed_label(bytes.get(71..82).unwrap_or(&[])),
            decode_fixed_label(bytes.get(82..90).unwrap_or(&[])),
        )
    } else {
        if bytes.len() < 62 {
            return Err("fat: FAT12/16 EBPB is truncated".to_string());
        }
        (
            read_u8(bytes, 36).unwrap_or(0),
            read_u8(bytes, 38).unwrap_or(0),
            read_u32_le(bytes, 39).unwrap_or(0),
            decode_fixed_label(bytes.get(43..54).unwrap_or(&[])),
            decode_fixed_label(bytes.get(54..62).unwrap_or(&[])),
        )
    };

    let root_dir_bytes = u64::from(root_entries).saturating_mul(32);
    let root_dir_sectors = root_dir_bytes.div_ceil(u64::from(bytes_per_sector));
    let fat_sectors = u64::from(fat_count).saturating_mul(u64::from(fat_size_sectors));
    let overhead = u64::from(reserved_sectors)
        .checked_add(fat_sectors)
        .and_then(|value| value.checked_add(root_dir_sectors))
        .ok_or_else(|| "fat: BPB sector arithmetic overflow".to_string())?;
    if overhead >= u64::from(total_sectors) {
        return Err("fat: BPB metadata exceeds total sectors".to_string());
    }
    let data_sectors = u64::from(total_sectors) - overhead;
    let cluster_count = data_sectors / u64::from(sectors_per_cluster);
    if cluster_count == 0 {
        return Err("fat: volume has no data clusters".to_string());
    }
    let fat_type = if is_fat32_bpb {
        if root_cluster < 2 || u64::from(root_cluster) >= cluster_count.saturating_add(2) {
            return Err(format!("fat: invalid FAT32 root cluster {root_cluster}"));
        }
        FatType::Fat32
    } else if cluster_count < 4085 {
        FatType::Fat12
    } else if cluster_count < 65_525 {
        FatType::Fat16
    } else {
        return Err("fat: FAT12/16 layout has too many clusters".to_string());
    };
    let data_start_sector = overhead;
    let geometry = FatGeometry {
        oem_id: String::from_utf8_lossy(oem_raw).trim_end().to_string(),
        bytes_per_sector,
        sectors_per_cluster,
        reserved_sectors,
        fat_count,
        root_entries,
        total_sectors,
        media,
        fat_size_sectors,
        hidden_sectors,
        sectors_per_track,
        head_count,
        fat_type,
        cluster_count,
        root_dir_sectors,
        data_start_sector,
        is_fat32_bpb,
        drive_number,
        boot_signature,
        volume_id,
        volume_label,
        fs_type_label,
        root_cluster,
        fsinfo_sector,
        backup_boot_sector,
        fs_version,
        ext_flags,
        fat_size_16,
        fat_size_32,
    };
    geometry
        .cluster_bytes()
        .ok_or_else(|| "fat: cluster size overflow".to_string())?;
    geometry
        .fat_start_bytes()
        .ok_or_else(|| "fat: FAT offset overflow".to_string())?;
    geometry
        .data_start_bytes()
        .ok_or_else(|| "fat: data offset overflow".to_string())?;
    Ok(geometry)
}

fn decode_fixed_label(bytes: &[u8]) -> String {
    let end = bytes
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(bytes.len());
    String::from_utf8_lossy(bytes.get(..end).unwrap_or(bytes))
        .trim_end()
        .to_string()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FatEntryKind {
    Free,
    Bad,
    Eof,
    Reserved,
    Link(u32),
    Invalid,
}

fn classify_fat_entry(value: u32, fat_type: FatType) -> FatEntryKind {
    match fat_type {
        FatType::Fat12 => match value & 0x0fff {
            0 => FatEntryKind::Free,
            0x0ff7 => FatEntryKind::Bad,
            0x0ff8..=0x0fff => FatEntryKind::Eof,
            0x0ff0..=0x0ff6 => FatEntryKind::Reserved,
            other if other >= 2 => FatEntryKind::Link(other),
            _ => FatEntryKind::Invalid,
        },
        FatType::Fat16 => match value & 0xffff {
            0 => FatEntryKind::Free,
            0xfff7 => FatEntryKind::Bad,
            0xfff8..=0xffff => FatEntryKind::Eof,
            0xfff0..=0xfff6 => FatEntryKind::Reserved,
            other if other >= 2 => FatEntryKind::Link(other),
            _ => FatEntryKind::Invalid,
        },
        FatType::Fat32 => {
            let value = value & 0x0fff_ffff;
            match value {
                0 => FatEntryKind::Free,
                0x0fff_fff7 => FatEntryKind::Bad,
                0x0fff_fff8..=0x0fff_ffff => FatEntryKind::Eof,
                0x0fff_fff0..=0x0fff_fff6 => FatEntryKind::Reserved,
                other if other >= 2 => FatEntryKind::Link(other),
                _ => FatEntryKind::Invalid,
            }
        }
    }
}

fn read_fat_entry(bytes: &[u8], fat_start: u64, cluster: u32, fat_type: FatType) -> Option<u32> {
    let cluster = u64::from(cluster);
    let offset = match fat_type {
        FatType::Fat12 => {
            let index = cluster.checked_add(cluster / 2)?;
            fat_start.checked_add(index)?
        }
        FatType::Fat16 => fat_start.checked_add(cluster.checked_mul(2)?)?,
        FatType::Fat32 => fat_start.checked_add(cluster.checked_mul(4)?)?,
    };
    let offset = usize::try_from(offset).ok()?;
    let raw = match fat_type {
        FatType::Fat12 => {
            let low = u32::from(read_u8(bytes, offset)?);
            let high = u32::from(read_u8(bytes, offset.checked_add(1)?)?);
            let value = low | (high << 8);
            if cluster % 2 == 0 {
                value & 0x0fff
            } else {
                value >> 4
            }
        }
        FatType::Fat16 => u32::from(read_u16_le(bytes, offset)?),
        FatType::Fat32 => read_u32_le(bytes, offset)? & 0x0fff_ffff,
    };
    Some(raw)
}

pub fn parse_fat(bytes: &[u8]) -> Result<Value, String> {
    let geometry = fat_geometry(bytes)?;
    let bytes_per_sector = u64::from(geometry.bytes_per_sector);
    let fat_start = geometry
        .fat_start_bytes()
        .ok_or_else(|| "fat: FAT offset overflow".to_string())?;
    let data_start = geometry
        .data_start_bytes()
        .ok_or_else(|| "fat: data offset overflow".to_string())?;
    let cluster_bytes = geometry
        .cluster_bytes()
        .ok_or_else(|| "fat: cluster size overflow".to_string())?;
    let cluster_limit = geometry.first_data_cluster_limit();

    let scanned = usize::try_from(geometry.cluster_count.min(FAT_MAX_CLUSTERS))
        .map_err(|_| "fat: cluster count overflow".to_string())?;
    let mut entries = Vec::with_capacity(scanned);
    let mut fat_truncated = geometry.cluster_count > FAT_MAX_CLUSTERS;
    for index in 0..scanned {
        let cluster = u32::try_from(index)
            .ok()
            .and_then(|index| index.checked_add(2))
            .ok_or_else(|| "fat: cluster number overflow".to_string())?;
        match read_fat_entry(bytes, fat_start, cluster, geometry.fat_type) {
            Some(value) => entries.push(value),
            None => {
                fat_truncated = true;
                break;
            }
        }
    }

    let mut free = 0u64;
    let mut used = 0u64;
    let mut eof = 0u64;
    let mut bad = 0u64;
    let mut reserved = 0u64;
    let mut invalid_links = 0u64;
    for value in &entries {
        match classify_fat_entry(*value, geometry.fat_type) {
            FatEntryKind::Free => free += 1,
            FatEntryKind::Bad => bad += 1,
            FatEntryKind::Eof => {
                used += 1;
                eof += 1;
            }
            FatEntryKind::Reserved => reserved += 1,
            FatEntryKind::Link(next) => {
                used += 1;
                if u64::from(next) >= cluster_limit {
                    invalid_links += 1;
                }
            }
            FatEntryKind::Invalid => {
                used += 1;
                invalid_links += 1;
            }
        }
    }

    let mut states = vec![0u8; entries.len()];
    let mut cycle_count = 0u64;
    let mut cycle_examples: Vec<u32> = Vec::new();
    for start in 0..entries.len() {
        if states.get(start).copied().unwrap_or(2) != 0 {
            continue;
        }
        let mut path = Vec::new();
        let mut current = start;
        while let Some(state) = states.get(current).copied() {
            if state == 2 {
                break;
            }
            if state == 1 {
                cycle_count = cycle_count.saturating_add(1);
                if cycle_examples.len() < 8
                    && let Ok(cluster) = u32::try_from(current + 2)
                {
                    cycle_examples.push(cluster);
                }
                break;
            }
            if let Some(slot) = states.get_mut(current) {
                *slot = 1;
            }
            path.push(current);
            if path.len() > entries.len() {
                break;
            }
            let Some(value) = entries.get(current).copied() else {
                break;
            };
            match classify_fat_entry(value, geometry.fat_type) {
                FatEntryKind::Link(next)
                    if u64::from(next) >= 2 && u64::from(next) < cluster_limit =>
                {
                    let Ok(next_index) = usize::try_from(u64::from(next) - 2) else {
                        break;
                    };
                    if next_index >= entries.len() {
                        break;
                    }
                    current = next_index;
                }
                _ => break,
            }
        }
        for index in path {
            if let Some(slot) = states.get_mut(index) {
                *slot = 2;
            }
        }
    }

    let (mut root_entries_values, root_truncated, root_cycle) =
        if geometry.fat_type == FatType::Fat32 {
            read_fat32_root(
                bytes,
                &geometry,
                fat_start,
                data_start,
                cluster_bytes,
                cluster_limit,
            )?
        } else {
            read_fat_fixed_root(
                bytes,
                u64::from(geometry.reserved_sectors)
                    .checked_add(
                        u64::from(geometry.fat_count)
                            .saturating_mul(u64::from(geometry.fat_size_sectors)),
                    )
                    .ok_or_else(|| "fat: root directory offset overflow".to_string())?
                    .checked_mul(bytes_per_sector)
                    .ok_or_else(|| "fat: root directory byte offset overflow".to_string())?,
                geometry.root_entries,
                geometry.fat_type,
            )?
        };
    root_entries_values.shrink_to_fit();

    let boot = json!({
        "jump": format!("{:02x}{:02x}", read_u8(bytes, 0).unwrap_or(0), read_u8(bytes, 1).unwrap_or(0)),
        "oem_id": geometry.oem_id,
        "bytes_per_sector": geometry.bytes_per_sector,
        "sectors_per_cluster": geometry.sectors_per_cluster,
        "reserved_sectors": geometry.reserved_sectors,
        "fat_count": geometry.fat_count,
        "root_entries": geometry.root_entries,
        "total_sectors": geometry.total_sectors,
        "media": format!("0x{:02x}", geometry.media),
        "fat_size_sectors": geometry.fat_size_sectors,
        "fat_size_16": geometry.fat_size_16,
        "fat_size_32": geometry.fat_size_32,
        "hidden_sectors": geometry.hidden_sectors,
        "sectors_per_track": geometry.sectors_per_track,
        "head_count": geometry.head_count,
        "fat_type": geometry.fat_type.label(),
        "cluster_count": geometry.cluster_count,
        "cluster_bytes": cluster_bytes,
        "root_dir_sectors": geometry.root_dir_sectors,
        "data_start_sector": geometry.data_start_sector,
        "drive_number": geometry.drive_number,
        "boot_signature": format!("0x{:02x}", geometry.boot_signature),
        "volume_id": format!("{:08x}", geometry.volume_id),
        "volume_label": geometry.volume_label,
        "fs_type_label": geometry.fs_type_label,
        "root_cluster": if geometry.is_fat32_bpb { Some(geometry.root_cluster) } else { None },
        "fsinfo_sector": geometry.fsinfo_sector,
        "backup_boot_sector": geometry.backup_boot_sector,
        "fs_version": geometry.fs_version,
        "ext_flags": geometry.ext_flags,
    });

    let fat_summary = json!({
        "clusters": geometry.cluster_count,
        "scanned_clusters": entries.len(),
        "free": free,
        "used": used,
        "eof": eof,
        "bad": bad,
        "reserved": reserved,
        "invalid_links": invalid_links,
        "cycle_count": cycle_count,
        "cycle_examples": cycle_examples,
        "truncated": fat_truncated,
    });

    Ok(json!({
        "format": "fat",
        "image_sha256": hex(&Sha256::digest(bytes)),
        "boot_sector": boot,
        "fat": fat_summary,
        "root_directory": {
            "mode": if geometry.fat_type == FatType::Fat32 { "cluster_chain" } else { "fixed" },
            "entries": root_entries_values,
            "entry_count": root_entries_values.len(),
            "truncated": root_truncated,
            "cycle": root_cycle,
        },
        "truncated": fat_truncated || root_truncated,
    }))
}

fn read_fat_fixed_root(
    bytes: &[u8],
    root_offset: u64,
    root_entries: u16,
    fat_type: FatType,
) -> Result<(Vec<Value>, bool, bool), String> {
    let mut entries = Vec::new();
    let mut pending_lfn: Vec<(u8, String, u8)> = Vec::new();
    let cap = usize::from(root_entries).min(FAT_MAX_ROOT_ENTRIES);
    let mut truncated = usize::from(root_entries) > cap;
    for index in 0..cap {
        let offset = root_offset
            .checked_add((index as u64).saturating_mul(32))
            .ok_or_else(|| "fat: root entry offset overflow".to_string())?;
        let offset = usize::try_from(offset)
            .map_err(|_| "fat: root entry offset does not fit in address space".to_string())?;
        let Some(raw) = bytes.get(offset..offset.saturating_add(32)) else {
            truncated = true;
            break;
        };
        match process_fat_directory_entry(raw, &mut pending_lfn, &mut entries, fat_type) {
            DirEntryOutcome::End => break,
            DirEntryOutcome::Continue => {}
        }
    }
    Ok((entries, truncated, false))
}

fn read_fat32_root(
    bytes: &[u8],
    geometry: &FatGeometry,
    fat_start: u64,
    data_start: u64,
    cluster_bytes: u64,
    cluster_limit: u64,
) -> Result<(Vec<Value>, bool, bool), String> {
    let mut entries = Vec::new();
    let mut pending_lfn: Vec<(u8, String, u8)> = Vec::new();
    let mut visited = std::collections::BTreeSet::new();
    let mut current = geometry.root_cluster;
    let mut truncated = false;
    let mut cycle = false;
    let mut cluster_count = 0usize;
    let mut ended = false;
    while cluster_count < FAT32_MAX_ROOT_CLUSTERS && !ended {
        if !visited.insert(current) {
            cycle = true;
            break;
        }
        cluster_count += 1;
        if current < 2 || u64::from(current) >= cluster_limit {
            truncated = true;
            break;
        }
        let offset = data_start
            .checked_add(
                u64::from(current - 2)
                    .checked_mul(cluster_bytes)
                    .ok_or_else(|| "fat: root cluster offset overflow".to_string())?,
            )
            .ok_or_else(|| "fat: root cluster offset overflow".to_string())?;
        let offset = usize::try_from(offset)
            .map_err(|_| "fat: root cluster offset does not fit in address space".to_string())?;
        let cluster_len = usize::try_from(cluster_bytes)
            .map_err(|_| "fat: cluster size does not fit in address space".to_string())?;
        if offset
            .checked_add(cluster_len)
            .is_none_or(|end| end > bytes.len())
        {
            truncated = true;
            break;
        }
        let mut relative = 0usize;
        while relative + 32 <= cluster_len {
            let Some(raw) = bytes.get(offset + relative..offset + relative + 32) else {
                truncated = true;
                ended = true;
                break;
            };
            relative += 32;
            if entries.len() >= FAT_MAX_ROOT_ENTRIES {
                truncated = true;
                ended = true;
                break;
            }
            match process_fat_directory_entry(
                raw,
                &mut pending_lfn,
                &mut entries,
                geometry.fat_type,
            ) {
                DirEntryOutcome::End => {
                    ended = true;
                    break;
                }
                DirEntryOutcome::Continue => {}
            }
        }
        if ended {
            break;
        }
        let Some(next_value) = read_fat_entry(bytes, fat_start, current, geometry.fat_type) else {
            truncated = true;
            break;
        };
        match classify_fat_entry(next_value, geometry.fat_type) {
            FatEntryKind::Eof => break,
            FatEntryKind::Link(next) => {
                if u64::from(next) >= cluster_limit {
                    truncated = true;
                    break;
                }
                current = next;
            }
            FatEntryKind::Free
            | FatEntryKind::Bad
            | FatEntryKind::Reserved
            | FatEntryKind::Invalid => {
                truncated = true;
                break;
            }
        }
    }
    if !ended && cluster_count >= FAT32_MAX_ROOT_CLUSTERS {
        truncated = true;
    }
    Ok((entries, truncated, cycle))
}

enum DirEntryOutcome {
    End,
    Continue,
}

fn process_fat_directory_entry(
    raw: &[u8],
    pending_lfn: &mut Vec<(u8, String, u8)>,
    entries: &mut Vec<Value>,
    fat_type: FatType,
) -> DirEntryOutcome {
    let Some(&first) = raw.first() else {
        return DirEntryOutcome::End;
    };
    if first == 0 {
        return DirEntryOutcome::End;
    }
    if first == 0xe5 {
        pending_lfn.clear();
        return DirEntryOutcome::Continue;
    }
    let attributes = raw.get(11).copied().unwrap_or(0);
    if attributes & 0x3f == 0x0f {
        if let Some((sequence, checksum, text)) = decode_lfn_entry(raw) {
            pending_lfn.push((sequence, text, checksum));
        } else {
            pending_lfn.clear();
        }
        return DirEntryOutcome::Continue;
    }

    let short_name = decode_short_name(raw);
    let long_name = assemble_lfn(
        pending_lfn,
        raw.get(11).is_some().then(|| short_checksum(raw)),
    );
    pending_lfn.clear();
    let name = long_name.unwrap_or_else(|| short_name.clone());
    let attr_list = decode_fat_attributes(attributes);
    let directory = attributes & 0x10 != 0;
    let volume_label = attributes & 0x08 != 0 && !directory;

    let create_tenths = raw.get(13).copied().unwrap_or(0);
    let create_time = read_u16_le(raw, 14).unwrap_or(0);
    let create_date = read_u16_le(raw, 16).unwrap_or(0);
    let access_date = read_u16_le(raw, 18).unwrap_or(0);
    let first_cluster_high = read_u16_le(raw, 20).unwrap_or(0);
    let write_time = read_u16_le(raw, 22).unwrap_or(0);
    let write_date = read_u16_le(raw, 24).unwrap_or(0);
    let first_cluster_low = read_u16_le(raw, 26).unwrap_or(0);
    let file_size = read_u32_le(raw, 28).unwrap_or(0);

    let first_cluster = if fat_type == FatType::Fat32 {
        (u32::from(first_cluster_high) << 16) | u32::from(first_cluster_low)
    } else {
        u32::from(first_cluster_low)
    };
    let created = dos_date_time_to_iso(create_date, create_time);
    let modified = dos_date_time_to_iso(write_date, write_time);
    let accessed = dos_date_to_iso(access_date);
    let kind = if directory {
        "directory"
    } else if volume_label {
        "volume-label"
    } else {
        "file"
    };

    let mut entry = Map::new();
    entry.insert("name".to_string(), Value::String(name));
    entry.insert("short_name".to_string(), Value::String(short_name));
    entry.insert("kind".to_string(), Value::String(kind.to_string()));
    entry.insert("directory".to_string(), Value::Bool(directory));
    entry.insert("volume_label".to_string(), Value::Bool(volume_label));
    entry.insert("attributes".to_string(), Value::Array(attr_list));
    entry.insert("attributes_raw".to_string(), json!(attributes));
    entry.insert("size".to_string(), json!(file_size));
    entry.insert("first_cluster".to_string(), json!(first_cluster));
    entry.insert("create_tenths".to_string(), json!(create_tenths));
    if let Some(value) = created {
        entry.insert("created".to_string(), Value::String(value));
    }
    if let Some(value) = modified {
        entry.insert("modified".to_string(), Value::String(value));
    }
    if let Some(value) = accessed {
        entry.insert("accessed".to_string(), Value::String(value));
    }
    entry.insert(
        "raw_sha256".to_string(),
        Value::String(hex(&Sha256::digest(raw))),
    );
    entries.push(Value::Object(entry));
    DirEntryOutcome::Continue
}

fn decode_fat_attributes(attributes: u8) -> Vec<Value> {
    let mut result = Vec::new();
    for (mask, name) in [
        (0x01, "read-only"),
        (0x02, "hidden"),
        (0x04, "system"),
        (0x08, "volume-label"),
        (0x10, "directory"),
        (0x20, "archive"),
        (0x40, "device"),
        (0x80, "reserved"),
    ] {
        if attributes & mask != 0 {
            result.push(Value::String(name.to_string()));
        }
    }
    result
}

fn short_checksum(raw: &[u8]) -> u8 {
    let mut sum = 0u8;
    if let Some(name) = raw.get(..11) {
        for byte in name {
            sum = sum.rotate_right(1).wrapping_add(*byte);
        }
    }
    sum
}

fn decode_lfn_entry(raw: &[u8]) -> Option<(u8, u8, String)> {
    let sequence = raw.first().copied()?;
    let sequence = sequence & 0x1f;
    if sequence == 0 || sequence > 20 {
        return None;
    }
    let checksum = raw.get(13).copied()?;
    let mut units = Vec::with_capacity(13);
    let ranges = [(1usize, 11usize), (14usize, 26usize), (28usize, 32usize)];
    let mut stopped = false;
    for (start, end) in ranges {
        let slice = raw.get(start..end)?;
        for pair in slice.as_chunks::<2>().0 {
            if stopped {
                continue;
            }
            let unit = u16::from_le_bytes(*pair);
            if unit == 0 || unit == 0xffff {
                stopped = true;
                continue;
            }
            units.push(unit);
        }
    }
    let text: String = char::decode_utf16(units)
        .map(|result| result.unwrap_or('\u{fffd}'))
        .collect();
    Some((sequence, checksum, text))
}

fn assemble_lfn(pending: &[(u8, String, u8)], checksum: Option<u8>) -> Option<String> {
    if pending.is_empty() {
        return None;
    }
    let expected = checksum?;
    let mut chunks: Vec<(u8, &str)> = Vec::with_capacity(pending.len());
    let mut max_sequence = 0u8;
    for (sequence, text, entry_checksum) in pending {
        if *entry_checksum != expected || *sequence == 0 || *sequence > 20 {
            return None;
        }
        if chunks.iter().any(|(seen, _)| seen == sequence) {
            return None;
        }
        max_sequence = max_sequence.max(*sequence);
        chunks.push((*sequence, text.as_str()));
    }
    if usize::from(max_sequence) != chunks.len() {
        return None;
    }
    chunks.sort_by_key(|(sequence, _)| *sequence);
    let mut name = String::new();
    for (_, chunk) in chunks {
        name.push_str(chunk);
        if name.chars().count() >= 255 {
            break;
        }
    }
    let name: String = name.chars().take(255).collect();
    (!name.is_empty()).then_some(name)
}

fn decode_short_name(raw: &[u8]) -> String {
    let mut base = raw.get(..8).unwrap_or(&[]).to_vec();
    let ext = raw.get(8..11).unwrap_or(&[]).to_vec();
    if base.first() == Some(&0x05)
        && let Some(first) = base.first_mut()
    {
        *first = 0xe5;
    }
    let flags = raw.get(12).copied().unwrap_or(0);
    let base_text = decode_fat_short_component(&base);
    let ext_text = decode_fat_short_component(&ext);
    let base_text = if flags & 0x08 != 0 {
        base_text.to_lowercase()
    } else {
        base_text
    };
    let ext_text = if flags & 0x10 != 0 {
        ext_text.to_lowercase()
    } else {
        ext_text
    };
    if ext_text.is_empty() {
        base_text
    } else {
        format!("{base_text}.{ext_text}")
    }
}

fn decode_fat_short_component(bytes: &[u8]) -> String {
    let mut output = String::new();
    for &byte in bytes {
        if byte == 0 {
            break;
        }
        let ch = if (0x20..=0x7e).contains(&byte) || byte >= 0x80 {
            char::from(byte)
        } else {
            '?'
        };
        output.push(ch);
    }
    output.trim_end_matches(' ').to_string()
}

fn dos_date_time_to_iso(date: u16, time: u16) -> Option<String> {
    if date == 0 {
        return None;
    }
    let year = 1980 + i64::from((date >> 9) & 0x7f);
    let month = i64::from((date >> 5) & 0x0f);
    let day = i64::from(date & 0x1f);
    let hour = i64::from((time >> 11) & 0x1f);
    let minute = i64::from((time >> 5) & 0x3f);
    let second = i64::from(time & 0x1f) * 2;
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour >= 24
        || minute >= 60
        || second >= 60
    {
        return None;
    }
    Some(format!(
        "{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}"
    ))
}

fn dos_date_to_iso(date: u16) -> Option<String> {
    if date == 0 {
        return None;
    }
    let year = 1980 + i64::from((date >> 9) & 0x7f);
    let month = i64::from((date >> 5) & 0x0f);
    let day = i64::from(date & 0x1f);
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    Some(format!("{year:04}-{month:02}-{day:02}"))
}

// ---------------------------------------------------------------------------
// NTFS
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct NtfsBootLayout {
    bytes_per_sector: u16,
    sectors_per_cluster: u8,
    cluster_size: u64,
    reserved_sectors: u16,
    media: u8,
    sectors_per_track: u16,
    head_count: u16,
    hidden_sectors: u32,
    total_sectors: u64,
    mft_cluster: u64,
    mft_offset: u64,
    mftmirr_cluster: u64,
    clusters_per_file_record: i8,
    file_record_size: u64,
    clusters_per_index_buffer: i8,
    index_buffer_size: u64,
    volume_serial: u64,
    volume_checksum: u32,
}

fn decode_signed_record_clusters(value: u8, cluster_size: u64) -> Option<u64> {
    let signed = value as i8;
    if signed > 0 {
        let clusters = usize::try_from(signed).ok()?;
        if clusters > 64 {
            return None;
        }
        cluster_size.checked_mul(clusters as u64)
    } else if signed < 0 {
        let exponent = signed.unsigned_abs();
        if exponent > 20 {
            return None;
        }
        1u64.checked_shl(u32::from(exponent))
    } else {
        None
    }
}

fn ntfs_boot_layout(bytes: &[u8]) -> Result<NtfsBootLayout, String> {
    if bytes.len() < SECTOR_SIZE {
        return Err("ntfs: boot sector is truncated".to_string());
    }
    if bytes.get(3..11) != Some(b"NTFS    ") {
        return Err("ntfs: missing NTFS OEM identifier".to_string());
    }
    if read_u16_le(bytes, 510) != Some(0xaa55) {
        return Err("ntfs: missing 0x55AA boot signature".to_string());
    }
    if read_u8(bytes, 0) != Some(0xeb) && read_u8(bytes, 0) != Some(0xe9) {
        return Err("ntfs: invalid boot jump instruction".to_string());
    }
    let bytes_per_sector =
        read_u16_le(bytes, 11).ok_or_else(|| "ntfs: missing bytes per sector".to_string())?;
    if !matches!(bytes_per_sector, 512 | 1024 | 2048 | 4096) {
        return Err(format!("ntfs: invalid bytes per sector {bytes_per_sector}"));
    }
    let sectors_per_cluster =
        read_u8(bytes, 13).ok_or_else(|| "ntfs: missing sectors per cluster".to_string())?;
    if sectors_per_cluster == 0
        || !sectors_per_cluster.is_power_of_two()
        || sectors_per_cluster > 128
    {
        return Err(format!(
            "ntfs: invalid sectors per cluster {sectors_per_cluster}"
        ));
    }
    let cluster_size = u64::from(bytes_per_sector)
        .checked_mul(u64::from(sectors_per_cluster))
        .ok_or_else(|| "ntfs: cluster size overflow".to_string())?;
    let reserved_sectors =
        read_u16_le(bytes, 14).ok_or_else(|| "ntfs: missing reserved sectors".to_string())?;
    let media = read_u8(bytes, 21).ok_or_else(|| "ntfs: missing media descriptor".to_string())?;
    let sectors_per_track =
        read_u16_le(bytes, 24).ok_or_else(|| "ntfs: missing sectors per track".to_string())?;
    let head_count =
        read_u16_le(bytes, 26).ok_or_else(|| "ntfs: missing head count".to_string())?;
    let hidden_sectors =
        read_u32_le(bytes, 28).ok_or_else(|| "ntfs: missing hidden sectors".to_string())?;
    let total_sectors =
        read_u64_le(bytes, 40).ok_or_else(|| "ntfs: missing total sectors".to_string())?;
    if total_sectors == 0 {
        return Err("ntfs: total sector count is zero".to_string());
    }
    let total_clusters = total_sectors / u64::from(sectors_per_cluster);
    if total_clusters == 0 {
        return Err("ntfs: volume has no clusters".to_string());
    }
    let mft_cluster =
        read_u64_le(bytes, 48).ok_or_else(|| "ntfs: missing MFT cluster".to_string())?;
    let mftmirr_cluster =
        read_u64_le(bytes, 56).ok_or_else(|| "ntfs: missing MFTMirr cluster".to_string())?;
    if mft_cluster == 0
        || mft_cluster >= total_clusters
        || mftmirr_cluster >= total_clusters && mftmirr_cluster != 0
    {
        return Err("ntfs: MFT cluster is outside the volume".to_string());
    }
    let clusters_per_file_record = read_u8(bytes, 64)
        .ok_or_else(|| "ntfs: missing file record cluster count".to_string())?
        as i8;
    let file_record_size =
        decode_signed_record_clusters(clusters_per_file_record as u8, cluster_size)
            .filter(|size| (256..=NTFS_MAX_RECORD_SIZE as u64).contains(size))
            .ok_or_else(|| "ntfs: invalid file record size".to_string())?;
    let clusters_per_index_buffer = read_u8(bytes, 68)
        .ok_or_else(|| "ntfs: missing index buffer cluster count".to_string())?
        as i8;
    let index_buffer_size =
        decode_signed_record_clusters(clusters_per_index_buffer as u8, cluster_size)
            .filter(|size| (256..=NTFS_MAX_RECORD_SIZE as u64).contains(size))
            .ok_or_else(|| "ntfs: invalid index buffer size".to_string())?;
    let volume_serial =
        read_u64_le(bytes, 72).ok_or_else(|| "ntfs: missing volume serial".to_string())?;
    let volume_checksum = read_u32_le(bytes, 80).unwrap_or(0);
    let mft_offset = mft_cluster
        .checked_mul(cluster_size)
        .ok_or_else(|| "ntfs: MFT offset overflow".to_string())?;
    Ok(NtfsBootLayout {
        bytes_per_sector,
        sectors_per_cluster,
        cluster_size,
        reserved_sectors,
        media,
        sectors_per_track,
        head_count,
        hidden_sectors,
        total_sectors,
        mft_cluster,
        mft_offset,
        mftmirr_cluster,
        clusters_per_file_record,
        file_record_size,
        clusters_per_index_buffer,
        index_buffer_size,
        volume_serial,
        volume_checksum,
    })
}

pub fn parse_ntfs(bytes: &[u8]) -> Result<Value, String> {
    let layout = ntfs_boot_layout(bytes)?;
    let record_size = usize::try_from(layout.file_record_size)
        .map_err(|_| "ntfs: file record size does not fit in address space".to_string())?;
    let max_records = NTFS_MAX_RECORDS
        .min(NTFS_MAX_MFT_BYTES / record_size.max(1))
        .max(1);
    let mft_offset = usize::try_from(layout.mft_offset)
        .map_err(|_| "ntfs: MFT offset does not fit in address space".to_string())?;
    let mut records = Vec::new();
    let mut truncated = false;
    let mut index = 0usize;
    while index < max_records {
        let offset = mft_offset
            .checked_add(index.saturating_mul(record_size))
            .ok_or_else(|| "ntfs: MFT record offset overflow".to_string())?;
        let Some(raw) = bytes.get(offset..offset.saturating_add(record_size)) else {
            truncated = true;
            break;
        };
        if raw.get(..4) != Some(b"FILE") {
            break;
        }
        let record = parse_ntfs_record(raw, index, layout.bytes_per_sector)?;
        records.push(record);
        index += 1;
    }
    if index >= max_records {
        let next_offset = mft_offset.saturating_add(index.saturating_mul(record_size));
        if bytes
            .get(next_offset..next_offset.saturating_add(4))
            .is_some_and(|sig| sig == b"FILE")
        {
            truncated = true;
        }
    }
    let boot = json!({
        "jump": format!("{:02x}{:02x}", read_u8(bytes, 0).unwrap_or(0), read_u8(bytes, 1).unwrap_or(0)),
        "oem_id": String::from_utf8_lossy(bytes.get(3..11).unwrap_or(&[])),
        "bytes_per_sector": layout.bytes_per_sector,
        "sectors_per_cluster": layout.sectors_per_cluster,
        "cluster_size": layout.cluster_size,
        "reserved_sectors": layout.reserved_sectors,
        "media": format!("0x{:02x}", layout.media),
        "sectors_per_track": layout.sectors_per_track,
        "head_count": layout.head_count,
        "hidden_sectors": layout.hidden_sectors,
        "total_sectors": layout.total_sectors,
        "mft_cluster": layout.mft_cluster,
        "mft_offset": layout.mft_offset,
        "mftmirr_cluster": layout.mftmirr_cluster,
        "clusters_per_file_record": layout.clusters_per_file_record,
        "file_record_size": layout.file_record_size,
        "clusters_per_index_buffer": layout.clusters_per_index_buffer,
        "index_buffer_size": layout.index_buffer_size,
        "volume_serial": format!("{:016x}", layout.volume_serial),
        "volume_checksum": layout.volume_checksum,
    });
    Ok(json!({
        "format": "ntfs",
        "image_sha256": hex(&Sha256::digest(bytes)),
        "boot_sector": boot,
        "mft": {
            "offset": layout.mft_offset,
            "record_size": layout.file_record_size,
            "records": records,
            "record_count": records.len(),
            "truncated": truncated,
        },
        "truncated": truncated,
    }))
}

fn parse_ntfs_record(
    raw: &[u8],
    record_index: usize,
    bytes_per_sector: u16,
) -> Result<Value, String> {
    if raw.get(..4) != Some(b"FILE") {
        return Err("ntfs: MFT record signature is not FILE".to_string());
    }
    let lsn = read_u64_le(raw, 8).ok_or_else(|| "ntfs: truncated MFT record LSN".to_string())?;
    let sequence =
        read_u16_le(raw, 16).ok_or_else(|| "ntfs: truncated MFT sequence".to_string())?;
    let hard_links =
        read_u16_le(raw, 18).ok_or_else(|| "ntfs: truncated hard link count".to_string())?;
    let first_attr_offset = usize::from(
        read_u16_le(raw, 20).ok_or_else(|| "ntfs: truncated first attribute offset".to_string())?,
    );
    let flags = read_u16_le(raw, 22).ok_or_else(|| "ntfs: truncated record flags".to_string())?;
    let used_size = usize::try_from(
        read_u32_le(raw, 24).ok_or_else(|| "ntfs: truncated used size".to_string())?,
    )
    .map_err(|_| "ntfs: used size does not fit in address space".to_string())?;
    let allocated_size = usize::try_from(
        read_u32_le(raw, 28).ok_or_else(|| "ntfs: truncated allocated size".to_string())?,
    )
    .map_err(|_| "ntfs: allocated size does not fit in address space".to_string())?;
    let base_record =
        read_u64_le(raw, 32).ok_or_else(|| "ntfs: truncated base record reference".to_string())?;
    let record_number = read_u32_le(raw, 44).unwrap_or(record_index as u32);
    if used_size < 48 || used_size > raw.len() || allocated_size > raw.len() {
        return Err("ntfs: MFT record sizes are out of bounds".to_string());
    }
    if allocated_size != 0 && allocated_size != raw.len() {
        return Err("ntfs: MFT allocated size does not match record size".to_string());
    }
    if first_attr_offset < 48 || first_attr_offset >= used_size {
        return Err("ntfs: MFT first attribute offset is out of bounds".to_string());
    }
    let fixed = apply_ntfs_fixups(raw, bytes_per_sector)?;
    let attribute_end = used_size.min(fixed.len());
    let mut attributes = Vec::new();
    let mut offset = first_attr_offset;
    let mut standard_info: Option<Value> = None;
    let mut file_names: Vec<Value> = Vec::new();
    let mut data_streams: Vec<Value> = Vec::new();
    let mut attribute_count = 0usize;
    while offset + 4 <= attribute_end {
        if attribute_count >= NTFS_MAX_ATTRIBUTES {
            break;
        }
        let attr_type = read_u32_le(&fixed, offset)
            .ok_or_else(|| "ntfs: truncated attribute type".to_string())?;
        if attr_type == 0xffff_ffff || attr_type == 0 {
            break;
        }
        let attr_len = usize::try_from(
            read_u32_le(&fixed, offset + 4)
                .ok_or_else(|| "ntfs: truncated attribute length".to_string())?,
        )
        .map_err(|_| "ntfs: attribute length does not fit in address space".to_string())?;
        if attr_len < 16 {
            return Err("ntfs: attribute length smaller than header".to_string());
        }
        let attr_end = offset
            .checked_add(attr_len)
            .filter(|end| *end <= attribute_end)
            .ok_or_else(|| "ntfs: attribute extends past used size".to_string())?;
        attribute_count += 1;
        let attr = fixed
            .get(offset..attr_end)
            .ok_or_else(|| "ntfs: missing attribute bytes".to_string())?;
        parse_ntfs_attribute(
            attr_type,
            attr,
            &mut attributes,
            &mut standard_info,
            &mut file_names,
            &mut data_streams,
        )?;
        offset = attr_end;
    }

    let directory = flags & 0x0002 != 0;
    let in_use = flags & 0x0001 != 0;
    let best_name = choose_ntfs_name(&file_names);
    let primary_name = best_name
        .as_ref()
        .and_then(|value| value.get("name"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let parent_record = best_name
        .as_ref()
        .and_then(|value| value.get("parent_record"))
        .and_then(Value::as_u64);
    let size = best_name
        .as_ref()
        .and_then(|value| value.get("real_size"))
        .and_then(Value::as_u64);
    let mut record = Map::new();
    record.insert("record_number".to_string(), json!(record_number));
    record.insert("index".to_string(), json!(record_index));
    record.insert("sequence".to_string(), json!(sequence));
    record.insert("lsn".to_string(), json!(lsn));
    record.insert("hard_links".to_string(), json!(hard_links));
    record.insert("flags".to_string(), json!(flags));
    record.insert("in_use".to_string(), Value::Bool(in_use));
    record.insert("directory".to_string(), Value::Bool(directory));
    record.insert("base_record".to_string(), json!(base_record));
    record.insert("used_size".to_string(), json!(used_size));
    record.insert("allocated_size".to_string(), json!(allocated_size));
    record.insert("attribute_count".to_string(), json!(attribute_count));
    if let Some(name) = primary_name {
        record.insert("name".to_string(), Value::String(name));
    }
    if let Some(parent) = parent_record {
        record.insert("parent_record".to_string(), json!(parent));
    }
    if let Some(size) = size {
        record.insert("size".to_string(), json!(size));
    }
    if let Some(standard) = standard_info {
        record.insert("standard_information".to_string(), standard);
    }
    if !file_names.is_empty() {
        record.insert("file_names".to_string(), Value::Array(file_names));
    }
    if !data_streams.is_empty() {
        record.insert("data_streams".to_string(), Value::Array(data_streams));
    }
    record.insert("attributes".to_string(), Value::Array(attributes));
    Ok(Value::Object(record))
}

fn apply_ntfs_fixups(raw: &[u8], bytes_per_sector: u16) -> Result<Vec<u8>, String> {
    let usa_offset = usize::from(
        read_u16_le(raw, 4).ok_or_else(|| "ntfs: truncated update sequence offset".to_string())?,
    );
    let usa_count = usize::from(
        read_u16_le(raw, 6).ok_or_else(|| "ntfs: truncated update sequence count".to_string())?,
    );
    if usa_count < 2 || usa_offset < 42 {
        return Err("ntfs: invalid update sequence array".to_string());
    }
    let usa_bytes = usa_count
        .checked_mul(2)
        .ok_or_else(|| "ntfs: update sequence size overflow".to_string())?;
    if usa_offset
        .checked_add(usa_bytes)
        .is_none_or(|end| end > raw.len())
    {
        return Err("ntfs: update sequence array exceeds record".to_string());
    }
    // The update sequence array protects each logical sector of the record;
    // the sector size comes from the BPB (512, 1024, 2048 or 4096 bytes).
    let stride = usize::from(bytes_per_sector);
    if stride == 0 || raw.len() < stride || !raw.len().is_multiple_of(stride) {
        return Err(format!(
            "ntfs: record size {} is not a positive multiple of sector size {stride}",
            raw.len()
        ));
    }
    let expected_count = raw.len() / stride + 1;
    if usa_count != expected_count {
        return Err(format!(
            "ntfs: update sequence count {usa_count} does not match record size (expected {expected_count})"
        ));
    }
    let mut fixed = raw.to_vec();
    let usn = raw
        .get(usa_offset..usa_offset + 2)
        .ok_or_else(|| "ntfs: missing update sequence number".to_string())?
        .to_vec();
    for sector in 0..(usa_count - 1) {
        let tail_offset = (sector + 1)
            .checked_mul(stride)
            .and_then(|value| value.checked_sub(2))
            .ok_or_else(|| "ntfs: sector tail offset overflow".to_string())?;
        let tail = fixed
            .get(tail_offset..tail_offset + 2)
            .ok_or_else(|| "ntfs: sector tail exceeds record".to_string())?;
        if tail != usn.as_slice() {
            return Err(format!(
                "ntfs: update sequence mismatch in record sector {sector}"
            ));
        }
        let replacement_offset = usa_offset + 2 + sector * 2;
        let replacement = raw
            .get(replacement_offset..replacement_offset + 2)
            .ok_or_else(|| "ntfs: missing update sequence replacement".to_string())?
            .to_vec();
        if let Some(slot) = fixed.get_mut(tail_offset..tail_offset + 2) {
            slot.copy_from_slice(&replacement);
        }
    }
    Ok(fixed)
}

fn parse_ntfs_attribute(
    attr_type: u32,
    attr: &[u8],
    attributes: &mut Vec<Value>,
    standard_info: &mut Option<Value>,
    file_names: &mut Vec<Value>,
    data_streams: &mut Vec<Value>,
) -> Result<(), String> {
    let non_resident = attr.get(8).copied().unwrap_or(0);
    let name_length = usize::from(attr.get(9).copied().unwrap_or(0));
    let name_offset = usize::from(read_u16_le(attr, 10).unwrap_or(0));
    let attr_flags = read_u16_le(attr, 12).unwrap_or(0);
    let attr_id = read_u16_le(attr, 14).unwrap_or(0);
    let name = if name_length > 0 {
        let end = name_offset
            .checked_add(name_length.saturating_mul(2))
            .filter(|end| *end <= attr.len())
            .ok_or_else(|| "ntfs: attribute name exceeds attribute".to_string())?;
        let bytes = attr
            .get(name_offset..end)
            .ok_or_else(|| "ntfs: missing attribute name".to_string())?;
        Some(decode_utf16le(bytes))
    } else {
        None
    };
    let (_resident, value, real_size, allocated_size, initialized_size) = if non_resident == 0 {
        let value_length = usize::try_from(
            read_u32_le(attr, 16)
                .ok_or_else(|| "ntfs: truncated resident value length".to_string())?,
        )
        .map_err(|_| "ntfs: resident value length overflow".to_string())?;
        let value_offset = usize::from(
            read_u16_le(attr, 20).ok_or_else(|| "ntfs: truncated value offset".to_string())?,
        );
        let value_end = value_offset
            .checked_add(value_length)
            .filter(|end| *end <= attr.len())
            .ok_or_else(|| "ntfs: resident value exceeds attribute".to_string())?;
        let value = attr
            .get(value_offset..value_end)
            .ok_or_else(|| "ntfs: missing resident value".to_string())?;
        (
            true,
            Some(value.to_vec()),
            value_length as u64,
            value_length as u64,
            value_length as u64,
        )
    } else {
        if attr.len() < 64 {
            return Err("ntfs: non-resident attribute header is truncated".to_string());
        }
        let lowest_vcn = read_u64_le(attr, 16).unwrap_or(0);
        let highest_vcn = read_u64_le(attr, 24).unwrap_or(0);
        let mapping_offset = usize::from(read_u16_le(attr, 32).unwrap_or(0));
        if mapping_offset > attr.len() {
            return Err("ntfs: mapping pairs offset exceeds attribute".to_string());
        }
        let real_size = read_u64_le(attr, 48).unwrap_or(0);
        let allocated_size = read_u64_le(attr, 40).unwrap_or(0);
        let initialized_size = read_u64_le(attr, 56).unwrap_or(0);
        attributes.push(json!({
            "type": format!("0x{attr_type:08x}"),
            "type_value": attr_type,
            "name": name,
            "non_resident": "non-resident",
            "flags": attr_flags,
            "id": attr_id,
            "lowest_vcn": lowest_vcn,
            "highest_vcn": highest_vcn,
            "mapping_pairs_offset": mapping_offset,
            "real_size": real_size,
            "allocated_size": allocated_size,
            "initialized_size": initialized_size,
        }));
        if attr_type == 0x80 {
            data_streams.push(json!({
                "name": name,
                "resident": false,
                "size": real_size,
                "allocated_size": allocated_size,
                "initialized_size": initialized_size,
                "flags": attr_flags,
                "lowest_vcn": lowest_vcn,
                "highest_vcn": highest_vcn,
            }));
        }
        return Ok(());
    };

    let mut metadata = Map::new();
    metadata.insert(
        "type".to_string(),
        Value::String(format!("0x{attr_type:08x}")),
    );
    metadata.insert("type_value".to_string(), json!(attr_type));
    if let Some(name) = name.clone() {
        metadata.insert("name".to_string(), Value::String(name));
    }
    metadata.insert(
        "non_resident".to_string(),
        Value::String("resident".to_string()),
    );
    metadata.insert("flags".to_string(), json!(attr_flags));
    metadata.insert("id".to_string(), json!(attr_id));
    metadata.insert("size".to_string(), json!(real_size));
    let standard_info_value = match attr_type {
        0x10 => value.as_deref().and_then(parse_ntfs_standard_information),
        0x30 => value.as_deref().and_then(parse_ntfs_file_name),
        _ => None,
    };
    attributes.push(Value::Object(metadata));
    let Some(value_bytes) = value else {
        return Ok(());
    };
    match attr_type {
        0x10 => {
            if let Some(info) = standard_info_value {
                *standard_info = Some(info);
            }
        }
        0x30 => {
            if let Some(name_value) = standard_info_value {
                file_names.push(name_value);
            }
        }
        0x80 => {
            let mut stream = Map::new();
            stream.insert(
                "name".to_string(),
                name.map(Value::String).unwrap_or(Value::Null),
            );
            stream.insert("resident".to_string(), Value::Bool(true));
            stream.insert("size".to_string(), json!(real_size));
            stream.insert("allocated_size".to_string(), json!(allocated_size));
            stream.insert("initialized_size".to_string(), json!(initialized_size));
            stream.insert("flags".to_string(), json!(attr_flags));
            if !value_bytes.is_empty() && real_size <= NTFS_MAX_RESIDENT_VALUE {
                stream.insert(
                    "sha256".to_string(),
                    Value::String(hex(&Sha256::digest(&value_bytes))),
                );
            }
            data_streams.push(Value::Object(stream));
        }
        _ => {}
    }
    Ok(())
}

fn parse_ntfs_standard_information(value: &[u8]) -> Option<Value> {
    if value.len() < 48 {
        return None;
    }
    let created = read_u64_le(value, 0)?;
    let modified = read_u64_le(value, 8)?;
    let mft_modified = read_u64_le(value, 16)?;
    let accessed = read_u64_le(value, 24)?;
    let flags = read_u32_le(value, 32)?;
    let mut info = Map::new();
    info.insert(
        "created".to_string(),
        Value::String(filetime_to_iso(created)),
    );
    info.insert(
        "modified".to_string(),
        Value::String(filetime_to_iso(modified)),
    );
    info.insert(
        "mft_modified".to_string(),
        Value::String(filetime_to_iso(mft_modified)),
    );
    info.insert(
        "accessed".to_string(),
        Value::String(filetime_to_iso(accessed)),
    );
    info.insert("flags".to_string(), json!(flags));
    info.insert("read_only".to_string(), Value::Bool(flags & 0x0001 != 0));
    info.insert("hidden".to_string(), Value::Bool(flags & 0x0002 != 0));
    info.insert("system".to_string(), Value::Bool(flags & 0x0004 != 0));
    info.insert("archive".to_string(), Value::Bool(flags & 0x0020 != 0));
    info.insert("sparse".to_string(), Value::Bool(flags & 0x0200 != 0));
    info.insert(
        "reparse_point".to_string(),
        Value::Bool(flags & 0x0400 != 0),
    );
    info.insert("compressed".to_string(), Value::Bool(flags & 0x0800 != 0));
    info.insert("encrypted".to_string(), Value::Bool(flags & 0x4000 != 0));
    if value.len() >= 72 {
        info.insert(
            "owner_id".to_string(),
            json!(read_u32_le(value, 48).unwrap_or(0)),
        );
        info.insert(
            "security_id".to_string(),
            json!(read_u32_le(value, 52).unwrap_or(0)),
        );
    }
    Some(Value::Object(info))
}

fn parse_ntfs_file_name(value: &[u8]) -> Option<Value> {
    if value.len() < 66 {
        return None;
    }
    let parent_reference = read_u64_le(value, 0)?;
    let created = read_u64_le(value, 8)?;
    let modified = read_u64_le(value, 16)?;
    let mft_modified = read_u64_le(value, 24)?;
    let accessed = read_u64_le(value, 32)?;
    let allocated_size = read_u64_le(value, 40)?;
    let real_size = read_u64_le(value, 48)?;
    let flags = read_u32_le(value, 56)?;
    let name_length = usize::from(*value.get(64)?);
    let namespace = *value.get(65)?;
    let name_end = 66usize.checked_add(name_length.checked_mul(2)?)?;
    let name_bytes = value.get(66..name_end)?;
    let name = decode_utf16le(name_bytes);
    let parent_record = parent_reference & 0x0000_ffff_ffff_ffff;
    let parent_sequence = parent_reference >> 48;
    Some(json!({
        "name": name,
        "namespace": namespace,
        "namespace_label": match namespace {
            0 => "posix",
            1 => "win32",
            2 => "dos",
            3 => "win32-and-dos",
            _ => "unknown",
        },
        "parent_record": parent_record,
        "parent_sequence": parent_sequence,
        "created": filetime_to_iso(created),
        "modified": filetime_to_iso(modified),
        "mft_modified": filetime_to_iso(mft_modified),
        "accessed": filetime_to_iso(accessed),
        "allocated_size": allocated_size,
        "real_size": real_size,
        "flags": flags,
    }))
}

fn choose_ntfs_name(names: &[Value]) -> Option<Value> {
    names
        .iter()
        .find(|value| value.get("namespace").and_then(Value::as_u64) == Some(1))
        .or_else(|| {
            names
                .iter()
                .find(|value| value.get("namespace").and_then(Value::as_u64) == Some(3))
        })
        .or_else(|| {
            names
                .iter()
                .find(|value| value.get("namespace").and_then(Value::as_u64) == Some(0))
        })
        .or_else(|| names.first())
        .cloned()
}

fn decode_utf16le(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes(*pair))
        .take_while(|unit| *unit != 0)
        .collect();
    char::decode_utf16(units)
        .map(|result| result.unwrap_or('\u{fffd}'))
        .collect()
}

// ---------------------------------------------------------------------------
// HFS / HFS+
// ---------------------------------------------------------------------------

pub fn parse_hfs(bytes: &[u8]) -> Result<Value, String> {
    let signature = read_u16_be(bytes, HFS_PLUS_HEADER_OFFSET)
        .ok_or_else(|| "hfs: volume header offset is beyond input".to_string())?;
    match signature {
        0x482b | 0x4858 => parse_hfs_plus(bytes),
        0x4244 => parse_hfs_classic(bytes),
        _ => Err(format!(
            "hfs: unrecognized volume signature 0x{signature:04x}"
        )),
    }
}

#[derive(Debug, Clone)]
struct HfsFork {
    logical_size: u64,
    clump_size: u32,
    total_blocks: u32,
    extents: Vec<(u32, u32)>,
}

struct HfsPlusHeader {
    signature: u16,
    version: u16,
    attributes: u32,
    last_mounted_version: String,
    journal_info_block: u32,
    create_date: u32,
    modify_date: u32,
    backup_date: u32,
    checked_date: u32,
    file_count: u32,
    folder_count: u32,
    block_size: u32,
    total_blocks: u32,
    free_blocks: u32,
    next_allocation: u32,
    rsrc_clump_size: u32,
    data_clump_size: u32,
    next_catalog_id: u32,
    write_count: u32,
    encodings_bitmap: u64,
    finder_info: [u32; 8],
    allocation_file: HfsFork,
    extents_file: HfsFork,
    catalog_file: HfsFork,
    attributes_file: HfsFork,
    startup_file: HfsFork,
}

fn parse_hfs_fork(header: &[u8], offset: usize) -> Result<HfsFork, String> {
    let logical_size = read_u64_be(header, offset)
        .ok_or_else(|| "hfs+: truncated fork logical size".to_string())?;
    let clump_size = read_u32_be(header, offset + 8)
        .ok_or_else(|| "hfs+: truncated fork clump size".to_string())?;
    let total_blocks = read_u32_be(header, offset + 12)
        .ok_or_else(|| "hfs+: truncated fork block count".to_string())?;
    let mut extents = Vec::new();
    let mut extent_offset = offset + 16;
    for _ in 0..HFS_MAX_FORK_EXTENTS {
        let start_block = read_u32_be(header, extent_offset)
            .ok_or_else(|| "hfs+: truncated extent start".to_string())?;
        let block_count = read_u32_be(header, extent_offset + 4)
            .ok_or_else(|| "hfs+: truncated extent count".to_string())?;
        if start_block != 0 || block_count != 0 {
            extents.push((start_block, block_count));
        }
        extent_offset += 8;
    }
    Ok(HfsFork {
        logical_size,
        clump_size,
        total_blocks,
        extents,
    })
}

fn validate_hfs_fork(
    fork: &HfsFork,
    total_blocks: u32,
    block_size: u32,
    name: &str,
) -> Result<(), String> {
    let volume_bytes = u64::from(total_blocks)
        .checked_mul(u64::from(block_size))
        .ok_or_else(|| "hfs+: volume size overflow".to_string())?;
    if fork.logical_size > volume_bytes {
        return Err(format!("hfs+: {name} logical size exceeds volume"));
    }
    let mut extent_blocks = 0u64;
    for &(start_block, block_count) in &fork.extents {
        if block_count == 0 {
            return Err(format!("hfs+: {name} has an empty extent"));
        }
        let end = u64::from(start_block)
            .checked_add(u64::from(block_count))
            .ok_or_else(|| "hfs+: extent range overflow".to_string())?;
        if u64::from(start_block) >= u64::from(total_blocks) || end > u64::from(total_blocks) {
            return Err(format!("hfs+: {name} extent exceeds volume"));
        }
        extent_blocks = extent_blocks
            .checked_add(u64::from(block_count))
            .ok_or_else(|| "hfs+: extent block total overflow".to_string())?;
    }
    if extent_blocks > u64::from(total_blocks) {
        return Err(format!("hfs+: {name} extents exceed volume"));
    }
    Ok(())
}

fn hfs_plus_layout(bytes: &[u8]) -> Result<HfsPlusHeader, String> {
    let header_start = HFS_PLUS_HEADER_OFFSET;
    let header_end = header_start
        .checked_add(HFS_VOLUME_HEADER_SIZE)
        .ok_or_else(|| "hfs+: header offset overflow".to_string())?;
    let header = bytes
        .get(header_start..header_end)
        .ok_or_else(|| "hfs+: volume header is truncated".to_string())?;
    let signature = read_u16_be(header, 0).ok_or_else(|| "hfs+: missing signature".to_string())?;
    let version = read_u16_be(header, 2).ok_or_else(|| "hfs+: missing version".to_string())?;
    if !((signature == 0x482b && version == 4) || (signature == 0x4858 && version == 5)) {
        return Err(format!(
            "hfs+: signature 0x{signature:04x} and version {version} are inconsistent"
        ));
    }
    let attributes =
        read_u32_be(header, 4).ok_or_else(|| "hfs+: missing attributes".to_string())?;
    let last_mounted_raw = header.get(8..12).unwrap_or(&[]);
    let last_mounted_version = String::from_utf8_lossy(last_mounted_raw)
        .trim_matches('\0')
        .to_string();
    let journal_info_block =
        read_u32_be(header, 12).ok_or_else(|| "hfs+: missing journal info block".to_string())?;
    let create_date =
        read_u32_be(header, 16).ok_or_else(|| "hfs+: missing create date".to_string())?;
    let modify_date =
        read_u32_be(header, 20).ok_or_else(|| "hfs+: missing modify date".to_string())?;
    let backup_date =
        read_u32_be(header, 24).ok_or_else(|| "hfs+: missing backup date".to_string())?;
    let checked_date =
        read_u32_be(header, 28).ok_or_else(|| "hfs+: missing checked date".to_string())?;
    let file_count =
        read_u32_be(header, 32).ok_or_else(|| "hfs+: missing file count".to_string())?;
    let folder_count =
        read_u32_be(header, 36).ok_or_else(|| "hfs+: missing folder count".to_string())?;
    let block_size =
        read_u32_be(header, 40).ok_or_else(|| "hfs+: missing block size".to_string())?;
    if !block_size.is_power_of_two() || !(512..=1024 * 1024).contains(&block_size) {
        return Err(format!("hfs+: invalid block size {block_size}"));
    }
    let total_blocks =
        read_u32_be(header, 44).ok_or_else(|| "hfs+: missing total blocks".to_string())?;
    if total_blocks == 0 {
        return Err("hfs+: total block count is zero".to_string());
    }
    let free_blocks =
        read_u32_be(header, 48).ok_or_else(|| "hfs+: missing free blocks".to_string())?;
    if free_blocks > total_blocks {
        return Err("hfs+: free block count exceeds total blocks".to_string());
    }
    if journal_info_block != 0 && journal_info_block >= total_blocks {
        return Err("hfs+: journal info block is outside the volume".to_string());
    }
    let next_allocation = read_u32_be(header, 52).unwrap_or(0);
    let rsrc_clump_size = read_u32_be(header, 56).unwrap_or(0);
    let data_clump_size = read_u32_be(header, 60).unwrap_or(0);
    let next_catalog_id = read_u32_be(header, 64).unwrap_or(0);
    let write_count = read_u32_be(header, 68).unwrap_or(0);
    let encodings_bitmap = read_u64_be(header, 72).unwrap_or(0);
    let mut finder_info = [0u32; 8];
    for (index, slot) in finder_info.iter_mut().enumerate() {
        *slot = read_u32_be(header, 80 + index * 4).unwrap_or(0);
    }
    let allocation_file = parse_hfs_fork(header, 112)?;
    let extents_file = parse_hfs_fork(header, 192)?;
    let catalog_file = parse_hfs_fork(header, 272)?;
    let attributes_file = parse_hfs_fork(header, 352)?;
    let startup_file = parse_hfs_fork(header, 432)?;
    let expected_volume_size = u64::from(total_blocks)
        .checked_mul(u64::from(block_size))
        .ok_or_else(|| "hfs+: volume size overflow".to_string())?;
    if allocation_file.logical_size != expected_volume_size
        || allocation_file.total_blocks != total_blocks
    {
        return Err("hfs+: allocation fork does not match volume size".to_string());
    }
    validate_hfs_fork(
        &allocation_file,
        total_blocks,
        block_size,
        "allocation file",
    )?;
    validate_hfs_fork(&extents_file, total_blocks, block_size, "extents file")?;
    validate_hfs_fork(&catalog_file, total_blocks, block_size, "catalog file")?;
    validate_hfs_fork(
        &attributes_file,
        total_blocks,
        block_size,
        "attributes file",
    )?;
    validate_hfs_fork(&startup_file, total_blocks, block_size, "startup file")?;
    Ok(HfsPlusHeader {
        signature,
        version,
        attributes,
        last_mounted_version,
        journal_info_block,
        create_date,
        modify_date,
        backup_date,
        checked_date,
        file_count,
        folder_count,
        block_size,
        total_blocks,
        free_blocks,
        next_allocation,
        rsrc_clump_size,
        data_clump_size,
        next_catalog_id,
        write_count,
        encodings_bitmap,
        finder_info,
        allocation_file,
        extents_file,
        catalog_file,
        attributes_file,
        startup_file,
    })
}

fn hfs_fork_json(bytes: &[u8], fork: &HfsFork, block_size: u32, attach_btree: bool) -> Value {
    let mut map = Map::new();
    map.insert("logical_size".to_string(), json!(fork.logical_size));
    map.insert("clump_size".to_string(), json!(fork.clump_size));
    map.insert("total_blocks".to_string(), json!(fork.total_blocks));
    map.insert(
        "extents".to_string(),
        Value::Array(
            fork.extents
                .iter()
                .map(|(start, count)| {
                    json!({
                        "start_block": start,
                        "block_count": count,
                    })
                })
                .collect(),
        ),
    );
    if attach_btree && let Some(btree) = parse_hfs_btree_header(bytes, fork, block_size) {
        map.insert("btree_header".to_string(), btree);
    }
    Value::Object(map)
}

fn parse_hfs_btree_header(bytes: &[u8], fork: &HfsFork, block_size: u32) -> Option<Value> {
    let &(start_block, _block_count) = fork.extents.first()?;
    let offset = u64::from(start_block).checked_mul(u64::from(block_size))?;
    let offset = usize::try_from(offset).ok()?;
    let descriptor_end = offset.checked_add(14)?;
    let descriptor = bytes.get(offset..descriptor_end)?;
    let node_kind = *descriptor.get(8)? as i8;
    if node_kind != 1 {
        return None;
    }
    let num_records = read_u16_be(descriptor, 10)?;
    let header_end = descriptor_end.checked_add(56)?;
    let header_record = bytes.get(descriptor_end..header_end)?;
    let tree_depth = read_u16_be(header_record, 0)?;
    let root_node = read_u32_be(header_record, 2)?;
    let leaf_records = read_u32_be(header_record, 6)?;
    let first_leaf_node = read_u32_be(header_record, 10)?;
    let last_leaf_node = read_u32_be(header_record, 14)?;
    let node_size = read_u16_be(header_record, 18)?;
    if node_size < 512
        || usize::from(node_size) > HFS_MAX_BTREE_NODE_SIZE
        || !node_size.is_power_of_two()
    {
        return None;
    }
    let max_key_length = read_u16_be(header_record, 20)?;
    let total_nodes = read_u32_be(header_record, 22)?;
    let free_nodes = read_u32_be(header_record, 26)?;
    let clump_size = read_u32_be(header_record, 32)?;
    let btree_type = *header_record.get(36)?;
    let key_compare_type = *header_record.get(37)?;
    let attributes = read_u32_be(header_record, 38)?;
    let expected_nodes = fork.logical_size / u64::from(node_size);
    Some(json!({
        "node_kind": node_kind,
        "num_records": num_records,
        "tree_depth": tree_depth,
        "root_node": root_node,
        "leaf_records": leaf_records,
        "first_leaf_node": first_leaf_node,
        "last_leaf_node": last_leaf_node,
        "node_size": node_size,
        "max_key_length": max_key_length,
        "total_nodes": total_nodes,
        "expected_nodes": expected_nodes,
        "free_nodes": free_nodes,
        "clump_size": clump_size,
        "btree_type": btree_type,
        "key_compare_type": key_compare_type,
        "attributes": attributes,
    }))
}

fn parse_hfs_plus(bytes: &[u8]) -> Result<Value, String> {
    let layout = hfs_plus_layout(bytes)?;
    let allocation_file = hfs_fork_json(bytes, &layout.allocation_file, layout.block_size, false);
    let extents_file = hfs_fork_json(bytes, &layout.extents_file, layout.block_size, true);
    let catalog_file = hfs_fork_json(bytes, &layout.catalog_file, layout.block_size, true);
    let attributes_file = hfs_fork_json(bytes, &layout.attributes_file, layout.block_size, true);
    let startup_file = hfs_fork_json(bytes, &layout.startup_file, layout.block_size, false);
    let mut journal = None;
    if layout.journal_info_block != 0 {
        let offset = u64::from(layout.journal_info_block)
            .checked_mul(u64::from(layout.block_size))
            .and_then(|value| usize::try_from(value).ok());
        if let Some(offset) = offset
            && let Some(info) = bytes.get(offset..offset.saturating_add(40))
        {
            let flags = read_u32_be(info, 0).unwrap_or(0);
            let device_signature = read_u32_be(info, 4).unwrap_or(0);
            let journal_offset = read_u64_be(info, 8).unwrap_or(0);
            let journal_size = read_u64_be(info, 16).unwrap_or(0);
            let uuid = info.get(24..40).map(hex).unwrap_or_default();
            journal = Some(json!({
                "flags": flags,
                "in_filesystem": flags & 0x0001 != 0,
                "on_other_device": flags & 0x0002 != 0,
                "needs_init": flags & 0x0004 != 0,
                "device_signature": format!("0x{device_signature:08x}"),
                "offset": journal_offset,
                "size": journal_size,
                "uuid": uuid,
            }));
        }
    }
    let attribute_flags = decode_hfs_plus_attributes(layout.attributes);
    let mut root = Map::new();
    root.insert("format".to_string(), Value::String("hfs".to_string()));
    root.insert(
        "image_sha256".to_string(),
        Value::String(hex(&Sha256::digest(bytes))),
    );
    root.insert(
        "variant".to_string(),
        Value::String(if layout.signature == 0x4858 {
            "hfsx".to_string()
        } else {
            "hfs+".to_string()
        }),
    );
    root.insert(
        "volume_header_offset".to_string(),
        json!(HFS_PLUS_HEADER_OFFSET),
    );
    root.insert(
        "signature".to_string(),
        Value::String(if layout.signature == 0x482b {
            "H+".to_string()
        } else {
            "HX".to_string()
        }),
    );
    root.insert("version".to_string(), json!(layout.version));
    root.insert("attributes".to_string(), json!(layout.attributes));
    root.insert("attribute_flags".to_string(), Value::Array(attribute_flags));
    root.insert(
        "last_mounted_version".to_string(),
        Value::String(layout.last_mounted_version),
    );
    root.insert(
        "journal_info_block".to_string(),
        json!(layout.journal_info_block),
    );
    root.insert(
        "created".to_string(),
        Value::String(hfs_time_to_iso(layout.create_date)),
    );
    root.insert(
        "modified".to_string(),
        Value::String(hfs_time_to_iso(layout.modify_date)),
    );
    root.insert(
        "backup".to_string(),
        Value::String(hfs_time_to_iso(layout.backup_date)),
    );
    root.insert(
        "checked".to_string(),
        Value::String(hfs_time_to_iso(layout.checked_date)),
    );
    root.insert("file_count".to_string(), json!(layout.file_count));
    root.insert("folder_count".to_string(), json!(layout.folder_count));
    root.insert("block_size".to_string(), json!(layout.block_size));
    root.insert("total_blocks".to_string(), json!(layout.total_blocks));
    root.insert("free_blocks".to_string(), json!(layout.free_blocks));
    root.insert(
        "used_blocks".to_string(),
        json!(layout.total_blocks.saturating_sub(layout.free_blocks)),
    );
    root.insert("next_allocation".to_string(), json!(layout.next_allocation));
    root.insert("rsrc_clump_size".to_string(), json!(layout.rsrc_clump_size));
    root.insert("data_clump_size".to_string(), json!(layout.data_clump_size));
    root.insert("next_catalog_id".to_string(), json!(layout.next_catalog_id));
    root.insert("write_count".to_string(), json!(layout.write_count));
    root.insert(
        "encodings_bitmap".to_string(),
        json!(layout.encodings_bitmap),
    );
    root.insert(
        "finder_info".to_string(),
        Value::Array(
            layout
                .finder_info
                .iter()
                .map(|value| json!(value))
                .collect(),
        ),
    );
    root.insert("allocation_file".to_string(), allocation_file);
    root.insert("extents_file".to_string(), extents_file);
    root.insert("catalog_file".to_string(), catalog_file);
    root.insert("attributes_file".to_string(), attributes_file);
    root.insert("startup_file".to_string(), startup_file);
    if let Some(journal) = journal {
        root.insert("journal".to_string(), journal);
    }
    Ok(Value::Object(root))
}

fn decode_hfs_plus_attributes(attributes: u32) -> Vec<Value> {
    let mut flags = Vec::new();
    for (mask, name) in [
        (1 << 7, "hardware-locked"),
        (1 << 8, "unmounted"),
        (1 << 9, "spared-blocks"),
        (1 << 10, "no-cache-required"),
        (1 << 11, "inconsistent"),
        (1 << 12, "catalog-node-ids-reused"),
        (1 << 13, "journaled"),
        (1 << 15, "software-locked"),
    ] {
        if attributes & mask != 0 {
            flags.push(Value::String(name.to_string()));
        }
    }
    flags
}

struct HfsClassicLayout {
    attributes: u16,
    create_date: u32,
    modify_date: u32,
    backup_date: u32,
    allocation_block_size: u32,
    allocation_block_count: u16,
    free_blocks: u16,
    allocation_start_block: u16,
    next_cnid: u32,
    volume_name: String,
    file_count: u32,
    folder_count: u32,
    extents_size: u32,
    extents: Vec<(u16, u16)>,
    catalog_size: u32,
    catalog_extents: Vec<(u16, u16)>,
}

fn hfs_classic_layout(bytes: &[u8]) -> Result<HfsClassicLayout, String> {
    let start = HFS_PLUS_HEADER_OFFSET;
    let end = start
        .checked_add(HFS_CLASSIC_MDB_SIZE)
        .ok_or_else(|| "hfs: MDB offset overflow".to_string())?;
    let mdb = bytes
        .get(start..end)
        .ok_or_else(|| "hfs: master directory block is truncated".to_string())?;
    if read_u16_be(mdb, 0) != Some(0x4244) {
        return Err("hfs: invalid MDB signature".to_string());
    }
    let create_date = read_u32_be(mdb, 2).ok_or_else(|| "hfs: missing create date".to_string())?;
    let modify_date = read_u32_be(mdb, 6).ok_or_else(|| "hfs: missing modify date".to_string())?;
    let attributes = read_u16_be(mdb, 10).ok_or_else(|| "hfs: missing attributes".to_string())?;
    let allocation_block_count =
        read_u16_be(mdb, 18).ok_or_else(|| "hfs: missing allocation block count".to_string())?;
    if allocation_block_count == 0 {
        return Err("hfs: allocation block count is zero".to_string());
    }
    let allocation_block_size =
        read_u32_be(mdb, 20).ok_or_else(|| "hfs: missing allocation block size".to_string())?;
    if !(512..=1024 * 1024).contains(&allocation_block_size)
        || !allocation_block_size.is_multiple_of(512)
    {
        return Err(format!(
            "hfs: invalid allocation block size {allocation_block_size}"
        ));
    }
    let allocation_start_block =
        read_u16_be(mdb, 28).ok_or_else(|| "hfs: missing allocation start block".to_string())?;
    if allocation_start_block == 0 {
        return Err("hfs: allocation start block is zero".to_string());
    }
    let next_cnid = read_u32_be(mdb, 30).ok_or_else(|| "hfs: missing next CNID".to_string())?;
    let free_blocks = read_u16_be(mdb, 34).ok_or_else(|| "hfs: missing free blocks".to_string())?;
    if free_blocks > allocation_block_count {
        return Err("hfs: free blocks exceed allocation blocks".to_string());
    }
    let name_length =
        usize::from(read_u8(mdb, 36).ok_or_else(|| "hfs: missing volume name length".to_string())?);
    if name_length == 0 || name_length > 27 {
        return Err(format!("hfs: invalid volume name length {name_length}"));
    }
    let name_bytes = mdb
        .get(37..37 + name_length)
        .ok_or_else(|| "hfs: truncated volume name".to_string())?;
    if !name_bytes.iter().all(|byte| (0x20..=0x7e).contains(byte)) {
        return Err("hfs: non-printable volume name".to_string());
    }
    let volume_name = String::from_utf8_lossy(name_bytes).into_owned();
    let backup_date = read_u32_be(mdb, 64).unwrap_or(0);
    let file_count = read_u32_be(mdb, 84).ok_or_else(|| "hfs: missing file count".to_string())?;
    let folder_count =
        read_u32_be(mdb, 88).ok_or_else(|| "hfs: missing folder count".to_string())?;
    let (extents_size, extents) =
        parse_hfs_classic_extents(mdb, 130, allocation_block_count, "extents overflow file")?;
    let (catalog_size, catalog_extents) =
        parse_hfs_classic_extents(mdb, 146, allocation_block_count, "catalog file")?;
    Ok(HfsClassicLayout {
        attributes,
        create_date,
        modify_date,
        backup_date,
        allocation_block_size,
        allocation_block_count,
        free_blocks,
        allocation_start_block,
        next_cnid,
        volume_name,
        file_count,
        folder_count,
        extents_size,
        extents,
        catalog_size,
        catalog_extents,
    })
}

fn parse_hfs_classic_extents(
    mdb: &[u8],
    offset: usize,
    allocation_block_count: u16,
    name: &str,
) -> Result<(u32, Vec<(u16, u16)>), String> {
    let file_size = read_u32_be(mdb, offset).ok_or_else(|| format!("hfs: missing {name} size"))?;
    let mut extents = Vec::new();
    let mut total = 0u64;
    for index in 0..3usize {
        let start = offset + 4 + index * 4;
        let start_block =
            read_u16_be(mdb, start).ok_or_else(|| format!("hfs: truncated {name} extent"))?;
        let block_count =
            read_u16_be(mdb, start + 2).ok_or_else(|| format!("hfs: truncated {name} extent"))?;
        if start_block == 0 && block_count == 0 {
            continue;
        }
        let end = u64::from(start_block)
            .checked_add(u64::from(block_count))
            .ok_or_else(|| format!("hfs: {name} extent overflow"))?;
        if u64::from(start_block) >= u64::from(allocation_block_count)
            || end > u64::from(allocation_block_count)
        {
            return Err(format!("hfs: {name} extent exceeds volume"));
        }
        total = total
            .checked_add(u64::from(block_count))
            .ok_or_else(|| format!("hfs: {name} extent total overflow"))?;
        extents.push((start_block, block_count));
    }
    if total > u64::from(allocation_block_count) {
        return Err(format!("hfs: {name} extents exceed volume"));
    }
    Ok((file_size, extents))
}

fn parse_hfs_classic(bytes: &[u8]) -> Result<Value, String> {
    let layout = hfs_classic_layout(bytes)?;
    Ok(json!({
        "format": "hfs",
        "image_sha256": hex(&Sha256::digest(bytes)),
        "variant": "hfs",
        "volume_header_offset": HFS_PLUS_HEADER_OFFSET,
        "signature": "BD",
        "attributes": layout.attributes,
        "created": hfs_time_to_iso(layout.create_date),
        "modified": hfs_time_to_iso(layout.modify_date),
        "backup": hfs_time_to_iso(layout.backup_date),
        "volume_name": layout.volume_name,
        "allocation_block_size": layout.allocation_block_size,
        "allocation_block_count": layout.allocation_block_count,
        "free_blocks": layout.free_blocks,
        "used_blocks": layout.allocation_block_count.saturating_sub(layout.free_blocks),
        "allocation_start_block": layout.allocation_start_block,
        "next_cnid": layout.next_cnid,
        "file_count": layout.file_count,
        "folder_count": layout.folder_count,
        "extents_overflow_file": {
            "logical_size": layout.extents_size,
            "extents": layout.extents.iter().map(|(start, count)| json!({
                "start_block": start,
                "block_count": count,
            })).collect::<Vec<_>>(),
        },
        "catalog_file": {
            "logical_size": layout.catalog_size,
            "extents": layout.catalog_extents.iter().map(|(start, count)| json!({
                "start_block": start,
                "block_count": count,
            })).collect::<Vec<_>>(),
        },
    }))
}

// ---------------------------------------------------------------------------
// Timestamp and binary helpers
// ---------------------------------------------------------------------------

pub(crate) fn unix_to_iso(seconds: i64) -> String {
    let days = seconds.div_euclid(86_400);
    let seconds_of_day = seconds.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        seconds_of_day / 3_600,
        (seconds_of_day % 3_600) / 60,
        seconds_of_day % 60
    )
}

pub(crate) fn filetime_to_iso(filetime: u64) -> String {
    let seconds = i128::from(filetime / 10_000_000) - 11_644_473_600i128;
    let clamped = i64::try_from(seconds).unwrap_or(if seconds < 0 { i64::MIN } else { i64::MAX });
    unix_to_iso(clamped)
}

fn hfs_time_to_iso(seconds: u32) -> String {
    // HFS/HFS+ epochs are 1904-01-01, 2,082,844,800 seconds before Unix.
    unix_to_iso(i64::from(seconds) - 2_082_844_800)
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let days = days + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month + 2) / 5 + 1;
    let month = if month < 10 { month + 3 } else { month - 9 };
    (if month <= 2 { year + 1 } else { year }, month, day)
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut output = String::with_capacity(bytes.len().saturating_mul(2));
    for byte in bytes {
        let _ = write!(output, "{byte:02x}");
    }
    output
}

fn read_u8(bytes: &[u8], offset: usize) -> Option<u8> {
    bytes.get(offset).copied()
}

fn read_u16_le(bytes: &[u8], offset: usize) -> Option<u16> {
    let end = offset.checked_add(2)?;
    let slice: [u8; 2] = bytes.get(offset..end)?.try_into().ok()?;
    Some(u16::from_le_bytes(slice))
}

fn read_u16_be(bytes: &[u8], offset: usize) -> Option<u16> {
    let end = offset.checked_add(2)?;
    let slice: [u8; 2] = bytes.get(offset..end)?.try_into().ok()?;
    Some(u16::from_be_bytes(slice))
}

fn read_u32_le(bytes: &[u8], offset: usize) -> Option<u32> {
    let end = offset.checked_add(4)?;
    let slice: [u8; 4] = bytes.get(offset..end)?.try_into().ok()?;
    Some(u32::from_le_bytes(slice))
}

fn read_u32_be(bytes: &[u8], offset: usize) -> Option<u32> {
    let end = offset.checked_add(4)?;
    let slice: [u8; 4] = bytes.get(offset..end)?.try_into().ok()?;
    Some(u32::from_be_bytes(slice))
}

fn read_u64_le(bytes: &[u8], offset: usize) -> Option<u64> {
    let end = offset.checked_add(8)?;
    let slice: [u8; 8] = bytes.get(offset..end)?.try_into().ok()?;
    Some(u64::from_le_bytes(slice))
}

fn read_u64_be(bytes: &[u8], offset: usize) -> Option<u64> {
    let end = offset.checked_add(8)?;
    let slice: [u8; 8] = bytes.get(offset..end)?.try_into().ok()?;
    Some(u64::from_be_bytes(slice))
}

#[cfg(test)]
#[path = "../../tests/unit/diff/filesystems.rs"]
mod tests;
