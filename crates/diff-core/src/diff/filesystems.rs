//! Bounded FAT12/16/32, NTFS and HFS/HFS+ filesystem image metadata parsers.
//!
//! These parsers intentionally stay at the metadata layer: boot sectors/volume
//! headers, FAT allocation summaries and root directory entries, the first
//! bounded $MFT records, and HFS+ volume/B-tree header metadata. File payloads
//! are never extracted and no recursive directory walk is attempted. Every
//! offset, count and allocation is capped or checked so malformed images fail
//! cleanly and fall back to binary comparison. See `docs/FORMAT-EVALUATIONS.md`.

use std::collections::{BTreeMap, BTreeSet};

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

// Shared traversal bounds. Every recursive filesystem walker uses these
// explicit caps so hostile images cannot cause unbounded work.
const FS_TRAVERSAL_MAX_DEPTH: usize = 16;
const FS_TRAVERSAL_MAX_ENTRIES: usize = 1024;
const FS_TRAVERSAL_MAX_PAYLOAD_BYTES_PER_FILE: u64 = 512 * 1024;
const FS_TRAVERSAL_MAX_PAYLOAD_BYTES_TOTAL: u64 = 4 * 1024 * 1024;
const FS_PREVIEW_BYTES: usize = 16;
const FS_MAX_PATH_LEN: usize = 4096;
const FAT_TRAVERSAL_MAX_DIR_CLUSTERS: usize = 256;
const FAT_TRAVERSAL_MAX_FILE_CLUSTERS: usize = 4096;
const NTFS_TRAVERSAL_MAX_INDEX_NODES: usize = 64;
const NTFS_TRAVERSAL_MAX_INDEX_DEPTH: usize = 16;
const NTFS_TRAVERSAL_MAX_INDEX_ENTRIES: usize = 512;
const NTFS_TRAVERSAL_MAX_ATTRIBUTE_LIST_REFERENCED_RECORDS: usize = 32;
const NTFS_TRAVERSAL_MAX_ATTRIBUTE_LIST_BYTES: u64 = 256 * 1024;
const NTFS_TRAVERSAL_MAX_RUNS: usize = 512;
const HFS_TRAVERSAL_MAX_NODES: usize = 128;
const HFS_TRAVERSAL_MAX_CATALOG_RECORDS: usize = 2048;
const HFS_TRAVERSAL_MAX_EXTENT_RECORDS: usize = 1024;
const HFS_TRAVERSAL_MAX_FORK_EXTENTS: usize = 1024;
const HFS_TRAVERSAL_MAX_ATTRIBUTE_NODES: usize = 64;
const HFS_TRAVERSAL_MAX_ATTRIBUTE_RECORDS: usize = 512;
const HFS_TRAVERSAL_MAX_DECMPFS_ATTRIBUTES: usize = 128;
const HFS_TRAVERSAL_MAX_DECMPFS_BYTES: usize = 512 * 1024;

// ---------------------------------------------------------------------------
// Shared safe-path and payload helpers
// ---------------------------------------------------------------------------

fn is_dot_component(name: &str) -> bool {
    name == "." || name == ".."
}

/// Rejects names that could escape a normalized relative path when joined
/// with `/`. Returns the unchanged component when it is safe.
fn safe_path_component(name: &str) -> Option<&str> {
    if name.is_empty() || is_dot_component(name) || name.len() > 255 {
        return None;
    }
    for ch in name.chars() {
        if ch == '/' || ch == '\\' || ch == ':' || ch == '\0' || ch.is_control() {
            return None;
        }
    }
    Some(name)
}

fn join_relative_path(parent: &str, name: &str) -> Option<String> {
    let component = safe_path_component(name)?;
    let extra = component.len() + usize::from(!parent.is_empty());
    let total = parent.len().checked_add(extra)?;
    if total > FS_MAX_PATH_LEN {
        return None;
    }
    let mut path = String::with_capacity(total);
    if !parent.is_empty() {
        path.push_str(parent);
        path.push('/');
    }
    path.push_str(component);
    Some(path)
}

fn insert_payload_fields(
    entry: &mut Map<String, Value>,
    sha256: &str,
    hashed_bytes: u64,
    declared_size: u64,
    complete: bool,
    truncated: bool,
    preview: &str,
) {
    entry.insert(
        "payload_sha256".to_string(),
        Value::String(sha256.to_string()),
    );
    entry.insert("payload_size".to_string(), json!(declared_size));
    entry.insert("payload_hashed_bytes".to_string(), json!(hashed_bytes));
    entry.insert("payload_complete".to_string(), Value::Bool(complete));
    entry.insert("payload_truncated".to_string(), Value::Bool(truncated));
    entry.insert(
        "preview_hex".to_string(),
        Value::String(preview.to_string()),
    );
}

fn traversal_limits_json(extra: Value) -> Value {
    let mut limits = Map::new();
    limits.insert("max_depth".to_string(), json!(FS_TRAVERSAL_MAX_DEPTH));
    limits.insert("max_entries".to_string(), json!(FS_TRAVERSAL_MAX_ENTRIES));
    limits.insert(
        "max_payload_bytes_per_file".to_string(),
        json!(FS_TRAVERSAL_MAX_PAYLOAD_BYTES_PER_FILE),
    );
    limits.insert(
        "max_total_payload_bytes".to_string(),
        json!(FS_TRAVERSAL_MAX_PAYLOAD_BYTES_TOTAL),
    );
    limits.insert("preview_bytes".to_string(), json!(FS_PREVIEW_BYTES));
    if let Value::Object(extra_map) = extra {
        for (key, value) in extra_map {
            limits.insert(key, value);
        }
    }
    Value::Object(limits)
}

struct PayloadAccumulator {
    hasher: Sha256,
    hashed_bytes: u64,
    preview: Vec<u8>,
    limit: u64,
}

impl PayloadAccumulator {
    fn new(limit: u64) -> Self {
        Self {
            hasher: Sha256::new(),
            hashed_bytes: 0,
            preview: Vec::new(),
            limit,
        }
    }

    fn remaining(&self) -> u64 {
        self.limit.saturating_sub(self.hashed_bytes)
    }

    fn update(&mut self, bytes: &[u8]) {
        let remaining = self.remaining();
        if remaining == 0 {
            return;
        }
        let take_u64 = u64::try_from(bytes.len())
            .unwrap_or(u64::MAX)
            .min(remaining);
        let take = usize::try_from(take_u64).unwrap_or(0).min(bytes.len());
        let Some(slice) = bytes.get(..take) else {
            return;
        };
        self.hasher.update(slice);
        if self.preview.len() < FS_PREVIEW_BYTES {
            let need = FS_PREVIEW_BYTES - self.preview.len();
            let from_slice = slice.len().min(need);
            if let Some(part) = slice.get(..from_slice) {
                self.preview.extend_from_slice(part);
            }
        }
        self.hashed_bytes = self.hashed_bytes.saturating_add(take_u64);
    }

    fn update_zeros(&mut self, count: u64) {
        let mut remaining = count.min(self.remaining());
        let zeros = [0u8; 4096];
        while remaining > 0 {
            let chunk = usize::try_from(remaining.min(zeros.len() as u64)).unwrap_or(0);
            let Some(slice) = zeros.get(..chunk) else {
                break;
            };
            let before = self.hashed_bytes;
            self.update(slice);
            if self.hashed_bytes == before {
                break;
            }
            remaining = remaining.saturating_sub(self.hashed_bytes.saturating_sub(before));
        }
    }

    fn finish(self, declared_size: u64, complete: bool) -> PayloadResult {
        PayloadResult {
            sha256: hex(&self.hasher.finalize()),
            hashed_bytes: self.hashed_bytes,
            declared_size,
            complete,
            truncated: !complete || self.hashed_bytes < declared_size,
            preview: hex(&self.preview),
        }
    }
}

#[derive(Clone)]
struct PayloadResult {
    sha256: String,
    hashed_bytes: u64,
    declared_size: u64,
    complete: bool,
    truncated: bool,
    preview: String,
}

impl PayloadResult {
    fn insert_into(&self, entry: &mut Map<String, Value>) {
        insert_payload_fields(
            entry,
            &self.sha256,
            self.hashed_bytes,
            self.declared_size,
            self.complete,
            self.truncated,
            &self.preview,
        );
    }
}

fn payload_limit(remaining_total: u64) -> u64 {
    FS_TRAVERSAL_MAX_PAYLOAD_BYTES_PER_FILE.min(remaining_total)
}

// ---------------------------------------------------------------------------
// Detection helpers shared with `detect.rs`
// ---------------------------------------------------------------------------

pub(crate) fn is_ntfs_boot(bytes: &[u8]) -> bool {
    bytes.len() >= SECTOR_SIZE
        && bytes.get(3..11) == Some(b"NTFS    ".as_slice())
        && read_u16_le(bytes, 510) == Some(0xaa55)
        && (read_u8(bytes, 0) == Some(0xeb) || read_u8(bytes, 0) == Some(0xe9))
        && ntfs_boot_layout(bytes).is_ok()
}

pub(crate) fn is_fat_boot(bytes: &[u8], name_lower: &str) -> bool {
    if bytes.len() < SECTOR_SIZE
        || !(read_u8(bytes, 0) == Some(0xeb) || read_u8(bytes, 0) == Some(0xe9))
        || read_u16_le(bytes, 510) != Some(0xaa55)
        || bytes.get(3..11).is_none_or(|oem| {
            oem.is_empty() || !oem.iter().all(|byte| (0x20..=0x7e).contains(byte))
        })
    {
        return false;
    }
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

    let traversal = traverse_fat(
        bytes,
        &geometry,
        fat_start,
        data_start,
        cluster_bytes,
        cluster_limit,
        &root_entries_values,
        root_truncated || root_cycle,
    );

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

    let traversal_truncated = traversal
        .get("truncated")
        .and_then(Value::as_bool)
        .unwrap_or(true);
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
        "traversal": traversal,
        "truncated": fat_truncated || root_truncated || traversal_truncated,
    }))
}

struct FatTraversalState<'a> {
    bytes: &'a [u8],
    geometry: &'a FatGeometry,
    fat_start: u64,
    data_start: u64,
    cluster_bytes: u64,
    cluster_limit: u64,
    entries: Vec<(String, Value)>,
    file_count: u64,
    directory_count: u64,
    total_hashed: u64,
    truncated: bool,
    cycles: u64,
    unsafe_entries: u64,
    depth_limit_hits: u64,
    max_depth_reached: usize,
    visited_directories: BTreeSet<u32>,
}

#[allow(clippy::too_many_arguments)]
fn traverse_fat(
    bytes: &[u8],
    geometry: &FatGeometry,
    fat_start: u64,
    data_start: u64,
    cluster_bytes: u64,
    cluster_limit: u64,
    root_entries: &[Value],
    root_truncated: bool,
) -> Value {
    let mut visited_directories = BTreeSet::new();
    if geometry.fat_type == FatType::Fat32 {
        visited_directories.insert(geometry.root_cluster);
    }
    let mut state = FatTraversalState {
        bytes,
        geometry,
        fat_start,
        data_start,
        cluster_bytes,
        cluster_limit,
        entries: Vec::new(),
        file_count: 0,
        directory_count: 0,
        total_hashed: 0,
        truncated: root_truncated,
        cycles: 0,
        unsafe_entries: 0,
        depth_limit_hits: 0,
        max_depth_reached: 0,
        visited_directories,
    };
    process_fat_entry_list(&mut state, root_entries, "", 0);
    state.entries.sort_by(|left, right| left.0.cmp(&right.0));
    let traversal_entries: Vec<Value> = state.entries.into_iter().map(|(_, value)| value).collect();
    json!({
        "entries": traversal_entries,
        "entry_count": traversal_entries.len(),
        "file_count": state.file_count,
        "directory_count": state.directory_count,
        "payload_bytes_hashed": state.total_hashed,
        "truncated": state.truncated,
        "cycles": state.cycles,
        "unsafe_entries": state.unsafe_entries,
        "depth_limit_hits": state.depth_limit_hits,
        "max_depth_reached": state.max_depth_reached,
        "limits": traversal_limits_json(json!({
            "max_directory_clusters": FAT_TRAVERSAL_MAX_DIR_CLUSTERS,
            "max_file_clusters": FAT_TRAVERSAL_MAX_FILE_CLUSTERS,
        })),
    })
}

fn process_fat_entry_list(
    state: &mut FatTraversalState<'_>,
    entries: &[Value],
    parent_path: &str,
    depth: usize,
) {
    for entry in entries {
        if state.entries.len() >= FS_TRAVERSAL_MAX_ENTRIES {
            state.truncated = true;
            return;
        }
        let Some(object) = entry.as_object() else {
            continue;
        };
        let name = object
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if is_dot_component(&name) {
            continue;
        }
        if object
            .get("volume_label")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            continue;
        }
        let directory = object
            .get("directory")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let size = object.get("size").and_then(Value::as_u64).unwrap_or(0);
        let first_cluster = object
            .get("first_cluster")
            .and_then(Value::as_u64)
            .and_then(|value| u32::try_from(value).ok())
            .unwrap_or(0);
        let Some(path) = join_relative_path(parent_path, &name) else {
            state.unsafe_entries = state.unsafe_entries.saturating_add(1);
            continue;
        };
        state.max_depth_reached = state.max_depth_reached.max(depth);

        let mut out = Map::new();
        out.insert("path".to_string(), Value::String(path.clone()));
        out.insert("name".to_string(), Value::String(name));
        out.insert(
            "kind".to_string(),
            Value::String(if directory { "directory" } else { "file" }.to_string()),
        );
        out.insert("directory".to_string(), Value::Bool(directory));
        out.insert("size".to_string(), json!(size));
        out.insert("first_cluster".to_string(), json!(first_cluster));
        for key in [
            "short_name",
            "attributes",
            "attributes_raw",
            "create_tenths",
            "created",
            "modified",
            "accessed",
            "raw_sha256",
        ] {
            if let Some(value) = object.get(key) {
                out.insert(key.to_string(), value.clone());
            }
        }

        if directory {
            state.directory_count = state.directory_count.saturating_add(1);
            state.entries.push((path.clone(), Value::Object(out)));
            let valid_cluster =
                first_cluster >= 2 && u64::from(first_cluster) < state.cluster_limit;
            if !valid_cluster {
                state.truncated = true;
                continue;
            }
            if depth >= FS_TRAVERSAL_MAX_DEPTH {
                state.depth_limit_hits = state.depth_limit_hits.saturating_add(1);
                state.truncated = true;
                continue;
            }
            if !state.visited_directories.insert(first_cluster) {
                state.cycles = state.cycles.saturating_add(1);
                state.truncated = true;
                continue;
            }
            let (child_entries, dir_truncated, dir_cycle) = read_fat_directory_chain(
                state.bytes,
                state.geometry,
                state.fat_start,
                state.data_start,
                state.cluster_bytes,
                state.cluster_limit,
                first_cluster,
            );
            if dir_truncated {
                state.truncated = true;
            }
            if dir_cycle {
                state.cycles = state.cycles.saturating_add(1);
                state.truncated = true;
            }
            process_fat_entry_list(state, &child_entries, &path, depth.saturating_add(1));
        } else {
            let payload = hash_fat_file_payload(state, first_cluster, size);
            if payload.truncated || !payload.complete {
                state.truncated = true;
            }
            payload.insert_into(&mut out);
            state.file_count = state.file_count.saturating_add(1);
            state.entries.push((path, Value::Object(out)));
        }
    }
}

fn read_fat_directory_chain(
    bytes: &[u8],
    geometry: &FatGeometry,
    fat_start: u64,
    data_start: u64,
    cluster_bytes: u64,
    cluster_limit: u64,
    start_cluster: u32,
) -> (Vec<Value>, bool, bool) {
    let mut entries = Vec::new();
    let mut pending_lfn: Vec<(u8, String, u8)> = Vec::new();
    let mut visited = BTreeSet::new();
    let mut current = start_cluster;
    let mut truncated = false;
    let mut cycle = false;
    let mut cluster_count = 0usize;
    let mut ended = false;
    if start_cluster < 2 || u64::from(start_cluster) >= cluster_limit {
        return (entries, true, false);
    }
    let Ok(cluster_len) = usize::try_from(cluster_bytes) else {
        return (entries, true, false);
    };
    while cluster_count < FAT_TRAVERSAL_MAX_DIR_CLUSTERS && !ended {
        if !visited.insert(current) {
            cycle = true;
            break;
        }
        cluster_count += 1;
        if current < 2 || u64::from(current) >= cluster_limit {
            truncated = true;
            break;
        }
        let offset = u64::from(current - 2)
            .checked_mul(cluster_bytes)
            .and_then(|value| data_start.checked_add(value))
            .and_then(|value| usize::try_from(value).ok());
        let Some(offset) = offset else {
            truncated = true;
            break;
        };
        let Some(cluster_end) = offset.checked_add(cluster_len) else {
            truncated = true;
            break;
        };
        let Some(cluster) = bytes.get(offset..cluster_end) else {
            truncated = true;
            break;
        };
        let mut relative = 0usize;
        while relative
            .checked_add(32)
            .is_some_and(|end| end <= cluster_len)
        {
            if entries.len() >= FS_TRAVERSAL_MAX_ENTRIES {
                truncated = true;
                ended = true;
                break;
            }
            let Some(end) = relative.checked_add(32) else {
                truncated = true;
                ended = true;
                break;
            };
            let Some(raw) = cluster.get(relative..end) else {
                truncated = true;
                ended = true;
                break;
            };
            relative = end;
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
        if cluster_count >= FAT_TRAVERSAL_MAX_DIR_CLUSTERS {
            truncated = true;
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
    if !ended && cluster_count >= FAT_TRAVERSAL_MAX_DIR_CLUSTERS {
        truncated = true;
    }
    (entries, truncated, cycle)
}

fn hash_fat_file_payload(
    state: &mut FatTraversalState<'_>,
    first_cluster: u32,
    size: u64,
) -> PayloadResult {
    let remaining_total = FS_TRAVERSAL_MAX_PAYLOAD_BYTES_TOTAL.saturating_sub(state.total_hashed);
    let limit = payload_limit(remaining_total);
    let mut acc = PayloadAccumulator::new(limit);
    if size == 0 {
        return acc.finish(0, true);
    }
    let mut current = first_cluster;
    let mut visited = BTreeSet::new();
    let mut truncated = false;
    let mut steps = 0usize;
    while acc.hashed_bytes < size {
        if acc.remaining() == 0 {
            truncated = true;
            break;
        }
        if current < 2 || u64::from(current) >= state.cluster_limit {
            truncated = true;
            break;
        }
        if !visited.insert(current) {
            state.cycles = state.cycles.saturating_add(1);
            truncated = true;
            break;
        }
        steps += 1;
        if steps > FAT_TRAVERSAL_MAX_FILE_CLUSTERS {
            truncated = true;
            break;
        }
        let offset = u64::from(current - 2)
            .checked_mul(state.cluster_bytes)
            .and_then(|value| state.data_start.checked_add(value));
        let Some(offset) = offset else {
            truncated = true;
            break;
        };
        let remaining_file = size.saturating_sub(acc.hashed_bytes);
        let needed = state.cluster_bytes.min(remaining_file).min(acc.remaining());
        if needed == 0 {
            truncated = true;
            break;
        }
        let Some(end) = offset.checked_add(needed) else {
            truncated = true;
            break;
        };
        let Ok(start_index) = usize::try_from(offset) else {
            truncated = true;
            break;
        };
        let Ok(end_index) = usize::try_from(end) else {
            truncated = true;
            break;
        };
        let Some(slice) = state.bytes.get(start_index..end_index) else {
            truncated = true;
            break;
        };
        acc.update(slice);
        if acc.hashed_bytes >= size {
            break;
        }
        if acc.remaining() == 0 {
            truncated = true;
            break;
        }
        let Some(next_value) = read_fat_entry(
            state.bytes,
            state.fat_start,
            current,
            state.geometry.fat_type,
        ) else {
            truncated = true;
            break;
        };
        match classify_fat_entry(next_value, state.geometry.fat_type) {
            FatEntryKind::Eof => {
                if acc.hashed_bytes < size {
                    truncated = true;
                }
                break;
            }
            FatEntryKind::Link(next) => {
                if u64::from(next) < 2 || u64::from(next) >= state.cluster_limit {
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
    let complete = !truncated && acc.hashed_bytes == size;
    let hashed = acc.hashed_bytes;
    state.total_hashed = state.total_hashed.saturating_add(hashed);
    if !complete {
        state.truncated = true;
    }
    let mut result = acc.finish(size, complete);
    result.truncated = truncated || !complete || result.hashed_bytes < size;
    result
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

#[derive(Debug, Clone, Copy)]
struct NtfsRecordContext {
    bytes_per_sector: u16,
    cluster_size: u64,
    total_clusters: u64,
}

#[derive(Debug, Clone)]
struct NtfsRun {
    vcn: u64,
    length: u64,
    lcn: Option<u64>,
}

impl NtfsRun {
    fn to_json(&self, cluster_size: u64) -> Value {
        json!({
            "vcn": self.vcn,
            "length_clusters": self.length,
            "length_bytes": self.length.checked_mul(cluster_size),
            "lcn": self.lcn,
            "sparse": self.lcn.is_none(),
        })
    }
}

#[derive(Debug, Clone)]
struct NtfsAttrSummary {
    attr_type: u32,
    name: Option<String>,
    non_resident: bool,
    resident_value: Option<Vec<u8>>,
    real_size: u64,
    allocated_size: u64,
    initialized_size: u64,
    lowest_vcn: u64,
    highest_vcn: u64,
    runs: Vec<NtfsRun>,
    runlist_truncated: bool,
}

#[derive(Debug, Clone)]
struct NtfsIndexEntry {
    record_number: u64,
    sequence: u16,
    key: Value,
    child_vcn: Option<u64>,
}

#[derive(Debug, Clone)]
struct NtfsRecordSummary {
    record_number: u32,
    sequence: u16,
    flags: u16,
    in_use: bool,
    directory: bool,
    base_record: u64,
    names: Vec<Value>,
    standard_info: Option<Value>,
    special_attributes: Vec<NtfsAttrSummary>,
    index_root_entries: Vec<NtfsIndexEntry>,
    index_root_truncated: bool,
}

fn read_ntfs_unsigned_le(bytes: &[u8], offset: usize, size: usize) -> Option<u64> {
    if size == 0 || size > 8 {
        return None;
    }
    let end = offset.checked_add(size)?;
    let slice = bytes.get(offset..end)?;
    let mut value = 0u64;
    for (index, byte) in slice.iter().enumerate() {
        let shift = u32::try_from(index.checked_mul(8)?).ok()?;
        if shift >= 64 {
            return None;
        }
        value |= u64::from(*byte) << shift;
    }
    Some(value)
}

fn sign_extend_ntfs_run_value(value: u64, size: usize) -> i64 {
    let bits = size.saturating_mul(8);
    if bits == 0 || bits >= 64 {
        return value as i64;
    }
    let sign_bit = 1u64 << (bits - 1);
    if value & sign_bit != 0 {
        (value | (!0u64 << bits)) as i64
    } else {
        value as i64
    }
}

fn decode_ntfs_runlist(
    mapping: &[u8],
    lowest_vcn: u64,
    total_clusters: u64,
    max_runs: usize,
) -> (Vec<NtfsRun>, bool) {
    let mut runs = Vec::new();
    let mut pos = 0usize;
    let mut current_vcn = lowest_vcn;
    let mut current_lcn = 0i64;
    let mut truncated = false;
    while let Some(header) = mapping.get(pos).copied() {
        if header == 0 {
            break;
        }
        if runs.len() >= max_runs {
            truncated = true;
            break;
        }
        pos = match pos.checked_add(1) {
            Some(next) => next,
            None => {
                truncated = true;
                break;
            }
        };
        let length_size = usize::from(header & 0x0f);
        let offset_size = usize::from(header >> 4);
        if length_size == 0 || length_size > 8 || offset_size > 8 {
            truncated = true;
            break;
        }
        let Some(length) = read_ntfs_unsigned_le(mapping, pos, length_size) else {
            truncated = true;
            break;
        };
        pos = match pos.checked_add(length_size) {
            Some(next) => next,
            None => {
                truncated = true;
                break;
            }
        };
        if length == 0 {
            truncated = true;
            break;
        }
        let lcn = if offset_size == 0 {
            None
        } else {
            let Some(raw) = read_ntfs_unsigned_le(mapping, pos, offset_size) else {
                truncated = true;
                break;
            };
            pos = match pos.checked_add(offset_size) {
                Some(next) => next,
                None => {
                    truncated = true;
                    break;
                }
            };
            let delta = sign_extend_ntfs_run_value(raw, offset_size);
            let Some(next_lcn) = current_lcn.checked_add(delta) else {
                truncated = true;
                break;
            };
            if next_lcn < 0 {
                truncated = true;
                break;
            }
            let next_lcn_u64 = next_lcn as u64;
            if total_clusters > 0 {
                let Some(end_cluster) = next_lcn_u64.checked_add(length) else {
                    truncated = true;
                    break;
                };
                if next_lcn_u64 >= total_clusters || end_cluster > total_clusters {
                    truncated = true;
                    break;
                }
            }
            current_lcn = next_lcn;
            Some(next_lcn_u64)
        };
        let Some(next_vcn) = current_vcn.checked_add(length) else {
            truncated = true;
            break;
        };
        runs.push(NtfsRun {
            vcn: current_vcn,
            length,
            lcn,
        });
        current_vcn = next_vcn;
    }
    (runs, truncated)
}

fn parse_ntfs_index_entries(
    buffer: &[u8],
    entries_start: usize,
    entries_size: usize,
    max_entries: usize,
) -> (Vec<NtfsIndexEntry>, bool) {
    let mut entries = Vec::new();
    let mut truncated = false;
    let Some(requested_end) = entries_start.checked_add(entries_size) else {
        return (entries, true);
    };
    let actual_end = requested_end.min(buffer.len());
    if requested_end > buffer.len() {
        truncated = true;
    }
    if entries_start >= actual_end {
        return (entries, truncated);
    }
    let Some(area) = buffer.get(entries_start..actual_end) else {
        return (entries, true);
    };
    let mut offset = 0usize;
    while offset.checked_add(16).is_some_and(|end| end <= area.len()) {
        if entries.len() >= max_entries {
            truncated = true;
            break;
        }
        let Some(header) = area.get(offset..offset.saturating_add(16)) else {
            truncated = true;
            break;
        };
        let file_reference = read_u64_le(header, 0).unwrap_or(0);
        let entry_len = usize::from(read_u16_le(header, 8).unwrap_or(0));
        let key_len = usize::from(read_u16_le(header, 10).unwrap_or(0));
        let flags = read_u32_le(header, 12).unwrap_or(0);
        if file_reference == 0 && key_len == 0 && flags & 0x02 != 0 && entry_len <= 16 {
            break;
        }
        if entry_len < 16 {
            truncated = true;
            break;
        }
        let Some(entry_end) = offset.checked_add(entry_len) else {
            truncated = true;
            break;
        };
        if entry_end > area.len() {
            truncated = true;
            break;
        }
        let Some(key_start) = offset.checked_add(16) else {
            truncated = true;
            break;
        };
        let Some(key_end) = key_start.checked_add(key_len) else {
            truncated = true;
            break;
        };
        if key_end > entry_end {
            truncated = true;
            break;
        }
        let child_vcn = if flags & 0x01 != 0 {
            let candidate = entry_end.checked_sub(8).filter(|value| *value >= key_end);
            match candidate.and_then(|value| read_u64_le(area, value)) {
                Some(value) => Some(value),
                None => {
                    truncated = true;
                    None
                }
            }
        } else {
            None
        };
        if key_len > 0 {
            match area.get(key_start..key_end).and_then(parse_ntfs_file_name) {
                Some(key) => {
                    entries.push(NtfsIndexEntry {
                        record_number: file_reference & 0x0000_ffff_ffff_ffff,
                        sequence: (file_reference >> 48) as u16,
                        key,
                        child_vcn,
                    });
                }
                None => {
                    truncated = true;
                }
            }
        }
        offset = entry_end;
        if flags & 0x02 != 0 {
            break;
        }
    }
    (entries, truncated)
}

fn parse_ntfs_index_root(value: &[u8]) -> (Vec<NtfsIndexEntry>, bool) {
    if value.len() < 32 {
        return (Vec::new(), true);
    }
    let index_header_offset = 16usize;
    let Ok(entries_offset) = usize::try_from(read_u32_le(value, index_header_offset).unwrap_or(0))
    else {
        return (Vec::new(), true);
    };
    let Ok(entries_size) =
        usize::try_from(read_u32_le(value, index_header_offset.saturating_add(4)).unwrap_or(0))
    else {
        return (Vec::new(), true);
    };
    if entries_offset < 16 {
        return (Vec::new(), true);
    }
    let Some(start) = index_header_offset.checked_add(entries_offset) else {
        return (Vec::new(), true);
    };
    if start > value.len() {
        return (Vec::new(), true);
    }
    parse_ntfs_index_entries(value, start, entries_size, NTFS_TRAVERSAL_MAX_INDEX_ENTRIES)
}

fn parse_ntfs_index_buffer(
    raw: &[u8],
    context: &NtfsRecordContext,
) -> Result<(Vec<NtfsIndexEntry>, bool), String> {
    if raw.get(..4) != Some(b"INDX") {
        return Err("ntfs: invalid index buffer signature".to_string());
    }
    if raw.len() < 40 {
        return Err("ntfs: index buffer is truncated".to_string());
    }
    let fixed = apply_ntfs_fixups_with_min_offset(raw, context.bytes_per_sector, 24)?;
    let header_offset = 24usize;
    let entries_offset = usize::try_from(
        read_u32_le(&fixed, header_offset)
            .ok_or_else(|| "ntfs: truncated index buffer header".to_string())?,
    )
    .map_err(|_| "ntfs: index buffer offset overflow".to_string())?;
    let entries_size = usize::try_from(
        read_u32_le(&fixed, header_offset.saturating_add(4))
            .ok_or_else(|| "ntfs: truncated index buffer header".to_string())?,
    )
    .map_err(|_| "ntfs: index buffer size overflow".to_string())?;
    if entries_offset < 16 {
        return Ok((Vec::new(), true));
    }
    let Some(start) = header_offset.checked_add(entries_offset) else {
        return Ok((Vec::new(), true));
    };
    if start > fixed.len() {
        return Ok((Vec::new(), true));
    }
    let (entries, truncated) = parse_ntfs_index_entries(
        &fixed,
        start,
        entries_size,
        NTFS_TRAVERSAL_MAX_INDEX_ENTRIES,
    );
    let requested_end = start.checked_add(entries_size);
    let truncated = truncated || requested_end.is_none_or(|end| end > fixed.len());
    Ok((entries, truncated))
}

fn ntfs_index_entry_to_json(entry: &NtfsIndexEntry) -> Value {
    let key = &entry.key;
    let name = key.get("name").and_then(Value::as_str).unwrap_or("");
    let flags = key.get("flags").and_then(Value::as_u64).unwrap_or(0);
    let directory = flags & 0x1000_0000 != 0;
    json!({
        "record_number": entry.record_number,
        "sequence": entry.sequence,
        "name": name,
        "namespace": key.get("namespace").cloned().unwrap_or(Value::Null),
        "namespace_label": key.get("namespace_label").cloned().unwrap_or(Value::Null),
        "directory": directory,
        "real_size": key.get("real_size").cloned().unwrap_or(json!(0)),
        "allocated_size": key.get("allocated_size").cloned().unwrap_or(json!(0)),
        "flags": flags,
        "created": key.get("created").cloned().unwrap_or(Value::Null),
        "modified": key.get("modified").cloned().unwrap_or(Value::Null),
        "accessed": key.get("accessed").cloned().unwrap_or(Value::Null),
        "child_vcn": entry.child_vcn,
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
    let context = NtfsRecordContext {
        bytes_per_sector: layout.bytes_per_sector,
        cluster_size: layout.cluster_size,
        total_clusters: layout.total_sectors / u64::from(layout.sectors_per_cluster.max(1)),
    };
    let mut records = Vec::new();
    let mut summaries = Vec::new();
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
        let (record, summary) = parse_ntfs_record(raw, index, &context)?;
        records.push(record);
        summaries.push(summary);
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
    let traversal = traverse_ntfs(bytes, &layout, &context, &summaries);
    let traversal_truncated = traversal
        .get("truncated")
        .and_then(Value::as_bool)
        .unwrap_or(true);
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
        "traversal": traversal,
        "truncated": truncated || traversal_truncated,
    }))
}

fn parse_ntfs_record(
    raw: &[u8],
    record_index: usize,
    context: &NtfsRecordContext,
) -> Result<(Value, NtfsRecordSummary), String> {
    let bytes_per_sector = context.bytes_per_sector;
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
    let mut special_attributes: Vec<NtfsAttrSummary> = Vec::new();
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
            &mut special_attributes,
            context,
        )?;
        offset = attr_end;
    }

    let directory = flags & 0x0002 != 0;
    let in_use = flags & 0x0001 != 0;
    let mut index_root_entries = Vec::new();
    let mut index_root_truncated = false;
    let mut has_index_root = false;
    if let Some(index_root) = special_attributes
        .iter()
        .find(|attr| attr.attr_type == 0x90 && !attr.non_resident && attr.name.is_none())
    {
        has_index_root = true;
        if let Some(value) = index_root.resident_value.as_deref() {
            let (entries, truncated) = parse_ntfs_index_root(value);
            index_root_entries = entries;
            index_root_truncated = truncated;
        } else {
            index_root_truncated = true;
        }
    }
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
    if let Some(standard) = standard_info.as_ref() {
        record.insert("standard_information".to_string(), standard.clone());
    }
    if !file_names.is_empty() {
        record.insert("file_names".to_string(), Value::Array(file_names.clone()));
    }
    if !data_streams.is_empty() {
        record.insert("data_streams".to_string(), Value::Array(data_streams));
    }
    if has_index_root {
        let entries: Vec<Value> = index_root_entries
            .iter()
            .map(ntfs_index_entry_to_json)
            .collect();
        record.insert(
            "index_root".to_string(),
            json!({
                "entries": entries,
                "entry_count": entries.len(),
                "truncated": index_root_truncated,
            }),
        );
    }
    record.insert("attributes".to_string(), Value::Array(attributes));
    let summary = NtfsRecordSummary {
        record_number,
        sequence,
        flags,
        in_use,
        directory,
        base_record,
        names: file_names,
        standard_info,
        special_attributes,
        index_root_entries,
        index_root_truncated,
    };
    Ok((Value::Object(record), summary))
}

fn apply_ntfs_fixups(raw: &[u8], bytes_per_sector: u16) -> Result<Vec<u8>, String> {
    apply_ntfs_fixups_with_min_offset(raw, bytes_per_sector, 42)
}

fn apply_ntfs_fixups_with_min_offset(
    raw: &[u8],
    bytes_per_sector: u16,
    min_usa_offset: usize,
) -> Result<Vec<u8>, String> {
    let usa_offset = usize::from(
        read_u16_le(raw, 4).ok_or_else(|| "ntfs: truncated update sequence offset".to_string())?,
    );
    let usa_count = usize::from(
        read_u16_le(raw, 6).ok_or_else(|| "ntfs: truncated update sequence count".to_string())?,
    );
    if usa_count < 2 || usa_offset < min_usa_offset {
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

#[allow(clippy::too_many_arguments)]
fn parse_ntfs_attribute(
    attr_type: u32,
    attr: &[u8],
    attributes: &mut Vec<Value>,
    standard_info: &mut Option<Value>,
    file_names: &mut Vec<Value>,
    data_streams: &mut Vec<Value>,
    special_attributes: &mut Vec<NtfsAttrSummary>,
    context: &NtfsRecordContext,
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
    let special_attr = matches!(attr_type, 0x20 | 0x80 | 0x90 | 0xa0);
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
        let mapping = attr.get(mapping_offset..).unwrap_or(&[]);
        let (runs, runlist_truncated) = decode_ntfs_runlist(
            mapping,
            lowest_vcn,
            context.total_clusters,
            NTFS_TRAVERSAL_MAX_RUNS,
        );
        let sparse = runs.iter().any(|run| run.lcn.is_none());
        let run_count = runs.len();
        let runs_json: Vec<Value> = runs
            .iter()
            .map(|run| run.to_json(context.cluster_size))
            .collect();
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
            "run_count": run_count,
            "sparse": sparse,
            "runlist_truncated": runlist_truncated,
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
                "runs": runs_json,
                "run_count": run_count,
                "sparse": sparse,
                "runlist_truncated": runlist_truncated,
            }));
        }
        if special_attr {
            special_attributes.push(NtfsAttrSummary {
                attr_type,
                name,
                non_resident: true,
                resident_value: None,
                real_size,
                allocated_size,
                initialized_size,
                lowest_vcn,
                highest_vcn,
                runs,
                runlist_truncated,
            });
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
    if special_attr {
        special_attributes.push(NtfsAttrSummary {
            attr_type,
            name: name.clone(),
            non_resident: false,
            resident_value: Some(value_bytes.to_vec()),
            real_size,
            allocated_size,
            initialized_size,
            lowest_vcn: 0,
            highest_vcn: 0,
            runs: Vec::new(),
            runlist_truncated: false,
        });
    }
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

#[derive(Debug, Clone, Default)]
struct NtfsPayloadInfo {
    source: &'static str,
    stream: Option<Value>,
}

#[derive(Debug, Clone)]
struct NtfsDirChild {
    record_number: u64,
    name: String,
    key: Option<Value>,
}

#[derive(Debug, Clone)]
struct NtfsAttrListRef {
    attr_type: u32,
    name_length: u8,
    record_number: u64,
}

struct NtfsTraversalState<'a> {
    image: &'a [u8],
    layout: &'a NtfsBootLayout,
    context: &'a NtfsRecordContext,
    summaries: BTreeMap<u64, NtfsRecordSummary>,
    mft_children: BTreeMap<u64, Vec<NtfsDirChild>>,
    extension_cache: BTreeMap<u64, Option<NtfsRecordSummary>>,
    entries: Vec<(String, Value)>,
    file_count: u64,
    directory_count: u64,
    total_hashed: u64,
    truncated: bool,
    cycles: u64,
    unsafe_entries: u64,
    depth_limit_hits: u64,
    orphans: u64,
    max_depth_reached: usize,
    visited_directories: BTreeSet<u64>,
    visited_records: BTreeSet<u64>,
    index_nodes_read: u64,
    index_cycles: u64,
    index_entries_seen: u64,
}

fn ntfs_run_bounds(run: &NtfsRun, cluster_size: u64) -> Option<(u64, u64)> {
    let start = run.vcn.checked_mul(cluster_size)?;
    let len = run.length.checked_mul(cluster_size)?;
    let end = start.checked_add(len)?;
    Some((start, end))
}

fn ntfs_read_runs_range(
    image: &[u8],
    runs: &[NtfsRun],
    cluster_size: u64,
    offset: u64,
    len: usize,
) -> Option<Vec<u8>> {
    if len == 0 {
        return Some(Vec::new());
    }
    let len_u64 = u64::try_from(len).ok()?;
    let end = offset.checked_add(len_u64)?;
    let mut output = Vec::with_capacity(len);
    let mut position = offset;
    while position < end {
        let run = runs.iter().find(|run| {
            ntfs_run_bounds(run, cluster_size)
                .is_some_and(|(start, run_end)| position >= start && position < run_end)
        })?;
        let (run_start, run_end) = ntfs_run_bounds(run, cluster_size)?;
        let chunk_end = end.min(run_end);
        let chunk_len = usize::try_from(chunk_end.checked_sub(position)?).ok()?;
        if output.len().checked_add(chunk_len)? > len {
            return None;
        }
        match run.lcn {
            Some(lcn) => {
                let within = position.checked_sub(run_start)?;
                let physical_start = lcn.checked_mul(cluster_size)?.checked_add(within)?;
                let physical_end = physical_start.checked_add(u64::try_from(chunk_len).ok()?)?;
                let start_index = usize::try_from(physical_start).ok()?;
                let end_index = usize::try_from(physical_end).ok()?;
                let slice = image.get(start_index..end_index)?;
                output.extend_from_slice(slice);
            }
            None => {
                let new_len = output.len().checked_add(chunk_len)?;
                output.resize(new_len, 0);
            }
        }
        position = chunk_end;
    }
    Some(output)
}

fn ntfs_read_runs_stream_bytes(
    image: &[u8],
    runs: &[NtfsRun],
    cluster_size: u64,
    size: u64,
    max_bytes: u64,
) -> (Vec<u8>, bool) {
    let capped = size.min(max_bytes);
    let truncated = size > max_bytes;
    let Ok(len) = usize::try_from(capped) else {
        return (Vec::new(), true);
    };
    match ntfs_read_runs_range(image, runs, cluster_size, 0, len) {
        Some(bytes) if bytes.len() == len => (bytes, truncated),
        Some(bytes) => (bytes, true),
        None => (Vec::new(), true),
    }
}

fn ntfs_hash_nonresident_runs(
    image: &[u8],
    runs: &[NtfsRun],
    cluster_size: u64,
    declared_size: u64,
    initialized_size: u64,
    limit: u64,
) -> (PayloadResult, bool, bool) {
    let mut acc = PayloadAccumulator::new(limit);
    if declared_size == 0 {
        return (acc.finish(0, true), false, false);
    }
    let mut sorted: Vec<&NtfsRun> = runs.iter().collect();
    sorted.sort_by_key(|run| run.vcn);
    let mut position = 0u64;
    let mut truncated = false;
    let mut had_sparse = false;
    for run in sorted {
        if position >= declared_size {
            break;
        }
        if acc.remaining() == 0 {
            truncated = true;
            break;
        }
        let Some((run_start, run_end)) = ntfs_run_bounds(run, cluster_size) else {
            truncated = true;
            break;
        };
        if run_end <= position {
            continue;
        }
        if run_start > position {
            truncated = true;
            break;
        }
        let remaining = acc.remaining();
        let take_end = run_end
            .min(declared_size)
            .min(position.saturating_add(remaining));
        if take_end <= position {
            truncated = true;
            break;
        }
        let total_take = take_end.saturating_sub(position);
        let initialized_take = if position < initialized_size {
            total_take.min(initialized_size.saturating_sub(position))
        } else {
            0
        };
        if initialized_take > 0 {
            match run.lcn {
                Some(lcn) => {
                    let Some(run_physical) = lcn.checked_mul(cluster_size) else {
                        truncated = true;
                        break;
                    };
                    let Some(within_run) = position.checked_sub(run_start) else {
                        truncated = true;
                        break;
                    };
                    let Some(physical_start) = run_physical.checked_add(within_run) else {
                        truncated = true;
                        break;
                    };
                    let Some(physical_end) = physical_start.checked_add(initialized_take) else {
                        truncated = true;
                        break;
                    };
                    let (Ok(start_index), Ok(end_index)) = (
                        usize::try_from(physical_start),
                        usize::try_from(physical_end),
                    ) else {
                        truncated = true;
                        break;
                    };
                    let Some(slice) = image.get(start_index..end_index) else {
                        truncated = true;
                        break;
                    };
                    acc.update(slice);
                }
                None => {
                    had_sparse = true;
                    acc.update_zeros(initialized_take);
                }
            }
            position = position.saturating_add(initialized_take);
        }
        let uninit_take = total_take.saturating_sub(initialized_take);
        if uninit_take > 0 {
            if run.lcn.is_none() {
                had_sparse = true;
            }
            acc.update_zeros(uninit_take);
            position = position.saturating_add(uninit_take);
        }
        if acc.remaining() == 0 && position < declared_size {
            truncated = true;
            break;
        }
    }
    if position < declared_size {
        truncated = true;
    }
    let complete = !truncated && position == declared_size && acc.hashed_bytes == declared_size;
    let mut result = acc.finish(declared_size, complete);
    result.truncated = !complete;
    (result, !complete, had_sparse)
}

fn parse_ntfs_attribute_list(value: &[u8]) -> (Vec<NtfsAttrListRef>, bool) {
    let mut refs = Vec::new();
    let mut truncated = false;
    let mut offset = 0usize;
    const MAX_REFS: usize = 256;
    while offset.checked_add(26).is_some_and(|end| end <= value.len()) {
        if refs.len() >= MAX_REFS {
            truncated = true;
            break;
        }
        let Some(header) = value.get(offset..offset.saturating_add(26)) else {
            truncated = true;
            break;
        };
        let attr_type = read_u32_le(header, 0).unwrap_or(0);
        if attr_type == 0xffff_ffff {
            break;
        }
        let entry_len = usize::from(read_u16_le(header, 4).unwrap_or(0));
        if entry_len < 26 {
            truncated = true;
            break;
        }
        let Some(entry_end) = offset.checked_add(entry_len) else {
            truncated = true;
            break;
        };
        if entry_end > value.len() {
            truncated = true;
            break;
        }
        let name_length = header.get(6).copied().unwrap_or(0);
        let file_reference = read_u64_le(header, 16).unwrap_or(0);
        refs.push(NtfsAttrListRef {
            attr_type,
            name_length,
            record_number: file_reference & 0x0000_ffff_ffff_ffff,
        });
        offset = entry_end;
    }
    (refs, truncated)
}

fn ntfs_collect_extension_attributes(
    image: &[u8],
    layout: &NtfsBootLayout,
    context: &NtfsRecordContext,
    base: &NtfsRecordSummary,
    cache: &mut BTreeMap<u64, Option<NtfsRecordSummary>>,
) -> (Vec<NtfsAttrSummary>, bool, u64) {
    let mut attributes = Vec::new();
    let mut truncated = false;
    let mut cycles = 0u64;
    let Some(attr_list) = base
        .special_attributes
        .iter()
        .find(|attr| attr.attr_type == 0x20)
    else {
        return (attributes, truncated, cycles);
    };
    let (list_bytes, list_truncated) = if attr_list.non_resident {
        let (bytes, truncated) = ntfs_read_runs_stream_bytes(
            image,
            &attr_list.runs,
            context.cluster_size,
            attr_list.real_size,
            NTFS_TRAVERSAL_MAX_ATTRIBUTE_LIST_BYTES,
        );
        (bytes, truncated || attr_list.runlist_truncated)
    } else {
        (
            attr_list.resident_value.clone().unwrap_or_default(),
            attr_list.runlist_truncated,
        )
    };
    if list_truncated {
        truncated = true;
    }
    let (refs, parse_truncated) = parse_ntfs_attribute_list(&list_bytes);
    if parse_truncated {
        truncated = true;
    }
    let mut wanted = BTreeSet::new();
    for reference in refs {
        let wanted_type = (reference.attr_type == 0x80 && reference.name_length == 0)
            || reference.attr_type == 0xa0;
        if wanted_type {
            wanted.insert(reference.record_number);
        }
    }
    if wanted.len() > NTFS_TRAVERSAL_MAX_ATTRIBUTE_LIST_REFERENCED_RECORDS {
        truncated = true;
    }
    for record_number in wanted
        .into_iter()
        .take(NTFS_TRAVERSAL_MAX_ATTRIBUTE_LIST_REFERENCED_RECORDS)
    {
        if record_number == u64::from(base.record_number) {
            cycles = cycles.saturating_add(1);
            truncated = true;
            continue;
        }
        let loaded = if let Some(cached) = cache.get(&record_number) {
            cached.clone()
        } else {
            let record_size = usize::try_from(layout.file_record_size).ok();
            let mft_offset = usize::try_from(layout.mft_offset).ok();
            let index = usize::try_from(record_number).ok();
            let loaded = match (record_size, mft_offset, index) {
                (Some(record_size), Some(mft_offset), Some(index)) => mft_offset
                    .checked_add(index.checked_mul(record_size).unwrap_or(0))
                    .and_then(|offset| image.get(offset..offset.checked_add(record_size)?))
                    .filter(|raw| raw.get(..4) == Some(b"FILE"))
                    .and_then(|raw| {
                        parse_ntfs_record(raw, index, context)
                            .ok()
                            .map(|(_, summary)| summary)
                    }),
                _ => None,
            };
            if loaded.is_none() {
                truncated = true;
            }
            cache.insert(record_number, loaded.clone());
            loaded
        };
        let Some(extension) = loaded else {
            continue;
        };
        let base_number = extension.base_record & 0x0000_ffff_ffff_ffff;
        if extension.base_record != 0 && base_number != u64::from(base.record_number) {
            truncated = true;
            continue;
        }
        for attr in extension.special_attributes {
            let take = (attr.attr_type == 0x80 && attr.name.is_none())
                || (attr.attr_type == 0xa0 && attr.name.is_none());
            if take {
                attributes.push(attr);
            }
        }
    }
    (attributes, truncated, cycles)
}

fn ntfs_collect_directory_index(
    summary: &NtfsRecordSummary,
    image: &[u8],
    layout: &NtfsBootLayout,
    context: &NtfsRecordContext,
) -> (Vec<NtfsIndexEntry>, bool, u64, usize) {
    let mut entries = summary.index_root_entries.clone();
    let mut truncated = summary.index_root_truncated;
    let mut cycles = 0u64;
    let mut nodes_read = 0usize;
    let mut pending = BTreeSet::new();
    for entry in &summary.index_root_entries {
        if let Some(child_vcn) = entry.child_vcn {
            pending.insert((0usize, child_vcn));
        }
    }
    if pending.is_empty() {
        return (entries, truncated, cycles, nodes_read);
    }
    let Some(allocation) = summary.special_attributes.iter().find(|attr| {
        attr.attr_type == 0xa0
            && attr.non_resident
            && attr
                .name
                .as_deref()
                .is_none_or(|name| name.eq_ignore_ascii_case("$I30"))
    }) else {
        truncated = true;
        return (entries, truncated, cycles, nodes_read);
    };
    if allocation.runlist_truncated {
        truncated = true;
    }
    let Ok(index_buffer_size) = usize::try_from(layout.index_buffer_size) else {
        truncated = true;
        return (entries, truncated, cycles, nodes_read);
    };
    let mut visited_nodes = BTreeSet::new();
    while let Some((depth, vcn)) = pending.pop_first() {
        if nodes_read >= NTFS_TRAVERSAL_MAX_INDEX_NODES {
            truncated = true;
            break;
        }
        if depth > NTFS_TRAVERSAL_MAX_INDEX_DEPTH {
            truncated = true;
            continue;
        }
        if !visited_nodes.insert(vcn) {
            cycles = cycles.saturating_add(1);
            truncated = true;
            continue;
        }
        let Some(offset) = vcn.checked_mul(context.cluster_size) else {
            truncated = true;
            continue;
        };
        let Some(raw) = ntfs_read_runs_range(
            image,
            &allocation.runs,
            context.cluster_size,
            offset,
            index_buffer_size,
        ) else {
            truncated = true;
            continue;
        };
        nodes_read = nodes_read.saturating_add(1);
        let (buffer_entries, buffer_truncated) = match parse_ntfs_index_buffer(&raw, context) {
            Ok(result) => result,
            Err(_) => {
                truncated = true;
                break;
            }
        };
        if buffer_truncated {
            truncated = true;
        }
        for entry in buffer_entries {
            if entries.len() >= NTFS_TRAVERSAL_MAX_INDEX_ENTRIES {
                truncated = true;
                break;
            }
            if let Some(child_vcn) = entry.child_vcn {
                if depth >= NTFS_TRAVERSAL_MAX_INDEX_DEPTH {
                    truncated = true;
                } else {
                    pending.insert((depth.saturating_add(1), child_vcn));
                    if pending.len() > NTFS_TRAVERSAL_MAX_INDEX_NODES.saturating_mul(2) {
                        truncated = true;
                    }
                }
            }
            entries.push(entry);
        }
        if entries.len() >= NTFS_TRAVERSAL_MAX_INDEX_ENTRIES {
            truncated = true;
            break;
        }
    }
    (entries, truncated, cycles, nodes_read)
}

fn ntfs_standard_attributes(info: Option<&Value>) -> Vec<Value> {
    let mut attributes = Vec::new();
    if let Some(info) = info {
        for (key, label) in [
            ("read_only", "read-only"),
            ("hidden", "hidden"),
            ("system", "system"),
            ("archive", "archive"),
            ("sparse", "sparse"),
            ("reparse_point", "reparse-point"),
            ("compressed", "compressed"),
            ("encrypted", "encrypted"),
        ] {
            if info.get(key).and_then(Value::as_bool).unwrap_or(false) {
                attributes.push(Value::String(label.to_string()));
            }
        }
    }
    attributes
}

fn ntfs_compute_file_payload(
    state: &mut NtfsTraversalState<'_>,
    summary: &NtfsRecordSummary,
    fallback_size: u64,
) -> (PayloadResult, NtfsPayloadInfo) {
    let (extension_attrs, extension_truncated, extension_cycles) =
        ntfs_collect_extension_attributes(
            state.image,
            state.layout,
            state.context,
            summary,
            &mut state.extension_cache,
        );
    if extension_truncated {
        state.truncated = true;
    }
    if extension_cycles > 0 {
        state.cycles = state.cycles.saturating_add(extension_cycles);
        state.truncated = true;
    }
    let mut data_attrs: Vec<NtfsAttrSummary> = summary
        .special_attributes
        .iter()
        .filter(|attr| attr.attr_type == 0x80 && attr.name.is_none())
        .cloned()
        .collect();
    for attr in extension_attrs {
        if attr.attr_type == 0x80 && attr.name.is_none() {
            data_attrs.push(attr);
        }
    }
    data_attrs.sort_by_key(|attr| (attr.lowest_vcn, attr.real_size));
    let remaining_total = FS_TRAVERSAL_MAX_PAYLOAD_BYTES_TOTAL.saturating_sub(state.total_hashed);
    let limit = payload_limit(remaining_total);
    let resident = data_attrs.iter().find(|attr| !attr.non_resident).cloned();
    let result_and_info = if let Some(attr) = resident {
        let declared_size = attr.real_size;
        let value = attr.resident_value.as_deref().unwrap_or(&[]);
        let mut acc = PayloadAccumulator::new(limit);
        let declared_len = usize::try_from(declared_size).unwrap_or(usize::MAX);
        let usable = value.get(..declared_len.min(value.len())).unwrap_or(&[]);
        acc.update(usable);
        let complete = acc.hashed_bytes == declared_size;
        let mut result = acc.finish(declared_size, complete);
        result.truncated = !complete;
        let stream = json!({
            "resident": true,
            "size": declared_size,
            "attributes_from_list": data_attrs.len() > summary.special_attributes.iter().filter(|attr| attr.attr_type == 0x80).count(),
        });
        (
            result,
            NtfsPayloadInfo {
                source: "resident",
                stream: Some(stream),
            },
        )
    } else if !data_attrs.is_empty() {
        let runlist_truncated = data_attrs.iter().any(|attr| attr.runlist_truncated);
        if runlist_truncated {
            state.truncated = true;
        }
        let mut runs = Vec::new();
        let mut expected_vcn = 0u64;
        for attr in &data_attrs {
            if attr.lowest_vcn > expected_vcn {
                state.truncated = true;
            }
            for run in &attr.runs {
                runs.push(run.clone());
            }
            let next = attr.highest_vcn.saturating_add(1);
            expected_vcn = expected_vcn.max(attr.lowest_vcn).max(next);
        }
        runs.sort_by_key(|run| run.vcn);
        let declared_size = data_attrs
            .iter()
            .map(|attr| attr.real_size)
            .max()
            .unwrap_or(0);
        let declared_size = if declared_size == 0 {
            fallback_size
        } else {
            declared_size
        };
        let initialized_size = data_attrs
            .iter()
            .map(|attr| attr.initialized_size)
            .max()
            .unwrap_or(0)
            .min(declared_size);
        let (result, truncated, had_sparse) = ntfs_hash_nonresident_runs(
            state.image,
            &runs,
            state.context.cluster_size,
            declared_size,
            initialized_size,
            limit,
        );
        if truncated {
            state.truncated = true;
        }
        let runs_json: Vec<Value> = runs
            .iter()
            .map(|run| run.to_json(state.context.cluster_size))
            .collect();
        let stream = json!({
            "resident": false,
            "size": declared_size,
            "allocated_size": data_attrs.iter().map(|attr| attr.allocated_size).max().unwrap_or(0),
            "initialized_size": initialized_size,
            "run_count": runs.len(),
            "runs": runs_json,
            "sparse": had_sparse,
            "runlist_truncated": runlist_truncated,
            "attribute_list_segments": if data_attrs.len() > 1 { data_attrs.len() } else { 0 },
        });
        (
            result,
            NtfsPayloadInfo {
                source: if had_sparse {
                    "non-resident-sparse"
                } else {
                    "non-resident"
                },
                stream: Some(stream),
            },
        )
    } else {
        let declared_size = fallback_size;
        let complete = declared_size == 0;
        let result = PayloadAccumulator::new(0).finish(declared_size, complete);
        if !complete {
            state.truncated = true;
        }
        (
            result,
            NtfsPayloadInfo {
                source: "none",
                stream: None,
            },
        )
    };
    let (result, info) = result_and_info;
    state.total_hashed = state.total_hashed.saturating_add(result.hashed_bytes);
    if !result.complete {
        state.truncated = true;
    }
    (result, info)
}

fn ntfs_process_child(
    state: &mut NtfsTraversalState<'_>,
    child: &NtfsDirChild,
    parent_path: &str,
    depth: usize,
) {
    if state.entries.len() >= FS_TRAVERSAL_MAX_ENTRIES {
        state.truncated = true;
        return;
    }
    let summary = state.summaries.get(&child.record_number).cloned();
    if let Some(summary) = summary.as_ref()
        && !summary.in_use
    {
        return;
    }
    let name = child.name.clone();
    if is_dot_component(&name) {
        return;
    }
    let Some(path) = join_relative_path(parent_path, &name) else {
        state.unsafe_entries = state.unsafe_entries.saturating_add(1);
        return;
    };
    state.max_depth_reached = state.max_depth_reached.max(depth);
    let key = child.key.as_ref();
    let directory = summary
        .as_ref()
        .map(|summary| summary.directory)
        .or_else(|| {
            key.map(|value| {
                value.get("flags").and_then(Value::as_u64).unwrap_or(0) & 0x1000_0000 != 0
            })
        })
        .unwrap_or(false);
    let best_key = summary
        .as_ref()
        .and_then(|summary| choose_ntfs_name(&summary.names))
        .or_else(|| key.cloned());
    let declared_size = best_key
        .as_ref()
        .and_then(|value| value.get("real_size"))
        .and_then(Value::as_u64)
        .unwrap_or(0);

    let mut out = Map::new();
    out.insert("path".to_string(), Value::String(path.clone()));
    out.insert("name".to_string(), Value::String(name));
    out.insert(
        "kind".to_string(),
        Value::String(if directory { "directory" } else { "file" }.to_string()),
    );
    out.insert("directory".to_string(), Value::Bool(directory));
    out.insert("record_number".to_string(), json!(child.record_number));
    if let Some(summary) = summary.as_ref() {
        out.insert("sequence".to_string(), json!(summary.sequence));
        out.insert("in_use".to_string(), Value::Bool(summary.in_use));
        out.insert("record_flags".to_string(), json!(summary.flags));
    }
    if let Some(key) = best_key.as_ref() {
        for field in ["namespace", "namespace_label", "parent_record"] {
            if let Some(value) = key.get(field) {
                out.insert(field.to_string(), value.clone());
            }
        }
        if let Some(value) = key.get("flags") {
            out.insert("file_name_flags".to_string(), value.clone());
        }
    }
    if let Some(info) = summary
        .as_ref()
        .and_then(|summary| summary.standard_info.as_ref())
    {
        for field in ["created", "modified", "mft_modified", "accessed"] {
            if let Some(value) = info.get(field) {
                out.insert(field.to_string(), value.clone());
            }
        }
        if let Some(flags) = info.get("flags") {
            out.insert("standard_flags".to_string(), flags.clone());
        }
    } else if let Some(key) = best_key.as_ref() {
        for field in ["created", "modified", "accessed"] {
            if let Some(value) = key.get(field).filter(|value| value.is_string()) {
                out.insert(field.to_string(), value.clone());
            }
        }
    }
    out.insert(
        "attributes".to_string(),
        Value::Array(ntfs_standard_attributes(
            summary
                .as_ref()
                .and_then(|summary| summary.standard_info.as_ref()),
        )),
    );
    out.insert("size".to_string(), json!(declared_size));
    if let Some(summary) = summary.as_ref() {
        state.visited_records.insert(child.record_number);
        if directory {
            state.directory_count = state.directory_count.saturating_add(1);
            state.entries.push((path.clone(), Value::Object(out)));
            if depth >= FS_TRAVERSAL_MAX_DEPTH {
                state.depth_limit_hits = state.depth_limit_hits.saturating_add(1);
                state.truncated = true;
                return;
            }
            if !state.visited_directories.insert(child.record_number) {
                state.cycles = state.cycles.saturating_add(1);
                state.truncated = true;
                return;
            }
            ntfs_process_directory(
                state,
                Some(child.record_number),
                &path,
                depth.saturating_add(1),
            );
        } else {
            let (payload, info) = ntfs_compute_file_payload(state, summary, declared_size);
            out.insert("size".to_string(), json!(payload.declared_size));
            payload.insert_into(&mut out);
            out.insert(
                "payload_source".to_string(),
                Value::String(info.source.to_string()),
            );
            if let Some(stream) = info.stream {
                out.insert("data_stream".to_string(), stream);
            }
            state.file_count = state.file_count.saturating_add(1);
            state.entries.push((path, Value::Object(out)));
        }
    } else if directory {
        state.directory_count = state.directory_count.saturating_add(1);
        state.entries.push((path, Value::Object(out)));
        state.truncated = true;
    } else {
        let complete = declared_size == 0;
        let result = PayloadAccumulator::new(0).finish(declared_size, complete);
        result.insert_into(&mut out);
        out.insert(
            "payload_source".to_string(),
            Value::String("unavailable".to_string()),
        );
        if !complete {
            state.truncated = true;
        }
        state.file_count = state.file_count.saturating_add(1);
        state.entries.push((path, Value::Object(out)));
    }
}

fn ntfs_process_directory(
    state: &mut NtfsTraversalState<'_>,
    dir_record: Option<u64>,
    parent_path: &str,
    depth: usize,
) {
    if state.entries.len() >= FS_TRAVERSAL_MAX_ENTRIES {
        state.truncated = true;
        return;
    }
    let summary = dir_record.and_then(|record| state.summaries.get(&record).cloned());
    let mut index_children = Vec::new();
    let mut index_records = BTreeSet::new();
    if let Some(summary) = summary.as_ref()
        && summary.directory
    {
        let has_index_info = summary
            .special_attributes
            .iter()
            .any(|attr| attr.attr_type == 0x90 || attr.attr_type == 0xa0);
        if has_index_info {
            let (entries, index_truncated, index_cycles, nodes_read) =
                ntfs_collect_directory_index(summary, state.image, state.layout, state.context);
            state.index_nodes_read = state
                .index_nodes_read
                .saturating_add(u64::try_from(nodes_read).unwrap_or(0));
            state.index_entries_seen = state
                .index_entries_seen
                .saturating_add(u64::try_from(entries.len()).unwrap_or(0));
            state.index_cycles = state.index_cycles.saturating_add(index_cycles);
            if index_cycles > 0 {
                state.cycles = state.cycles.saturating_add(index_cycles);
            }
            if index_truncated {
                state.truncated = true;
            }
            let mut seen = BTreeSet::new();
            for entry in entries {
                let Some(name) = entry
                    .key
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                else {
                    continue;
                };
                if name.is_empty() {
                    continue;
                }
                if seen.insert((entry.record_number, name.clone())) {
                    index_records.insert(entry.record_number);
                    index_children.push(NtfsDirChild {
                        record_number: entry.record_number,
                        name,
                        key: Some(entry.key),
                    });
                }
            }
        }
    }
    let mut children = index_children;
    let mft_children = dir_record
        .and_then(|record| state.mft_children.get(&record).cloned())
        .unwrap_or_default();
    for child in mft_children {
        if index_records.contains(&child.record_number) {
            continue;
        }
        if children.iter().any(|existing| {
            existing.record_number == child.record_number && existing.name == child.name
        }) {
            continue;
        }
        children.push(child);
    }
    children.sort_by(|left, right| {
        left.name
            .cmp(&right.name)
            .then(left.record_number.cmp(&right.record_number))
    });
    for child in children {
        if state.entries.len() >= FS_TRAVERSAL_MAX_ENTRIES {
            state.truncated = true;
            break;
        }
        ntfs_process_child(state, &child, parent_path, depth);
    }
}

fn traverse_ntfs(
    image: &[u8],
    layout: &NtfsBootLayout,
    context: &NtfsRecordContext,
    summaries: &[NtfsRecordSummary],
) -> Value {
    let mut summary_map: BTreeMap<u64, NtfsRecordSummary> = BTreeMap::new();
    for summary in summaries {
        if summary.base_record == 0 {
            summary_map.insert(u64::from(summary.record_number), summary.clone());
        }
    }
    let mut mft_children: BTreeMap<u64, Vec<NtfsDirChild>> = BTreeMap::new();
    for summary in summary_map.values() {
        if !summary.in_use {
            continue;
        }
        let Some(best) = choose_ntfs_name(&summary.names) else {
            continue;
        };
        let Some(name) = best
            .get("name")
            .and_then(Value::as_str)
            .filter(|name| !name.is_empty())
            .map(str::to_string)
        else {
            continue;
        };
        let parent = best
            .get("parent_record")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let record_number = u64::from(summary.record_number);
        if record_number == 5 && parent == 5 {
            continue;
        }
        mft_children.entry(parent).or_default().push(NtfsDirChild {
            record_number,
            name,
            key: Some(best),
        });
    }
    let mut state = NtfsTraversalState {
        image,
        layout,
        context,
        summaries: summary_map,
        mft_children,
        extension_cache: BTreeMap::new(),
        entries: Vec::new(),
        file_count: 0,
        directory_count: 0,
        total_hashed: 0,
        truncated: false,
        cycles: 0,
        unsafe_entries: 0,
        depth_limit_hits: 0,
        orphans: 0,
        max_depth_reached: 0,
        visited_directories: BTreeSet::new(),
        visited_records: BTreeSet::new(),
        index_nodes_read: 0,
        index_cycles: 0,
        index_entries_seen: 0,
    };
    ntfs_process_directory(&mut state, Some(5), "", 0);

    let record_ids: Vec<u64> = state.summaries.keys().copied().collect();
    for record_number in record_ids {
        if record_number == 5 || state.visited_records.contains(&record_number) {
            continue;
        }
        let Some(summary) = state.summaries.get(&record_number).cloned() else {
            continue;
        };
        if !summary.in_use || summary.base_record != 0 {
            continue;
        }
        let Some(best) = choose_ntfs_name(&summary.names) else {
            continue;
        };
        let Some(name) = best
            .get("name")
            .and_then(Value::as_str)
            .filter(|name| !name.is_empty())
            .map(str::to_string)
        else {
            continue;
        };
        let parent = best
            .get("parent_record")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let mut seen = BTreeSet::new();
        let mut current = parent;
        let mut cycle = false;
        let mut steps = 0usize;
        while current != 5 {
            if current == record_number || !seen.insert(current) {
                cycle = true;
                break;
            }
            let Some(parent_summary) = state.summaries.get(&current) else {
                break;
            };
            current = choose_ntfs_name(&parent_summary.names)
                .and_then(|value| value.get("parent_record").and_then(Value::as_u64))
                .unwrap_or(0);
            steps = steps.saturating_add(1);
            if steps > 64 {
                cycle = true;
                break;
            }
        }
        if cycle {
            state.cycles = state.cycles.saturating_add(1);
            state.truncated = true;
            continue;
        }
        state.orphans = state.orphans.saturating_add(1);
        state.truncated = true;
        let child = NtfsDirChild {
            record_number,
            name,
            key: Some(best),
        };
        ntfs_process_child(&mut state, &child, "", 0);
    }

    state.entries.sort_by(|left, right| left.0.cmp(&right.0));
    let traversal_entries: Vec<Value> = state.entries.into_iter().map(|(_, value)| value).collect();
    json!({
        "entries": traversal_entries,
        "entry_count": traversal_entries.len(),
        "file_count": state.file_count,
        "directory_count": state.directory_count,
        "payload_bytes_hashed": state.total_hashed,
        "truncated": state.truncated,
        "cycles": state.cycles,
        "unsafe_entries": state.unsafe_entries,
        "depth_limit_hits": state.depth_limit_hits,
        "orphans": state.orphans,
        "max_depth_reached": state.max_depth_reached,
        "index_nodes_read": state.index_nodes_read,
        "index_entries_seen": state.index_entries_seen,
        "index_cycles": state.index_cycles,
        "root_record": 5,
        "limits": traversal_limits_json(json!({
            "max_index_nodes": NTFS_TRAVERSAL_MAX_INDEX_NODES,
            "max_index_depth": NTFS_TRAVERSAL_MAX_INDEX_DEPTH,
            "max_index_entries": NTFS_TRAVERSAL_MAX_INDEX_ENTRIES,
            "max_attribute_list_records": NTFS_TRAVERSAL_MAX_ATTRIBUTE_LIST_REFERENCED_RECORDS,
            "max_attribute_list_bytes": NTFS_TRAVERSAL_MAX_ATTRIBUTE_LIST_BYTES,
            "max_runs": NTFS_TRAVERSAL_MAX_RUNS,
        })),
    })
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

type HfsOverflowMap = BTreeMap<(u8, u32, u32), Vec<(u32, u32)>>;
type HfsDecmpfsMap = BTreeMap<u32, HfsDecmpfsInfo>;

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

fn decode_utf16be(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_be_bytes(*pair))
        .take_while(|unit| *unit != 0)
        .collect();
    char::decode_utf16(units)
        .map(|result| result.unwrap_or('\u{fffd}'))
        .collect()
}

#[derive(Debug, Clone, Copy)]
struct HfsBtreeInfo {
    node_size: usize,
    total_nodes: u32,
    first_leaf_node: u32,
    leaf_records: u32,
}

fn hfs_read_fork_range(
    image: &[u8],
    extents: &[(u32, u32)],
    block_size: u64,
    logical_offset: u64,
    len: usize,
) -> Option<Vec<u8>> {
    if len == 0 {
        return Some(Vec::new());
    }
    if block_size == 0 {
        return None;
    }
    let len_u64 = u64::try_from(len).ok()?;
    let target_end = logical_offset.checked_add(len_u64)?;
    let mut output = Vec::with_capacity(len);
    let mut position = logical_offset;
    while position < target_end {
        let mut cursor_blocks = 0u64;
        let mut found = None;
        for &(start_block, block_count) in extents {
            let count = u64::from(block_count);
            if count == 0 {
                continue;
            }
            let segment_start = cursor_blocks.checked_mul(block_size)?;
            let segment_end_blocks = cursor_blocks.checked_add(count)?;
            let segment_end = segment_end_blocks.checked_mul(block_size)?;
            if position >= segment_start && position < segment_end {
                let byte_in_segment = position.checked_sub(segment_start)?;
                let within_block = byte_in_segment % block_size;
                let block_delta = byte_in_segment / block_size;
                let physical_block = u64::from(start_block).checked_add(block_delta)?;
                let physical_start = physical_block
                    .checked_mul(block_size)?
                    .checked_add(within_block)?;
                let available = segment_end.checked_sub(position)?;
                found = Some((physical_start, available));
                break;
            }
            if position < segment_start && segment_start >= target_end {
                break;
            }
            cursor_blocks = segment_end_blocks;
        }
        let (physical_start, available) = found?;
        let chunk = target_end.checked_sub(position)?.min(available);
        if chunk == 0 {
            return None;
        }
        let chunk_usize = usize::try_from(chunk).ok()?;
        if output.len().checked_add(chunk_usize)? > len {
            return None;
        }
        let physical_end = physical_start.checked_add(chunk)?;
        let start_index = usize::try_from(physical_start).ok()?;
        let end_index = usize::try_from(physical_end).ok()?;
        let slice = image.get(start_index..end_index)?;
        output.extend_from_slice(slice);
        position = position.checked_add(chunk)?;
    }
    Some(output)
}

fn hfs_btree_info_from_fork(
    image: &[u8],
    extents: &[(u32, u32)],
    block_size: u32,
    fork_logical_size: u64,
) -> Option<HfsBtreeInfo> {
    if fork_logical_size < 512 {
        return None;
    }
    let header = hfs_read_fork_range(image, extents, u64::from(block_size), 0, 512)?;
    if header.get(8).copied()? as i8 != 1 {
        return None;
    }
    let descriptor = header.get(14..70)?;
    let leaf_records = read_u32_be(descriptor, 6)?;
    let first_leaf_node = read_u32_be(descriptor, 10)?;
    let node_size = usize::from(read_u16_be(descriptor, 18)?);
    if !(512..=HFS_MAX_BTREE_NODE_SIZE).contains(&node_size) || !node_size.is_power_of_two() {
        return None;
    }
    let total_nodes = read_u32_be(descriptor, 22)?;
    if total_nodes == 0 {
        return None;
    }
    Some(HfsBtreeInfo {
        node_size,
        total_nodes,
        first_leaf_node,
        leaf_records,
    })
}

#[derive(Debug, Clone, Default)]
struct HfsBtreeWalkStats {
    nodes_visited: usize,
    records_visited: usize,
    truncated: bool,
    cycles: u64,
}

#[allow(clippy::too_many_arguments)]
fn hfs_walk_leaf_nodes<F>(
    image: &[u8],
    extents: &[(u32, u32)],
    block_size: u32,
    fork_logical_size: u64,
    info: &HfsBtreeInfo,
    max_nodes: usize,
    max_records: usize,
    mut visit: F,
) -> HfsBtreeWalkStats
where
    F: FnMut(&[u8]) -> bool,
{
    let mut stats = HfsBtreeWalkStats::default();
    let node_size = info.node_size;
    if info.first_leaf_node == 0 {
        if info.leaf_records != 0 {
            stats.truncated = true;
        }
        return stats;
    }
    let Ok(node_size_u64) = u64::try_from(node_size) else {
        stats.truncated = true;
        return stats;
    };
    let mut visited = BTreeSet::new();
    let mut current = info.first_leaf_node;
    let mut stopped = false;
    while current != 0 {
        if stats.nodes_visited >= max_nodes {
            stats.truncated = true;
            break;
        }
        if !visited.insert(current) {
            stats.cycles = stats.cycles.saturating_add(1);
            stats.truncated = true;
            break;
        }
        if current >= info.total_nodes {
            stats.truncated = true;
            break;
        }
        let Some(offset) = u64::from(current).checked_mul(node_size_u64) else {
            stats.truncated = true;
            break;
        };
        let Some(node_end) = offset.checked_add(node_size_u64) else {
            stats.truncated = true;
            break;
        };
        if node_end > fork_logical_size {
            stats.truncated = true;
            break;
        }
        let Some(node) =
            hfs_read_fork_range(image, extents, u64::from(block_size), offset, node_size)
        else {
            stats.truncated = true;
            break;
        };
        let Some(kind) = node.get(8).copied() else {
            stats.truncated = true;
            break;
        };
        if kind as i8 != -1 {
            stats.truncated = true;
            break;
        }
        let num_records = usize::from(read_u16_be(&node, 10).unwrap_or(0));
        let Some(table_bytes) = num_records.checked_add(1).and_then(|n| n.checked_mul(2)) else {
            stats.truncated = true;
            break;
        };
        let Some(table_start) = node_size.checked_sub(table_bytes) else {
            stats.truncated = true;
            break;
        };
        if table_start < 14 {
            stats.truncated = true;
            break;
        }
        stats.nodes_visited = stats.nodes_visited.saturating_add(1);
        for index in 0..num_records {
            if stats.records_visited >= max_records {
                stats.truncated = true;
                stopped = true;
                break;
            }
            let Some(table_offset) = table_start.checked_add(index.saturating_mul(2)) else {
                stats.truncated = true;
                stopped = true;
                break;
            };
            let Some(next_table_offset) = table_offset.checked_add(2) else {
                stats.truncated = true;
                stopped = true;
                break;
            };
            let Some(start) = read_u16_be(&node, table_offset).map(usize::from) else {
                stats.truncated = true;
                stopped = true;
                break;
            };
            let Some(end) = read_u16_be(&node, next_table_offset).map(usize::from) else {
                stats.truncated = true;
                stopped = true;
                break;
            };
            if start < 14 || end < start || end > table_start {
                stats.truncated = true;
                stopped = true;
                break;
            }
            let Some(record) = node.get(start..end) else {
                stats.truncated = true;
                stopped = true;
                break;
            };
            stats.records_visited = stats.records_visited.saturating_add(1);
            if !visit(record) {
                stopped = true;
                break;
            }
        }
        if stopped || stats.truncated {
            break;
        }
        current = read_u32_be(&node, 0).unwrap_or(0);
    }
    stats
}

fn hfs_resolve_extents(
    fork: &HfsFork,
    fork_type: u8,
    file_id: u32,
    overflow: &HfsOverflowMap,
    block_size: u32,
    total_blocks: u32,
) -> (Vec<(u32, u32)>, bool) {
    let mut extents: Vec<(u32, u32)> = Vec::new();
    let mut truncated = false;
    let max_extents = HFS_TRAVERSAL_MAX_FORK_EXTENTS;
    for &(start, count) in &fork.extents {
        if start == 0 && count == 0 {
            continue;
        }
        if extents.len() >= max_extents {
            truncated = true;
            break;
        }
        if count == 0 {
            truncated = true;
            continue;
        }
        let Some(end) = u64::from(start).checked_add(u64::from(count)) else {
            truncated = true;
            break;
        };
        if u64::from(start) >= u64::from(total_blocks) || end > u64::from(total_blocks) {
            truncated = true;
            break;
        }
        extents.push((start, count));
    }
    let block_size_u64 = u64::from(block_size.max(1));
    let needed_blocks = fork.logical_size.div_ceil(block_size_u64);
    let target = u64::from(fork.total_blocks)
        .max(needed_blocks)
        .min(u64::from(total_blocks));
    let mut total_extent_blocks: u64 = extents.iter().map(|(_, count)| u64::from(*count)).sum();
    let mut visited_starts = BTreeSet::new();
    while total_extent_blocks < target {
        if extents.len() >= max_extents {
            truncated = true;
            break;
        }
        let Ok(start_key) = u32::try_from(total_extent_blocks) else {
            truncated = true;
            break;
        };
        if !visited_starts.insert(start_key) {
            truncated = true;
            break;
        }
        let Some(extra) = overflow.get(&(fork_type, file_id, start_key)) else {
            truncated = true;
            break;
        };
        if extra.is_empty() {
            truncated = true;
            break;
        }
        let before = total_extent_blocks;
        for &(start, count) in extra {
            if count == 0 {
                continue;
            }
            if extents.len() >= max_extents {
                truncated = true;
                break;
            }
            let Some(end) = u64::from(start).checked_add(u64::from(count)) else {
                truncated = true;
                break;
            };
            if u64::from(start) >= u64::from(total_blocks) || end > u64::from(total_blocks) {
                truncated = true;
                break;
            }
            extents.push((start, count));
            total_extent_blocks = total_extent_blocks.saturating_add(u64::from(count));
            if total_extent_blocks > u64::from(total_blocks) {
                truncated = true;
                break;
            }
        }
        if truncated {
            break;
        }
        if total_extent_blocks == before {
            truncated = true;
            break;
        }
    }
    (extents, truncated)
}

fn hfs_hash_fork(
    image: &[u8],
    extents: &[(u32, u32)],
    block_size: u32,
    logical_size: u64,
    limit: u64,
) -> (PayloadResult, bool) {
    let mut acc = PayloadAccumulator::new(limit);
    if logical_size == 0 {
        return (acc.finish(0, true), false);
    }
    let target = logical_size.min(limit);
    let block_size_u64 = u64::from(block_size.max(1));
    let mut truncated = logical_size > limit;
    let mut position = 0u64;
    let mut logical_cursor = 0u64;
    for &(start, count) in extents {
        if position >= target {
            break;
        }
        let Some(extent_bytes) = u64::from(count).checked_mul(block_size_u64) else {
            truncated = true;
            break;
        };
        let Some(extent_end) = logical_cursor.checked_add(extent_bytes) else {
            truncated = true;
            break;
        };
        if logical_cursor >= target {
            break;
        }
        let take_end = extent_end.min(target);
        if take_end > logical_cursor {
            let take_len = take_end.saturating_sub(logical_cursor);
            let Some(physical_start) = u64::from(start).checked_mul(block_size_u64) else {
                truncated = true;
                break;
            };
            let Some(physical_end) = physical_start.checked_add(take_len) else {
                truncated = true;
                break;
            };
            let (Ok(start_index), Ok(end_index)) = (
                usize::try_from(physical_start),
                usize::try_from(physical_end),
            ) else {
                truncated = true;
                break;
            };
            let Some(slice) = image.get(start_index..end_index) else {
                truncated = true;
                break;
            };
            acc.update(slice);
            position = take_end;
        }
        logical_cursor = extent_end;
    }
    if position < target {
        truncated = true;
    }
    let complete = !truncated && position == logical_size && acc.hashed_bytes == logical_size;
    let mut result = acc.finish(logical_size, complete);
    result.truncated = !complete;
    (result, !complete)
}

fn hfs_extents_json(extents: &[(u32, u32)]) -> Value {
    Value::Array(
        extents
            .iter()
            .map(|(start, count)| {
                json!({
                    "start_block": start,
                    "block_count": count,
                })
            })
            .collect(),
    )
}

fn hfs_load_extent_overflow(
    image: &[u8],
    layout: &HfsPlusHeader,
) -> (HfsOverflowMap, bool, u64, usize) {
    let mut map = BTreeMap::new();
    let fork = &layout.extents_file;
    if fork.logical_size == 0 || fork.extents.is_empty() {
        return (map, false, 0, 0);
    }
    let initial_blocks: u64 = fork
        .extents
        .iter()
        .map(|(_, count)| u64::from(*count))
        .sum();
    let initial_bytes = initial_blocks.saturating_mul(u64::from(layout.block_size));
    let mut truncated = initial_bytes < fork.logical_size;
    let Some(info) =
        hfs_btree_info_from_fork(image, &fork.extents, layout.block_size, fork.logical_size)
    else {
        return (map, true, 0, 0);
    };
    let mut malformed = false;
    let mut cap_hit = false;
    let mut entry_count = 0usize;
    let stats = hfs_walk_leaf_nodes(
        image,
        &fork.extents,
        layout.block_size,
        fork.logical_size,
        &info,
        HFS_TRAVERSAL_MAX_NODES,
        HFS_TRAVERSAL_MAX_EXTENT_RECORDS,
        |record| {
            if entry_count >= HFS_TRAVERSAL_MAX_EXTENT_RECORDS {
                cap_hit = true;
                return false;
            }
            let Some(key_len) = read_u16_be(record, 0).map(usize::from) else {
                malformed = true;
                return true;
            };
            if key_len < 10 {
                malformed = true;
                return true;
            }
            let Some(key_end) = 2usize
                .checked_add(key_len)
                .filter(|end| *end <= record.len())
            else {
                malformed = true;
                return true;
            };
            let Some(fork_type) = record.get(2).copied() else {
                malformed = true;
                return true;
            };
            let Some(file_id) = read_u32_be(record, 4) else {
                malformed = true;
                return true;
            };
            let Some(start_block) = read_u32_be(record, 8) else {
                malformed = true;
                return true;
            };
            let Some(data) = record.get(key_end..) else {
                malformed = true;
                return true;
            };
            if data.len() < 64 {
                malformed = true;
                return true;
            }
            let mut extra = Vec::new();
            for index in 0..8usize {
                let Some(start) = read_u32_be(data, index.saturating_mul(8)) else {
                    malformed = true;
                    return true;
                };
                let Some(count) = read_u32_be(data, index.saturating_mul(8).saturating_add(4))
                else {
                    malformed = true;
                    return true;
                };
                if start == 0 && count == 0 {
                    continue;
                }
                let Some(end) = u64::from(start).checked_add(u64::from(count)) else {
                    malformed = true;
                    return true;
                };
                if count == 0
                    || u64::from(start) >= u64::from(layout.total_blocks)
                    || end > u64::from(layout.total_blocks)
                {
                    malformed = true;
                    return true;
                }
                extra.push((start, count));
            }
            if !extra.is_empty() {
                map.insert((fork_type, file_id, start_block), extra);
                entry_count = entry_count.saturating_add(1);
            }
            true
        },
    );
    truncated = truncated || malformed || cap_hit || stats.truncated;
    (map, truncated, stats.cycles, stats.nodes_visited)
}

#[derive(Debug, Clone)]
struct HfsDecmpfsInfo {
    content: Vec<u8>,
    source: &'static str,
    truncated: bool,
}

fn hfs_load_decmpfs_attributes(
    image: &[u8],
    layout: &HfsPlusHeader,
    overflow: &HfsOverflowMap,
) -> (HfsDecmpfsMap, bool, u64, usize) {
    let mut map = BTreeMap::new();
    let fork = &layout.attributes_file;
    if fork.logical_size == 0 || fork.extents.is_empty() {
        return (map, false, 0, 0);
    }
    let (extents, resolve_truncated) = hfs_resolve_extents(
        fork,
        0x00,
        8,
        overflow,
        layout.block_size,
        layout.total_blocks,
    );
    let Some(info) =
        hfs_btree_info_from_fork(image, &extents, layout.block_size, fork.logical_size)
    else {
        return (map, true, 0, 0);
    };
    let mut malformed = false;
    let mut cap_hit = false;
    let stats = hfs_walk_leaf_nodes(
        image,
        &extents,
        layout.block_size,
        fork.logical_size,
        &info,
        HFS_TRAVERSAL_MAX_ATTRIBUTE_NODES,
        HFS_TRAVERSAL_MAX_ATTRIBUTE_RECORDS,
        |record| {
            if map.len() >= HFS_TRAVERSAL_MAX_DECMPFS_ATTRIBUTES {
                cap_hit = true;
                return false;
            }
            let Some(key_len) = read_u16_be(record, 0).map(usize::from) else {
                malformed = true;
                return true;
            };
            if key_len < 12 {
                malformed = true;
                return true;
            }
            let Some(key_end) = 2usize
                .checked_add(key_len)
                .filter(|end| *end <= record.len())
            else {
                malformed = true;
                return true;
            };
            let Some(file_id) = read_u32_be(record, 4) else {
                malformed = true;
                return true;
            };
            let Some(name_len) = read_u16_be(record, 12).map(usize::from) else {
                malformed = true;
                return true;
            };
            let Some(name_end) = name_len
                .checked_mul(2)
                .and_then(|len| 14usize.checked_add(len))
                .filter(|end| *end <= key_end)
            else {
                malformed = true;
                return true;
            };
            let Some(name_bytes) = record.get(14..name_end) else {
                malformed = true;
                return true;
            };
            if decode_utf16be(name_bytes) != "com.apple.decmpfs" {
                return true;
            }
            if map.len() >= HFS_TRAVERSAL_MAX_DECMPFS_ATTRIBUTES {
                cap_hit = true;
                return false;
            }
            let Some(record_type) = read_u32_be(record, key_end) else {
                malformed = true;
                return true;
            };
            let (content, source, content_truncated) = match record_type {
                0x20 => {
                    let Some(attr_size) = read_u32_be(record, key_end.saturating_add(12))
                        .and_then(|value| usize::try_from(value).ok())
                    else {
                        malformed = true;
                        return true;
                    };
                    let Some(data_start) = key_end.checked_add(16) else {
                        malformed = true;
                        return true;
                    };
                    let Some(data_bytes) = record.get(data_start..) else {
                        malformed = true;
                        return true;
                    };
                    let take = attr_size.min(data_bytes.len());
                    let capped = take.min(HFS_TRAVERSAL_MAX_DECMPFS_BYTES);
                    let Some(content) = data_bytes.get(..capped) else {
                        malformed = true;
                        return true;
                    };
                    (
                        content.to_vec(),
                        "attribute-inline",
                        attr_size > data_bytes.len() || capped < take,
                    )
                }
                0x30 => {
                    let Some(fork_offset) = key_end.checked_add(8) else {
                        malformed = true;
                        return true;
                    };
                    if fork_offset.saturating_add(80) > record.len() {
                        malformed = true;
                        return true;
                    }
                    let Ok(attr_fork) = parse_hfs_fork(record, fork_offset) else {
                        malformed = true;
                        return true;
                    };
                    let (attr_extents, attr_truncated) = hfs_resolve_extents(
                        &attr_fork,
                        0x00,
                        file_id,
                        overflow,
                        layout.block_size,
                        layout.total_blocks,
                    );
                    let read_len = usize::try_from(
                        attr_fork
                            .logical_size
                            .min(HFS_TRAVERSAL_MAX_DECMPFS_BYTES as u64),
                    )
                    .unwrap_or(0);
                    let truncated = attr_truncated
                        || attr_fork.logical_size > u64::try_from(read_len).unwrap_or(u64::MAX);
                    if read_len == 0 {
                        (Vec::new(), "attribute-fork", truncated)
                    } else {
                        match hfs_read_fork_range(
                            image,
                            &attr_extents,
                            u64::from(layout.block_size),
                            0,
                            read_len,
                        ) {
                            Some(bytes) => (bytes, "attribute-fork", truncated),
                            None => (Vec::new(), "attribute-fork", true),
                        }
                    }
                }
                _ => {
                    malformed = true;
                    return true;
                }
            };
            map.entry(file_id).or_insert(HfsDecmpfsInfo {
                content,
                source,
                truncated: content_truncated,
            });
            true
        },
    );
    let truncated = resolve_truncated || malformed || cap_hit || stats.truncated;
    (map, truncated, stats.cycles, stats.nodes_visited)
}

#[derive(Debug, Clone)]
struct HfsCatalogEntry {
    id: u32,
    parent_id: u32,
    name: String,
    directory: bool,
    flags: u16,
    create_date: u32,
    content_mod_date: u32,
    attribute_mod_date: u32,
    access_date: u32,
    backup_date: u32,
    owner_id: u32,
    group_id: u32,
    admin_flags: u8,
    owner_flags: u8,
    file_mode: u16,
    special: u32,
    text_encoding: u32,
    data_fork: Option<HfsFork>,
    resource_fork: Option<HfsFork>,
    record_truncated: bool,
}

fn parse_hfs_catalog_record(record: &[u8]) -> (Option<HfsCatalogEntry>, bool) {
    let Some(key_len) = read_u16_be(record, 0).map(usize::from) else {
        return (None, true);
    };
    if key_len < 6 {
        return (None, true);
    }
    let Some(key_end) = 2usize
        .checked_add(key_len)
        .filter(|end| *end <= record.len())
    else {
        return (None, true);
    };
    let Some(parent_id) = read_u32_be(record, 2) else {
        return (None, true);
    };
    let Some(name_len) = read_u16_be(record, 6).map(usize::from) else {
        return (None, true);
    };
    if name_len > 255 {
        return (None, true);
    }
    let Some(name_end) = name_len
        .checked_mul(2)
        .and_then(|len| 8usize.checked_add(len))
        .filter(|end| *end <= key_end)
    else {
        return (None, true);
    };
    let Some(name_bytes) = record.get(8..name_end) else {
        return (None, true);
    };
    let name = decode_utf16be(name_bytes);
    let Some(record_type) = read_u16_be(record, key_end) else {
        return (None, true);
    };
    if record_type == 0x0003 || record_type == 0x0004 {
        return (None, false);
    }
    let data_start = key_end;
    if record_type == 0x0001 {
        let Some(record_end) = data_start.checked_add(84) else {
            return (None, true);
        };
        if record_end > record.len() {
            return (None, true);
        }
        let entry = HfsCatalogEntry {
            id: read_u32_be(record, data_start.saturating_add(8)).unwrap_or(0),
            parent_id,
            name,
            directory: true,
            flags: read_u16_be(record, data_start.saturating_add(2)).unwrap_or(0),
            create_date: read_u32_be(record, data_start.saturating_add(12)).unwrap_or(0),
            content_mod_date: read_u32_be(record, data_start.saturating_add(16)).unwrap_or(0),
            attribute_mod_date: read_u32_be(record, data_start.saturating_add(20)).unwrap_or(0),
            access_date: read_u32_be(record, data_start.saturating_add(24)).unwrap_or(0),
            backup_date: read_u32_be(record, data_start.saturating_add(28)).unwrap_or(0),
            owner_id: read_u32_be(record, data_start.saturating_add(32)).unwrap_or(0),
            group_id: read_u32_be(record, data_start.saturating_add(36)).unwrap_or(0),
            admin_flags: record
                .get(data_start.saturating_add(40))
                .copied()
                .unwrap_or(0),
            owner_flags: record
                .get(data_start.saturating_add(41))
                .copied()
                .unwrap_or(0),
            file_mode: read_u16_be(record, data_start.saturating_add(42)).unwrap_or(0),
            special: read_u32_be(record, data_start.saturating_add(44)).unwrap_or(0),
            text_encoding: read_u32_be(record, data_start.saturating_add(80)).unwrap_or(0),
            data_fork: None,
            resource_fork: None,
            record_truncated: false,
        };
        return (Some(entry), false);
    }
    if record_type == 0x0002 {
        let Some(record_end) = data_start.checked_add(88) else {
            return (None, true);
        };
        if record_end > record.len() {
            return (None, true);
        }
        let mut record_truncated = false;
        let data_fork = if data_start.saturating_add(168) <= record.len() {
            match parse_hfs_fork(record, data_start.saturating_add(88)) {
                Ok(fork) => Some(fork),
                Err(_) => {
                    record_truncated = true;
                    None
                }
            }
        } else {
            record_truncated = true;
            None
        };
        let resource_fork = if data_start.saturating_add(248) <= record.len() {
            match parse_hfs_fork(record, data_start.saturating_add(168)) {
                Ok(fork) => Some(fork),
                Err(_) => {
                    record_truncated = true;
                    None
                }
            }
        } else {
            record_truncated = true;
            None
        };
        let entry = HfsCatalogEntry {
            id: read_u32_be(record, data_start.saturating_add(8)).unwrap_or(0),
            parent_id,
            name,
            directory: false,
            flags: read_u16_be(record, data_start.saturating_add(2)).unwrap_or(0),
            create_date: read_u32_be(record, data_start.saturating_add(12)).unwrap_or(0),
            content_mod_date: read_u32_be(record, data_start.saturating_add(16)).unwrap_or(0),
            attribute_mod_date: read_u32_be(record, data_start.saturating_add(20)).unwrap_or(0),
            access_date: read_u32_be(record, data_start.saturating_add(24)).unwrap_or(0),
            backup_date: read_u32_be(record, data_start.saturating_add(28)).unwrap_or(0),
            owner_id: read_u32_be(record, data_start.saturating_add(32)).unwrap_or(0),
            group_id: read_u32_be(record, data_start.saturating_add(36)).unwrap_or(0),
            admin_flags: record
                .get(data_start.saturating_add(40))
                .copied()
                .unwrap_or(0),
            owner_flags: record
                .get(data_start.saturating_add(41))
                .copied()
                .unwrap_or(0),
            file_mode: read_u16_be(record, data_start.saturating_add(42)).unwrap_or(0),
            special: read_u32_be(record, data_start.saturating_add(44)).unwrap_or(0),
            text_encoding: read_u32_be(record, data_start.saturating_add(80)).unwrap_or(0),
            data_fork,
            resource_fork,
            record_truncated,
        };
        return (Some(entry), false);
    }
    (None, false)
}

fn hfs_compression_method_label(code: Option<u32>) -> &'static str {
    match code {
        Some(1) => "uncompressed-inline",
        Some(3) => "zlib-inline",
        Some(4) => "zlib-resource",
        Some(5) => "lzvn-inline",
        Some(6) => "lzvn-resource",
        Some(7) => "lzfse-inline",
        Some(8) => "lzfse-resource",
        Some(9) => "lzbitmap-inline",
        Some(10) => "lzbitmap-resource",
        Some(11) => "lz4-inline",
        Some(12) => "lz4-resource",
        Some(13) => "lzma-inline",
        Some(14) => "lzma-resource",
        _ => "unknown",
    }
}

fn hfs_resource_compression_method(code: Option<u32>) -> bool {
    matches!(code, Some(4 | 6 | 8 | 10 | 12 | 14))
}

struct HfsTraversalState<'a> {
    image: &'a [u8],
    layout: &'a HfsPlusHeader,
    overflow: &'a HfsOverflowMap,
    decmpfs: &'a HfsDecmpfsMap,
    entries: Vec<(String, Value)>,
    file_count: u64,
    directory_count: u64,
    total_hashed: u64,
    truncated: bool,
    cycles: u64,
    unsafe_entries: u64,
    depth_limit_hits: u64,
    orphans: u64,
    max_depth_reached: usize,
    visited_directories: BTreeSet<u32>,
    processed_ids: BTreeSet<u32>,
}

fn hfs_fork_json_with_payload(
    logical_size: u64,
    total_blocks: u32,
    extents: &[(u32, u32)],
    extents_truncated: bool,
    result: &PayloadResult,
) -> Value {
    let mut map = Map::new();
    map.insert("logical_size".to_string(), json!(logical_size));
    map.insert("total_blocks".to_string(), json!(total_blocks));
    map.insert("extents".to_string(), hfs_extents_json(extents));
    map.insert(
        "extents_truncated".to_string(),
        Value::Bool(extents_truncated),
    );
    result.insert_into(&mut map);
    Value::Object(map)
}

fn hfs_compute_compressed_payload(
    state: &mut HfsTraversalState<'_>,
    info: &HfsDecmpfsInfo,
    resource_result: Option<&PayloadResult>,
) -> (
    PayloadResult,
    &'static str,
    bool,
    Option<u32>,
    bool,
    Option<u64>,
    String,
) {
    let mut magic_ok = false;
    let mut method_code = None;
    let mut uncompressed_size = None;
    if info.content.len() >= 16 {
        let magic = read_u32_le(&info.content, 0).unwrap_or(0);
        if magic == 0x636d_7066 {
            magic_ok = true;
            method_code = read_u32_le(&info.content, 4);
            uncompressed_size = read_u64_le(&info.content, 8);
        }
    }
    let remaining_total = FS_TRAVERSAL_MAX_PAYLOAD_BYTES_TOTAL.saturating_sub(state.total_hashed);
    let limit = payload_limit(remaining_total);
    let label = hfs_compression_method_label(method_code);
    let source: &'static str;
    let mut decoded = false;
    let mut hashed_new_bytes = false;
    let result: PayloadResult;
    if magic_ok && method_code == Some(1) {
        let stored = info.content.get(16..).unwrap_or(&[]);
        let declared = uncompressed_size.unwrap_or(stored.len() as u64);
        let mut acc = PayloadAccumulator::new(limit);
        let usable_len = usize::try_from(declared.min(stored.len() as u64)).unwrap_or(0);
        let usable = stored.get(..usable_len).unwrap_or(&[]);
        acc.update(usable);
        let complete = !info.truncated
            && u64::try_from(usable_len).unwrap_or(0) >= declared
            && acc.hashed_bytes == declared;
        let mut res = acc.finish(declared, complete);
        res.truncated = !complete;
        result = res;
        source = "decmpfs-inline";
        decoded = true;
        hashed_new_bytes = true;
    } else if magic_ok && hfs_resource_compression_method(method_code) {
        if let Some(resource) = resource_result {
            result = resource.clone();
            source = "resource-fork";
        } else {
            let stored = info.content.get(16..).unwrap_or(&[]);
            let mut acc = PayloadAccumulator::new(limit);
            acc.update(stored);
            let declared = u64::try_from(stored.len()).unwrap_or(0);
            let complete = !info.truncated && acc.hashed_bytes == declared;
            let mut res = acc.finish(declared, complete);
            res.truncated = !complete;
            result = res;
            source = "decmpfs-inline";
            hashed_new_bytes = true;
        }
        decoded = false;
    } else if magic_ok && method_code.is_some() {
        let stored = info.content.get(16..).unwrap_or(&[]);
        let mut acc = PayloadAccumulator::new(limit);
        acc.update(stored);
        let declared = u64::try_from(stored.len()).unwrap_or(0);
        let complete = !info.truncated && acc.hashed_bytes == declared;
        let mut res = acc.finish(declared, complete);
        res.truncated = !complete;
        result = res;
        source = "decmpfs-inline";
        decoded = false;
        hashed_new_bytes = true;
    } else if let Some(resource) = resource_result {
        result = resource.clone();
        source = "resource-fork";
    } else {
        let stored = info.content.as_slice();
        let mut acc = PayloadAccumulator::new(limit);
        acc.update(stored);
        let declared = u64::try_from(stored.len()).unwrap_or(0);
        let complete = !info.truncated && acc.hashed_bytes == declared;
        let mut res = acc.finish(declared, complete);
        res.truncated = !complete;
        result = res;
        source = info.source;
        hashed_new_bytes = true;
    }
    if hashed_new_bytes {
        state.total_hashed = state.total_hashed.saturating_add(result.hashed_bytes);
    }
    if !result.complete || info.truncated {
        state.truncated = true;
    }
    (
        result,
        source,
        decoded,
        method_code,
        magic_ok,
        uncompressed_size,
        label.to_string(),
    )
}

fn hfs_process_entry(
    state: &mut HfsTraversalState<'_>,
    catalog: &BTreeMap<u32, HfsCatalogEntry>,
    children: &BTreeMap<u32, Vec<u32>>,
    entry: &HfsCatalogEntry,
    parent_path: &str,
    depth: usize,
) {
    if state.entries.len() >= FS_TRAVERSAL_MAX_ENTRIES {
        state.truncated = true;
        return;
    }
    state.processed_ids.insert(entry.id);
    let name = entry.name.clone();
    if is_dot_component(&name) {
        return;
    }
    let Some(path) = join_relative_path(parent_path, &name) else {
        state.unsafe_entries = state.unsafe_entries.saturating_add(1);
        return;
    };
    state.max_depth_reached = state.max_depth_reached.max(depth);
    if entry.record_truncated {
        state.truncated = true;
    }
    let mut out = Map::new();
    out.insert("path".to_string(), Value::String(path.clone()));
    out.insert("name".to_string(), Value::String(name));
    out.insert(
        "kind".to_string(),
        Value::String(if entry.directory { "directory" } else { "file" }.to_string()),
    );
    out.insert("directory".to_string(), Value::Bool(entry.directory));
    out.insert("catalog_id".to_string(), json!(entry.id));
    out.insert("parent_id".to_string(), json!(entry.parent_id));
    out.insert("flags".to_string(), json!(entry.flags));
    out.insert(
        "created".to_string(),
        Value::String(hfs_time_to_iso(entry.create_date)),
    );
    out.insert(
        "modified".to_string(),
        Value::String(hfs_time_to_iso(entry.content_mod_date)),
    );
    out.insert(
        "attribute_modified".to_string(),
        Value::String(hfs_time_to_iso(entry.attribute_mod_date)),
    );
    out.insert(
        "accessed".to_string(),
        Value::String(hfs_time_to_iso(entry.access_date)),
    );
    out.insert(
        "backup".to_string(),
        Value::String(hfs_time_to_iso(entry.backup_date)),
    );
    out.insert("owner_id".to_string(), json!(entry.owner_id));
    out.insert("group_id".to_string(), json!(entry.group_id));
    out.insert("admin_flags".to_string(), json!(entry.admin_flags));
    out.insert("owner_flags".to_string(), json!(entry.owner_flags));
    out.insert("file_mode".to_string(), json!(entry.file_mode));
    out.insert("special".to_string(), json!(entry.special));
    out.insert("text_encoding".to_string(), json!(entry.text_encoding));

    if entry.directory {
        state.directory_count = state.directory_count.saturating_add(1);
        state.entries.push((path.clone(), Value::Object(out)));
        if depth >= FS_TRAVERSAL_MAX_DEPTH {
            state.depth_limit_hits = state.depth_limit_hits.saturating_add(1);
            state.truncated = true;
            return;
        }
        if !state.visited_directories.insert(entry.id) {
            state.cycles = state.cycles.saturating_add(1);
            state.truncated = true;
            return;
        }
        hfs_process_directory(
            state,
            catalog,
            children,
            entry.id,
            &path,
            depth.saturating_add(1),
        );
        return;
    }

    let (data_extents, data_extents_truncated) = match entry.data_fork.as_ref() {
        Some(fork) => hfs_resolve_extents(
            fork,
            0x00,
            entry.id,
            state.overflow,
            state.layout.block_size,
            state.layout.total_blocks,
        ),
        None => (Vec::new(), false),
    };
    let data_logical_size = entry.data_fork.as_ref().map_or(0, |fork| fork.logical_size);
    let data_total_blocks = entry.data_fork.as_ref().map_or(0, |fork| fork.total_blocks);
    let remaining_total = FS_TRAVERSAL_MAX_PAYLOAD_BYTES_TOTAL.saturating_sub(state.total_hashed);
    let (data_result, data_truncated) = hfs_hash_fork(
        state.image,
        &data_extents,
        state.layout.block_size,
        data_logical_size,
        payload_limit(remaining_total),
    );
    state.total_hashed = state.total_hashed.saturating_add(data_result.hashed_bytes);
    let data_fork_truncated = data_truncated || data_extents_truncated;
    if data_fork_truncated {
        state.truncated = true;
    }

    let resource_present = entry.resource_fork.as_ref().is_some_and(|fork| {
        fork.logical_size > 0 || fork.total_blocks > 0 || !fork.extents.is_empty()
    });
    let mut resource_extents = Vec::new();
    let mut resource_extents_truncated = false;
    let mut resource_logical_size = 0u64;
    let mut resource_total_blocks = 0u32;
    let resource_result = if resource_present {
        let fork = entry.resource_fork.as_ref();
        let (extents, ext_truncated) = match fork {
            Some(fork) => hfs_resolve_extents(
                fork,
                0xff,
                entry.id,
                state.overflow,
                state.layout.block_size,
                state.layout.total_blocks,
            ),
            None => (Vec::new(), false),
        };
        let logical = fork.map_or(0, |fork| fork.logical_size);
        let total = fork.map_or(0, |fork| fork.total_blocks);
        let remaining = FS_TRAVERSAL_MAX_PAYLOAD_BYTES_TOTAL.saturating_sub(state.total_hashed);
        let (result, truncated) = hfs_hash_fork(
            state.image,
            &extents,
            state.layout.block_size,
            logical,
            payload_limit(remaining),
        );
        state.total_hashed = state.total_hashed.saturating_add(result.hashed_bytes);
        if truncated || ext_truncated {
            state.truncated = true;
        }
        resource_extents = extents;
        resource_extents_truncated = ext_truncated;
        resource_logical_size = logical;
        resource_total_blocks = total;
        Some(result)
    } else {
        None
    };

    let flag_compressed = entry.owner_flags & 0x20 != 0;
    let decmpfs = state.decmpfs.get(&entry.id).cloned();
    let (payload_result, payload_source, payload_decoded, compression) =
        if let Some(info) = decmpfs.as_ref() {
            let (result, source, decoded, method_code, magic_ok, uncompressed_size, label) =
                hfs_compute_compressed_payload(state, info, resource_result.as_ref());
            let stored_sha256 = result.sha256.clone();
            let stored_size = result.declared_size;
            let compression = json!({
                "detected": true,
                "method_code": method_code,
                "method": label,
                "source": source,
                "decoded": decoded,
                "header_valid": magic_ok,
                "uncompressed_size": uncompressed_size,
                "stored_size": stored_size,
                "stored_sha256": stored_sha256,
                "truncated": result.truncated || info.truncated,
            });
            (result, source, decoded, Some(compression))
        } else if flag_compressed {
            let (result, source) = if let Some(resource) = resource_result.as_ref() {
                (resource.clone(), "resource-fork")
            } else {
                (data_result.clone(), "data-fork")
            };
            let compression = json!({
                "detected": true,
                "method_code": null,
                "method": "unknown",
                "source": source,
                "decoded": false,
                "header_valid": false,
                "uncompressed_size": null,
                "stored_size": result.declared_size,
                "stored_sha256": result.sha256,
                "truncated": result.truncated,
            });
            (result, source, false, Some(compression))
        } else {
            (data_result.clone(), "data-fork", true, None)
        };

    out.insert("size".to_string(), json!(data_logical_size));
    out.insert(
        "data_fork".to_string(),
        hfs_fork_json_with_payload(
            data_logical_size,
            data_total_blocks,
            &data_extents,
            data_extents_truncated,
            &data_result,
        ),
    );
    if let Some(resource_result) = resource_result.as_ref() {
        out.insert(
            "resource_fork".to_string(),
            hfs_fork_json_with_payload(
                resource_logical_size,
                resource_total_blocks,
                &resource_extents,
                resource_extents_truncated,
                resource_result,
            ),
        );
    }
    payload_result.insert_into(&mut out);
    out.insert(
        "payload_source".to_string(),
        Value::String(payload_source.to_string()),
    );
    out.insert("payload_decoded".to_string(), Value::Bool(payload_decoded));
    if let Some(compression) = compression {
        out.insert("compression".to_string(), compression);
    }
    if !payload_result.complete {
        state.truncated = true;
    }
    state.file_count = state.file_count.saturating_add(1);
    state.entries.push((path, Value::Object(out)));
}

fn hfs_process_directory(
    state: &mut HfsTraversalState<'_>,
    catalog: &BTreeMap<u32, HfsCatalogEntry>,
    children: &BTreeMap<u32, Vec<u32>>,
    dir_id: u32,
    parent_path: &str,
    depth: usize,
) {
    if state.entries.len() >= FS_TRAVERSAL_MAX_ENTRIES {
        state.truncated = true;
        return;
    }
    let Some(child_ids) = children.get(&dir_id) else {
        return;
    };
    for &child_id in child_ids {
        if state.entries.len() >= FS_TRAVERSAL_MAX_ENTRIES {
            state.truncated = true;
            break;
        }
        let Some(entry) = catalog.get(&child_id) else {
            continue;
        };
        hfs_process_entry(state, catalog, children, entry, parent_path, depth);
    }
}

fn traverse_hfs_plus(bytes: &[u8], layout: &HfsPlusHeader) -> Value {
    let (overflow, overflow_truncated, overflow_cycles, overflow_nodes) =
        hfs_load_extent_overflow(bytes, layout);
    let (decmpfs, attributes_truncated, attributes_cycles, attributes_nodes) =
        hfs_load_decmpfs_attributes(bytes, layout, &overflow);

    let mut catalog: BTreeMap<u32, HfsCatalogEntry> = BTreeMap::new();
    let catalog_truncated;
    let mut catalog_cycles = 0u64;
    let mut catalog_nodes_visited = 0usize;
    let mut catalog_records_visited = 0usize;
    let mut resolve_truncated = false;
    if layout.catalog_file.logical_size == 0 || layout.catalog_file.extents.is_empty() {
        catalog_truncated = false;
    } else {
        let (catalog_extents, extents_truncated) = hfs_resolve_extents(
            &layout.catalog_file,
            0x00,
            4,
            &overflow,
            layout.block_size,
            layout.total_blocks,
        );
        resolve_truncated = extents_truncated;
        match hfs_btree_info_from_fork(
            bytes,
            &catalog_extents,
            layout.block_size,
            layout.catalog_file.logical_size,
        ) {
            None => {
                catalog_truncated = true;
            }
            Some(info) => {
                let mut malformed = false;
                let mut cap_hit = false;
                let stats = hfs_walk_leaf_nodes(
                    bytes,
                    &catalog_extents,
                    layout.block_size,
                    layout.catalog_file.logical_size,
                    &info,
                    HFS_TRAVERSAL_MAX_NODES,
                    HFS_TRAVERSAL_MAX_CATALOG_RECORDS,
                    |record| {
                        if catalog.len() >= FS_TRAVERSAL_MAX_ENTRIES {
                            cap_hit = true;
                            return false;
                        }
                        let (entry, invalid) = parse_hfs_catalog_record(record);
                        if invalid {
                            malformed = true;
                            return true;
                        }
                        if let Some(entry) = entry {
                            if catalog.len() >= FS_TRAVERSAL_MAX_ENTRIES {
                                cap_hit = true;
                                return false;
                            }
                            catalog.entry(entry.id).or_insert(entry);
                        }
                        true
                    },
                );
                catalog_nodes_visited = stats.nodes_visited;
                catalog_records_visited = stats.records_visited;
                catalog_cycles = stats.cycles;
                catalog_truncated = malformed || cap_hit || stats.truncated || extents_truncated;
            }
        }
    }

    let mut children: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
    for (id, entry) in &catalog {
        children.entry(entry.parent_id).or_default().push(*id);
    }
    for ids in children.values_mut() {
        ids.sort_by(|left, right| {
            let left_name = catalog
                .get(left)
                .map(|entry| entry.name.as_str())
                .unwrap_or("");
            let right_name = catalog
                .get(right)
                .map(|entry| entry.name.as_str())
                .unwrap_or("");
            left_name.cmp(right_name).then(left.cmp(right))
        });
    }

    let mut state = HfsTraversalState {
        image: bytes,
        layout,
        overflow: &overflow,
        decmpfs: &decmpfs,
        entries: Vec::new(),
        file_count: 0,
        directory_count: 0,
        total_hashed: 0,
        truncated: catalog_truncated
            || resolve_truncated
            || overflow_truncated
            || attributes_truncated,
        cycles: catalog_cycles
            .saturating_add(overflow_cycles)
            .saturating_add(attributes_cycles),
        unsafe_entries: 0,
        depth_limit_hits: 0,
        orphans: 0,
        max_depth_reached: 0,
        visited_directories: BTreeSet::new(),
        processed_ids: BTreeSet::new(),
    };
    state.visited_directories.insert(2);
    hfs_process_directory(&mut state, &catalog, &children, 2, "", 0);

    let catalog_ids: Vec<u32> = catalog.keys().copied().collect();
    for id in catalog_ids {
        if id == 2 || state.processed_ids.contains(&id) {
            continue;
        }
        let Some(entry) = catalog.get(&id) else {
            continue;
        };
        let mut seen = BTreeSet::new();
        let mut current = entry.parent_id;
        let mut cycle = false;
        let mut reaches_root = false;
        let mut steps = 0usize;
        while current != 2 && current != 0 {
            if !seen.insert(current) || current == id {
                cycle = true;
                break;
            }
            let Some(parent) = catalog.get(&current) else {
                break;
            };
            current = parent.parent_id;
            steps = steps.saturating_add(1);
            if steps > 64 {
                cycle = true;
                break;
            }
        }
        if current == 2 {
            reaches_root = true;
        }
        if cycle {
            state.cycles = state.cycles.saturating_add(1);
            state.truncated = true;
            continue;
        }
        if reaches_root {
            state.truncated = true;
            continue;
        }
        state.orphans = state.orphans.saturating_add(1);
        state.truncated = true;
        hfs_process_entry(&mut state, &catalog, &children, entry, "", 0);
    }

    state.entries.sort_by(|left, right| left.0.cmp(&right.0));
    let traversal_entries: Vec<Value> = state.entries.into_iter().map(|(_, value)| value).collect();
    json!({
        "entries": traversal_entries,
        "entry_count": traversal_entries.len(),
        "file_count": state.file_count,
        "directory_count": state.directory_count,
        "payload_bytes_hashed": state.total_hashed,
        "truncated": state.truncated,
        "cycles": state.cycles,
        "unsafe_entries": state.unsafe_entries,
        "depth_limit_hits": state.depth_limit_hits,
        "orphans": state.orphans,
        "max_depth_reached": state.max_depth_reached,
        "catalog_nodes_visited": catalog_nodes_visited,
        "catalog_records_visited": catalog_records_visited,
        "catalog_cycles": catalog_cycles,
        "catalog_truncated": catalog_truncated,
        "catalog_extents_truncated": resolve_truncated,
        "extents_overflow": {
            "entries": overflow.len(),
            "truncated": overflow_truncated,
            "cycles": overflow_cycles,
            "nodes_visited": overflow_nodes,
        },
        "decmpfs_attributes": {
            "entries": decmpfs.len(),
            "truncated": attributes_truncated,
            "cycles": attributes_cycles,
            "nodes_visited": attributes_nodes,
        },
        "limits": traversal_limits_json(json!({
            "max_catalog_nodes": HFS_TRAVERSAL_MAX_NODES,
            "max_catalog_records": HFS_TRAVERSAL_MAX_CATALOG_RECORDS,
            "max_extent_records": HFS_TRAVERSAL_MAX_EXTENT_RECORDS,
            "max_fork_extents": HFS_TRAVERSAL_MAX_FORK_EXTENTS,
            "max_attribute_nodes": HFS_TRAVERSAL_MAX_ATTRIBUTE_NODES,
            "max_attribute_records": HFS_TRAVERSAL_MAX_ATTRIBUTE_RECORDS,
            "max_decmpfs_attributes": HFS_TRAVERSAL_MAX_DECMPFS_ATTRIBUTES,
            "max_decmpfs_bytes": HFS_TRAVERSAL_MAX_DECMPFS_BYTES,
        })),
    })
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
    let traversal = traverse_hfs_plus(bytes, &layout);
    let traversal_truncated = traversal
        .get("truncated")
        .and_then(Value::as_bool)
        .unwrap_or(true);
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
    root.insert("traversal".to_string(), traversal);
    root.insert("truncated".to_string(), Value::Bool(traversal_truncated));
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
