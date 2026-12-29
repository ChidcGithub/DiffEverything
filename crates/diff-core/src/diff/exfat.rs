//! Bounded exFAT filesystem image metadata parser.
//!
//! The parser validates the exFAT boot sector/BPB, summarises the active FAT
//! allocation table, walks the root directory cluster chain and performs
//! bounded recursive traversal of subdirectories and file payloads. File
//! payloads are read through FAT or contiguous (`NoFatChain`) cluster runs up
//! to strict depth/entry/chunk/byte caps and summarised with SHA-256 and a
//! bounded preview; the up-case table and allocation bitmaps are not decoded.
//! An image SHA-256 is included so payload-only changes still differ; malformed
//! or implausible images return an error and fall back to binary comparison.

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

const BOOT_SECTOR_SIZE: usize = 512;
const EXFAT_MAX_CLUSTERS: u64 = 262_144;
const EXFAT_MAX_ROOT_CLUSTERS: usize = 256;
const EXFAT_MAX_ROOT_ENTRIES: usize = 4096;
const EXFAT_MAX_ENTRY_SET_SECONDARIES: usize = 18;
const EXFAT_MAX_TOTAL_ENTRIES: usize = 4096;
const EXFAT_MAX_DEPTH: usize = 8;
const EXFAT_MAX_DIRECTORIES: usize = 128;
const EXFAT_MAX_DIRECTORY_CLUSTERS: usize = 256;
const EXFAT_MAX_DIRECTORY_BYTES: usize = EXFAT_MAX_ROOT_ENTRIES * 32;
const EXFAT_MAX_CHAIN_CLUSTERS: usize = 1024;
const EXFAT_MAX_CHUNKS: usize = 8192;
const EXFAT_MAX_PAYLOAD_BYTES: usize = 2 * 1024 * 1024;
const EXFAT_MAX_FILE_PAYLOAD_BYTES: usize = 512 * 1024;
const EXFAT_PREVIEW_BYTES: usize = 64;
const EXFAT_MAX_PATH_BYTES: usize = 1024;

fn read_u8(bytes: &[u8], offset: usize) -> Option<u8> {
    bytes.get(offset).copied()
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

#[derive(Debug, Clone)]
struct ExfatGeometry {
    partition_offset: u64,
    volume_length: u64,
    fat_offset: u32,
    fat_length: u32,
    cluster_heap_offset: u32,
    cluster_count: u32,
    root_directory_cluster: u32,
    volume_serial: u32,
    file_system_revision: u16,
    volume_flags: u16,
    bytes_per_sector_shift: u8,
    bytes_per_sector: u64,
    sectors_per_cluster_shift: u8,
    sectors_per_cluster: u64,
    cluster_bytes: u64,
    fat_count: u8,
    drive_select: u8,
    percent_in_use: u8,
    active_fat: u8,
}

impl ExfatGeometry {
    fn cluster_limit(&self) -> u64 {
        u64::from(self.cluster_count).saturating_add(2)
    }

    fn cluster_offset(&self, cluster: u32) -> Option<u64> {
        if cluster < 2 || u64::from(cluster) >= self.cluster_limit() {
            return None;
        }
        let index = u64::from(cluster).checked_sub(2)?;
        let cluster_heap_bytes =
            u64::from(self.cluster_heap_offset).checked_mul(self.bytes_per_sector)?;
        let relative = index.checked_mul(self.cluster_bytes)?;
        cluster_heap_bytes.checked_add(relative)
    }

    fn active_fat_offset(&self) -> Option<u64> {
        let fat_sector = u64::from(self.fat_offset)
            .checked_add(u64::from(self.active_fat).checked_mul(u64::from(self.fat_length))?)?;
        fat_sector.checked_mul(self.bytes_per_sector)
    }

    fn active_fat_length_bytes(&self) -> Option<u64> {
        u64::from(self.fat_length).checked_mul(self.bytes_per_sector)
    }
}

fn exfat_geometry(bytes: &[u8]) -> Result<ExfatGeometry, String> {
    if bytes.len() < BOOT_SECTOR_SIZE {
        return Err("exfat: boot sector is truncated".to_string());
    }
    if bytes.get(3..11) != Some(b"EXFAT   ".as_slice()) {
        return Err("exfat: missing EXFAT OEM identifier".to_string());
    }
    if read_u16_le(bytes, 510) != Some(0xaa55) {
        return Err("exfat: missing 0x55AA boot signature".to_string());
    }
    if let Some(reserved) = bytes.get(11..64)
        && reserved.iter().any(|&byte| byte != 0)
    {
        return Err("exfat: boot sector MustBeZero bytes are nonzero".to_string());
    }
    let partition_offset =
        read_u64_le(bytes, 64).ok_or_else(|| "exfat: truncated partition offset".to_string())?;
    let volume_length =
        read_u64_le(bytes, 72).ok_or_else(|| "exfat: truncated volume length".to_string())?;
    if volume_length == 0 {
        return Err("exfat: volume length is zero".to_string());
    }
    let fat_offset =
        read_u32_le(bytes, 80).ok_or_else(|| "exfat: truncated FAT offset".to_string())?;
    let fat_length =
        read_u32_le(bytes, 84).ok_or_else(|| "exfat: truncated FAT length".to_string())?;
    let cluster_heap_offset =
        read_u32_le(bytes, 88).ok_or_else(|| "exfat: truncated cluster heap offset".to_string())?;
    let cluster_count =
        read_u32_le(bytes, 92).ok_or_else(|| "exfat: truncated cluster count".to_string())?;
    let root_directory_cluster = read_u32_le(bytes, 96)
        .ok_or_else(|| "exfat: truncated root directory cluster".to_string())?;
    let volume_serial =
        read_u32_le(bytes, 100).ok_or_else(|| "exfat: truncated volume serial".to_string())?;
    let file_system_revision = read_u16_le(bytes, 104)
        .ok_or_else(|| "exfat: truncated filesystem revision".to_string())?;
    let volume_flags =
        read_u16_le(bytes, 106).ok_or_else(|| "exfat: truncated volume flags".to_string())?;
    let bytes_per_sector_shift =
        read_u8(bytes, 108).ok_or_else(|| "exfat: truncated bytes-per-sector shift".to_string())?;
    let sectors_per_cluster_shift = read_u8(bytes, 109)
        .ok_or_else(|| "exfat: truncated sectors-per-cluster shift".to_string())?;
    let fat_count = read_u8(bytes, 110).ok_or_else(|| "exfat: truncated FAT count".to_string())?;
    let drive_select =
        read_u8(bytes, 111).ok_or_else(|| "exfat: truncated drive select".to_string())?;
    let percent_in_use =
        read_u8(bytes, 112).ok_or_else(|| "exfat: truncated percent-in-use".to_string())?;

    if !(9..=12).contains(&bytes_per_sector_shift) {
        return Err(format!(
            "exfat: invalid bytes-per-sector shift {bytes_per_sector_shift}"
        ));
    }
    if sectors_per_cluster_shift > 25 - bytes_per_sector_shift {
        return Err(format!(
            "exfat: invalid sectors-per-cluster shift {sectors_per_cluster_shift}"
        ));
    }
    if !(1..=2).contains(&fat_count) {
        return Err(format!("exfat: invalid FAT count {fat_count}"));
    }
    let bytes_per_sector = 1u64
        .checked_shl(u32::from(bytes_per_sector_shift))
        .ok_or_else(|| "exfat: bytes-per-sector shift overflow".to_string())?;
    let sectors_per_cluster = 1u64
        .checked_shl(u32::from(sectors_per_cluster_shift))
        .ok_or_else(|| "exfat: sectors-per-cluster shift overflow".to_string())?;
    let cluster_bytes = bytes_per_sector
        .checked_mul(sectors_per_cluster)
        .ok_or_else(|| "exfat: cluster size overflow".to_string())?;
    if (file_system_revision >> 8) != 1 {
        return Err(format!(
            "exfat: unsupported filesystem revision 0x{file_system_revision:04x}"
        ));
    }
    if percent_in_use != 0xff && percent_in_use > 100 {
        return Err(format!("exfat: invalid percent-in-use {percent_in_use}"));
    }
    if fat_offset < 24 {
        return Err(format!("exfat: FAT offset {fat_offset} is below 24"));
    }
    if fat_length == 0 {
        return Err("exfat: FAT length is zero".to_string());
    }
    if cluster_count == 0 || cluster_count > 0xffff_fff5 {
        return Err(format!("exfat: invalid cluster count {cluster_count}"));
    }
    let fat_total_sectors = u64::from(fat_count)
        .checked_mul(u64::from(fat_length))
        .ok_or_else(|| "exfat: FAT sector arithmetic overflow".to_string())?;
    let fat_end_sector = u64::from(fat_offset)
        .checked_add(fat_total_sectors)
        .ok_or_else(|| "exfat: FAT end sector overflow".to_string())?;
    if fat_end_sector > u64::from(cluster_heap_offset) {
        return Err("exfat: FAT overlaps the cluster heap".to_string());
    }
    if u64::from(cluster_heap_offset) > volume_length {
        return Err("exfat: cluster heap starts beyond the volume".to_string());
    }
    let heap_sectors = u64::from(cluster_count)
        .checked_mul(sectors_per_cluster)
        .ok_or_else(|| "exfat: cluster heap size overflow".to_string())?;
    let heap_end = u64::from(cluster_heap_offset)
        .checked_add(heap_sectors)
        .ok_or_else(|| "exfat: cluster heap end overflow".to_string())?;
    if heap_end > volume_length {
        return Err("exfat: cluster heap extends beyond the volume".to_string());
    }
    let fat_bytes = u64::from(fat_length)
        .checked_mul(bytes_per_sector)
        .ok_or_else(|| "exfat: FAT byte size overflow".to_string())?;
    let needed_fat_entries = u64::from(cluster_count)
        .checked_add(2)
        .and_then(|count| count.checked_mul(4))
        .ok_or_else(|| "exfat: FAT entry requirement overflow".to_string())?;
    if fat_bytes < needed_fat_entries {
        return Err("exfat: FAT is too small for the cluster count".to_string());
    }
    let cluster_limit = u64::from(cluster_count).saturating_add(2);
    if root_directory_cluster < 2 || u64::from(root_directory_cluster) >= cluster_limit {
        return Err(format!(
            "exfat: invalid root directory cluster {root_directory_cluster}"
        ));
    }
    let active_fat = (volume_flags & 1) as u8;
    if active_fat >= fat_count {
        return Err(format!(
            "exfat: active FAT index {active_fat} exceeds FAT count {fat_count}"
        ));
    }
    let geometry = ExfatGeometry {
        partition_offset,
        volume_length,
        fat_offset,
        fat_length,
        cluster_heap_offset,
        cluster_count,
        root_directory_cluster,
        volume_serial,
        file_system_revision,
        volume_flags,
        bytes_per_sector_shift,
        bytes_per_sector,
        sectors_per_cluster_shift,
        sectors_per_cluster,
        cluster_bytes,
        fat_count,
        drive_select,
        percent_in_use,
        active_fat,
    };
    geometry
        .cluster_offset(geometry.root_directory_cluster)
        .ok_or_else(|| "exfat: root directory cluster offset overflow".to_string())?;
    geometry
        .active_fat_offset()
        .ok_or_else(|| "exfat: FAT offset overflow".to_string())?;
    geometry
        .active_fat_length_bytes()
        .ok_or_else(|| "exfat: FAT length overflow".to_string())?;
    Ok(geometry)
}

pub(crate) fn is_exfat_boot(bytes: &[u8]) -> bool {
    bytes.len() >= BOOT_SECTOR_SIZE
        && bytes.get(3..11) == Some(b"EXFAT   ".as_slice())
        && read_u16_le(bytes, 510) == Some(0xaa55)
        && bytes
            .get(11..64)
            .is_some_and(|reserved| reserved.iter().all(|&byte| byte == 0))
        && exfat_geometry(bytes).is_ok()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExfatFatEntry {
    Free,
    Bad,
    Eof,
    Reserved,
    Link(u32),
    Invalid,
}

fn classify_exfat_fat_entry(value: u32, cluster_limit: u64) -> ExfatFatEntry {
    match value {
        0 => ExfatFatEntry::Free,
        0xffff_fff7 => ExfatFatEntry::Bad,
        0xffff_fff8..=0xffff_ffff => ExfatFatEntry::Eof,
        0xffff_fff0..=0xffff_fff6 => ExfatFatEntry::Reserved,
        other if other >= 2 => {
            if u64::from(other) < cluster_limit {
                ExfatFatEntry::Link(other)
            } else {
                ExfatFatEntry::Invalid
            }
        }
        _ => ExfatFatEntry::Invalid,
    }
}

fn read_exfat_fat_entry_bounded(
    bytes: &[u8],
    fat_start: u64,
    fat_length_bytes: u64,
    cluster: u32,
) -> Option<u32> {
    let relative = u64::from(cluster).checked_mul(4)?;
    if relative.checked_add(4)? > fat_length_bytes {
        return None;
    }
    let offset = fat_start.checked_add(relative)?;
    let offset = usize::try_from(offset).ok()?;
    read_u32_le(bytes, offset)
}

pub fn parse_exfat(bytes: &[u8]) -> Result<Value, String> {
    let geometry = exfat_geometry(bytes)?;
    let fat_start = geometry
        .active_fat_offset()
        .ok_or_else(|| "exfat: FAT offset overflow".to_string())?;
    let fat_length_bytes = geometry
        .active_fat_length_bytes()
        .ok_or_else(|| "exfat: FAT length overflow".to_string())?;
    let cluster_limit = geometry.cluster_limit();

    let scanned = usize::try_from(u64::from(geometry.cluster_count).min(EXFAT_MAX_CLUSTERS))
        .map_err(|_| "exfat: cluster count does not fit in address space".to_string())?;
    let mut entries = Vec::with_capacity(scanned);
    let mut fat_truncated = u64::from(geometry.cluster_count) > EXFAT_MAX_CLUSTERS;
    for index in 0..scanned {
        let Ok(index32) = u32::try_from(index) else {
            fat_truncated = true;
            break;
        };
        let Some(cluster) = index32.checked_add(2) else {
            fat_truncated = true;
            break;
        };
        match read_exfat_fat_entry_bounded(bytes, fat_start, fat_length_bytes, cluster) {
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
        match classify_exfat_fat_entry(*value, cluster_limit) {
            ExfatFatEntry::Free => free += 1,
            ExfatFatEntry::Bad => bad += 1,
            ExfatFatEntry::Eof => {
                used += 1;
                eof += 1;
            }
            ExfatFatEntry::Reserved => reserved += 1,
            ExfatFatEntry::Link(_) => used += 1,
            ExfatFatEntry::Invalid => {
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
                    && let Ok(cluster) = u32::try_from(current.saturating_add(2))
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
            match classify_exfat_fat_entry(value, cluster_limit) {
                ExfatFatEntry::Link(next) => {
                    let Ok(next_index) = usize::try_from(u64::from(next).saturating_sub(2)) else {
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

    let (root, filesystem, root_truncated, filesystem_truncated) =
        read_exfat_root_directory(bytes, &geometry, fat_start, fat_length_bytes)?;

    let flags = geometry.volume_flags;
    let flag_names = {
        let mut names = Vec::new();
        for (mask, name) in [
            (0x0001, "active_fat"),
            (0x0002, "volume_dirty"),
            (0x0004, "media_failure"),
            (0x0008, "clear_to_zero"),
        ] {
            if flags & mask != 0 {
                names.push(Value::String(name.to_string()));
            }
        }
        names
    };
    let revision_major = geometry.file_system_revision >> 8;
    let revision_minor = geometry.file_system_revision & 0x00ff;

    Ok(json!({
        "format": "exfat",
        "image_sha256": hex(&Sha256::digest(bytes)),
        "boot_sector": {
            "jump": format!(
                "{:02x}{:02x}{:02x}",
                read_u8(bytes, 0).unwrap_or(0),
                read_u8(bytes, 1).unwrap_or(0),
                read_u8(bytes, 2).unwrap_or(0)
            ),
            "oem_id": String::from_utf8_lossy(bytes.get(3..11).unwrap_or(&[])).trim_end().to_string(),
            "partition_offset": geometry.partition_offset,
            "volume_length": geometry.volume_length,
            "fat_offset": geometry.fat_offset,
            "fat_length": geometry.fat_length,
            "cluster_heap_offset": geometry.cluster_heap_offset,
            "cluster_count": geometry.cluster_count,
            "root_directory_cluster": geometry.root_directory_cluster,
            "volume_serial": format!("{:08x}", geometry.volume_serial),
            "file_system_revision": format!("{revision_major}.{revision_minor:02}"),
            "revision_raw": geometry.file_system_revision,
            "volume_flags": format!("0x{:04x}", geometry.volume_flags),
            "volume_flag_names": flag_names,
            "active_fat": geometry.active_fat,
            "bytes_per_sector_shift": geometry.bytes_per_sector_shift,
            "bytes_per_sector": geometry.bytes_per_sector,
            "sectors_per_cluster_shift": geometry.sectors_per_cluster_shift,
            "sectors_per_cluster": geometry.sectors_per_cluster,
            "cluster_bytes": geometry.cluster_bytes,
            "fat_count": geometry.fat_count,
            "drive_select": geometry.drive_select,
            "percent_in_use": if geometry.percent_in_use == 0xff { None } else { Some(geometry.percent_in_use) },
            "boot_signature": format!("0x{:04x}", read_u16_le(bytes, 510).unwrap_or(0)),
        },
        "fat": {
            "active_fat": geometry.active_fat,
            "offset": fat_start,
            "length_bytes": fat_length_bytes,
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
        },
        "root_directory": root,
        "filesystem": filesystem,
        "truncated": fat_truncated || root_truncated || filesystem_truncated,
    }))
}

#[derive(Debug, Clone)]
struct ExfatEntrySet {
    map: Map<String, Value>,
    name: String,
    directory: bool,
    first_cluster: u32,
    data_length: u64,
    valid_data_length: u64,
    no_fat_chain: bool,
}

#[derive(Debug, Clone)]
struct ExfatDirectoryRaw {
    chain: Vec<u32>,
    data: Vec<u8>,
    truncated: bool,
    cycle: bool,
}

struct ExfatDirectoryParse {
    entries: Vec<ExfatEntrySet>,
    volume_label: Option<String>,
    invalid_entry_sets: u64,
    deleted_entry_sets: u64,
    skipped_system_entries: u64,
    end_marker: bool,
    truncated: bool,
}

struct ExfatContext<'a> {
    bytes: &'a [u8],
    geometry: &'a ExfatGeometry,
    fat_start: u64,
    fat_length_bytes: u64,
}

struct ExfatTraversal {
    entries_seen: usize,
    directories_seen: usize,
    chunks_read: usize,
    payload_bytes_read: usize,
    visited_directories: BTreeSet<u32>,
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

#[allow(clippy::too_many_arguments)]
fn collect_exfat_data(
    bytes: &[u8],
    geometry: &ExfatGeometry,
    fat_start: u64,
    fat_length_bytes: u64,
    start_cluster: u32,
    max_clusters: usize,
    max_bytes: usize,
    byte_target: Option<u64>,
    contiguous: bool,
) -> ExfatDirectoryRaw {
    let mut output = ExfatDirectoryRaw {
        chain: Vec::new(),
        data: Vec::new(),
        truncated: false,
        cycle: false,
    };
    if byte_target == Some(0) {
        return output;
    }
    if max_bytes == 0 || max_clusters == 0 {
        output.truncated = true;
        return output;
    }
    let mut current = start_cluster;
    let mut visited = BTreeSet::new();
    let mut ended = false;
    while output.chain.len() < max_clusters {
        if !visited.insert(current) {
            output.cycle = true;
            break;
        }
        output.chain.push(current);
        let Some(cluster_offset) = geometry.cluster_offset(current) else {
            output.truncated = true;
            break;
        };
        let Ok(cluster_offset) = usize::try_from(cluster_offset) else {
            output.truncated = true;
            break;
        };
        let Ok(cluster_len) = usize::try_from(geometry.cluster_bytes) else {
            output.truncated = true;
            break;
        };
        let Some(cluster_end) = cluster_offset.checked_add(cluster_len) else {
            output.truncated = true;
            break;
        };
        let Some(cluster) = bytes.get(cluster_offset..cluster_end) else {
            output.truncated = true;
            break;
        };
        if let Some(target) = byte_target {
            let remaining_u64 = target.saturating_sub(output.data.len() as u64);
            if remaining_u64 == 0 {
                break;
            }
            let remaining = usize::try_from(remaining_u64).unwrap_or(usize::MAX);
            let cap = max_bytes.saturating_sub(output.data.len());
            let take = cluster.len().min(remaining).min(cap);
            output.data.extend_from_slice(&cluster[..take]);
            if (output.data.len() as u64) >= target {
                break;
            }
            if output.data.len() >= max_bytes {
                output.truncated = true;
                break;
            }
        } else {
            let remaining = max_bytes.saturating_sub(output.data.len());
            if cluster.len() > remaining {
                output.data.extend_from_slice(&cluster[..remaining]);
                output.truncated = true;
            } else {
                output.data.extend_from_slice(cluster);
            }
            if output.data.len() >= max_bytes {
                output.truncated = true;
                break;
            }
        }
        if contiguous {
            let Some(next) = current.checked_add(1) else {
                output.truncated = true;
                break;
            };
            current = next;
        } else {
            let Some(next_value) =
                read_exfat_fat_entry_bounded(bytes, fat_start, fat_length_bytes, current)
            else {
                output.truncated = true;
                break;
            };
            match classify_exfat_fat_entry(next_value, geometry.cluster_limit()) {
                ExfatFatEntry::Eof => {
                    ended = true;
                    if byte_target.is_some_and(|target| (output.data.len() as u64) < target) {
                        output.truncated = true;
                    }
                    break;
                }
                ExfatFatEntry::Link(next) => {
                    current = next;
                }
                ExfatFatEntry::Free
                | ExfatFatEntry::Bad
                | ExfatFatEntry::Reserved
                | ExfatFatEntry::Invalid => {
                    output.truncated = true;
                    break;
                }
            }
        }
    }
    if output.chain.len() >= max_clusters
        && !ended
        && !output.cycle
        && byte_target.is_none_or(|target| (output.data.len() as u64) < target)
    {
        output.truncated = true;
    }
    output
}

fn parse_exfat_directory_entries(
    data: &[u8],
    entry_limit: usize,
    mut truncated: bool,
) -> ExfatDirectoryParse {
    let mut entries = Vec::new();
    let mut volume_label: Option<String> = None;
    let mut invalid_entry_sets = 0u64;
    let mut deleted_entry_sets = 0u64;
    let mut skipped_system_entries = 0u64;
    let mut end_marker = false;
    let mut index = 0usize;
    let total_entries = data.len() / 32;
    while index < total_entries && entries.len() < entry_limit {
        let offset = index * 32;
        let Some(raw) = data.get(offset..offset.saturating_add(32)) else {
            truncated = true;
            break;
        };
        let entry_type = raw.first().copied().unwrap_or(0);
        if entry_type == 0x00 {
            end_marker = true;
            break;
        }
        if entry_type == 0x85 {
            let secondary_count = usize::from(raw.get(1).copied().unwrap_or(0));
            if !(2..=EXFAT_MAX_ENTRY_SET_SECONDARIES).contains(&secondary_count) {
                invalid_entry_sets += 1;
                index += 1;
                continue;
            }
            let set_end = index
                .checked_add(1)
                .and_then(|value| value.checked_add(secondary_count))
                .unwrap_or(total_entries);
            if set_end > total_entries {
                truncated = true;
                break;
            }
            let set_start = index * 32;
            let set_stop = set_end * 32;
            let Some(set_bytes) = data.get(set_start..set_stop) else {
                truncated = true;
                break;
            };
            match parse_exfat_entry_set(set_bytes, index) {
                Some(entry) => entries.push(entry),
                None => {
                    invalid_entry_sets += 1;
                }
            }
            index = set_end;
            continue;
        }
        match entry_type {
            0x05 => {
                // Deleted file directory entry; skip its secondary entries when present.
                let secondary_count = usize::from(raw.get(1).copied().unwrap_or(0));
                deleted_entry_sets += 1;
                index = index
                    .saturating_add(1)
                    .saturating_add(secondary_count.min(EXFAT_MAX_ENTRY_SET_SECONDARIES))
                    .min(total_entries);
            }
            0x83 => {
                let count = usize::from(raw.get(1).copied().unwrap_or(0)).min(11);
                let available = raw.len().saturating_sub(2) / 2;
                let units = count.min(available);
                let mut text_units = Vec::with_capacity(units);
                for pair in raw[2..2 + units * 2].as_chunks::<2>().0 {
                    text_units.push(u16::from_le_bytes(*pair));
                }
                volume_label = Some(String::from_utf16_lossy(&text_units));
                index += 1;
            }
            0x81 | 0x82 => {
                skipped_system_entries += 1;
                index += 1;
            }
            other if other & 0x80 == 0 => {
                // Deleted/unused entry types (including deleted stream/name entries).
                if matches!(other, 0x40 | 0x41) {
                    deleted_entry_sets += 1;
                }
                index += 1;
            }
            _ => {
                skipped_system_entries += 1;
                index += 1;
            }
        }
    }
    if (entries.len() >= entry_limit || total_entries > entry_limit) && index < total_entries {
        truncated = true;
    }
    ExfatDirectoryParse {
        entries,
        volume_label,
        invalid_entry_sets,
        deleted_entry_sets,
        skipped_system_entries,
        end_marker,
        truncated,
    }
}

fn validate_exfat_name(name: &str) -> Result<(), &'static str> {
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

fn exfat_preview_text(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len());
    for &byte in bytes.iter().take(EXFAT_PREVIEW_BYTES) {
        if (0x20..=0x7e).contains(&byte) {
            text.push(char::from(byte));
        } else {
            text.push('.');
        }
    }
    text
}

fn traverse_exfat_entries(
    entries: Vec<ExfatEntrySet>,
    parent_path: &str,
    depth: usize,
    state: &mut ExfatTraversal,
    context: &ExfatContext<'_>,
) -> Vec<Value> {
    let mut results = Vec::with_capacity(entries.len());
    for entry in entries {
        let ExfatEntrySet {
            mut map,
            name,
            directory,
            first_cluster,
            data_length,
            valid_data_length,
            no_fat_chain,
        } = entry;
        let path_result = validate_exfat_name(&name).and_then(|_| {
            let candidate = if parent_path.is_empty() {
                name.clone()
            } else {
                format!("{parent_path}/{name}")
            };
            if candidate.len() > EXFAT_MAX_PATH_BYTES {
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

        if directory {
            let mut children = Vec::new();
            let children_truncated: bool;
            let mut depth_limited = false;
            let mut directory_cycle = false;
            let mut directory_error: Option<String> = None;
            let mut directory_entry_count = 0usize;
            let mut directory_data_bytes = 0usize;

            if depth >= EXFAT_MAX_DEPTH {
                children_truncated = true;
                depth_limited = true;
                state.depth_truncated = true;
                state.truncated = true;
            } else if first_cluster < 2 {
                directory_error = Some("exfat: directory has no cluster".to_string());
                children_truncated = true;
                state.truncated = true;
            } else if state.directories_seen >= EXFAT_MAX_DIRECTORIES {
                children_truncated = true;
                state.directories_truncated = true;
                state.truncated = true;
            } else if !state.visited_directories.insert(first_cluster) {
                directory_cycle = true;
                children_truncated = true;
                state.cycle = true;
                state.truncated = true;
            } else {
                let remaining_entries = EXFAT_MAX_TOTAL_ENTRIES.saturating_sub(state.entries_seen);
                if remaining_entries == 0 {
                    children_truncated = true;
                    state.entries_truncated = true;
                    state.truncated = true;
                } else {
                    state.directories_seen = state.directories_seen.saturating_add(1);
                    let chunk_budget = EXFAT_MAX_CHUNKS.saturating_sub(state.chunks_read);
                    let max_clusters = EXFAT_MAX_DIRECTORY_CLUSTERS.min(chunk_budget);
                    if max_clusters == 0 {
                        state.chunks_truncated = true;
                    }
                    let mut raw_truncated = false;
                    let raw = if no_fat_chain && data_length > 0 {
                        let cap_u64 = data_length.min(EXFAT_MAX_DIRECTORY_BYTES as u64);
                        let cap = usize::try_from(cap_u64).unwrap_or(EXFAT_MAX_DIRECTORY_BYTES);
                        if cap_u64 < data_length {
                            raw_truncated = true;
                        }
                        collect_exfat_data(
                            context.bytes,
                            context.geometry,
                            context.fat_start,
                            context.fat_length_bytes,
                            first_cluster,
                            max_clusters,
                            cap,
                            Some(cap_u64),
                            true,
                        )
                    } else {
                        collect_exfat_data(
                            context.bytes,
                            context.geometry,
                            context.fat_start,
                            context.fat_length_bytes,
                            first_cluster,
                            max_clusters,
                            EXFAT_MAX_DIRECTORY_BYTES,
                            None,
                            false,
                        )
                    };
                    state.chunks_read = state.chunks_read.saturating_add(raw.chain.len());
                    if raw.chain.is_empty() {
                        directory_error =
                            Some("exfat: directory cluster chain is empty".to_string());
                        children_truncated = true;
                        state.truncated = true;
                    } else {
                        let parse = parse_exfat_directory_entries(
                            &raw.data,
                            remaining_entries,
                            raw.truncated || raw_truncated,
                        );
                        directory_entry_count = parse.entries.len();
                        directory_data_bytes = raw.data.len();
                        state.entries_seen = state.entries_seen.saturating_add(parse.entries.len());
                        directory_cycle = raw.cycle;
                        children_truncated = raw.cycle || parse.truncated;
                        if raw.cycle {
                            state.cycle = true;
                        }
                        if parse.truncated {
                            state.entries_truncated = true;
                        }
                        if children_truncated {
                            state.truncated = true;
                        }
                        if state.chunks_read >= EXFAT_MAX_CHUNKS
                            && (raw.truncated || raw_truncated || max_clusters == 0)
                        {
                            state.chunks_truncated = true;
                        }
                        children =
                            traverse_exfat_entries(parse.entries, &path, depth + 1, state, context);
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
        } else {
            let mut truncated = false;
            let mut cycle = false;
            let mut chunks = 0usize;
            let mut payload_data = Vec::new();
            let mut payload_error: Option<String> = None;

            if data_length > 0 {
                let remaining_total =
                    EXFAT_MAX_PAYLOAD_BYTES.saturating_sub(state.payload_bytes_read);
                let budget_u64 = data_length
                    .min(EXFAT_MAX_FILE_PAYLOAD_BYTES as u64)
                    .min(remaining_total as u64);
                if budget_u64 < data_length {
                    truncated = true;
                    state.payload_truncated = true;
                    state.truncated = true;
                }
                if first_cluster < 2 {
                    payload_error = Some("exfat: file has invalid first cluster".to_string());
                    truncated = true;
                    state.truncated = true;
                } else if budget_u64 > 0 {
                    let target = usize::try_from(budget_u64).unwrap_or(0);
                    let chunk_budget = EXFAT_MAX_CHUNKS.saturating_sub(state.chunks_read);
                    let max_clusters = EXFAT_MAX_CHAIN_CLUSTERS.min(chunk_budget);
                    if max_clusters == 0 {
                        truncated = true;
                        state.chunks_truncated = true;
                        state.truncated = true;
                    } else {
                        let raw = collect_exfat_data(
                            context.bytes,
                            context.geometry,
                            context.fat_start,
                            context.fat_length_bytes,
                            first_cluster,
                            max_clusters,
                            target,
                            Some(budget_u64),
                            no_fat_chain,
                        );
                        chunks = raw.chain.len();
                        state.chunks_read = state.chunks_read.saturating_add(chunks);
                        state.payload_bytes_read =
                            state.payload_bytes_read.saturating_add(raw.data.len());
                        if raw.cycle {
                            cycle = true;
                            state.cycle = true;
                        }
                        if raw.truncated || (raw.data.len() as u64) < budget_u64 {
                            truncated = true;
                        }
                        if state.chunks_read >= EXFAT_MAX_CHUNKS && raw.truncated {
                            state.chunks_truncated = true;
                        }
                        payload_data = raw.data;
                    }
                } else {
                    state.payload_truncated = true;
                    state.truncated = true;
                    truncated = true;
                }
                if truncated {
                    state.truncated = true;
                }
            }

            let preview_len = payload_data.len().min(EXFAT_PREVIEW_BYTES);
            let preview = payload_data.get(..preview_len).unwrap_or(&[]);
            let digest = hex(&Sha256::digest(&payload_data));
            let preview_hex = hex(preview);
            let mut payload = Map::new();
            payload.insert("declared_size".to_string(), json!(data_length));
            payload.insert("valid_data_length".to_string(), json!(valid_data_length));
            payload.insert("bytes_read".to_string(), json!(payload_data.len()));
            payload.insert("sha256".to_string(), Value::String(digest.clone()));
            payload.insert(
                "preview_hex".to_string(),
                Value::String(preview_hex.clone()),
            );
            payload.insert(
                "preview_text".to_string(),
                Value::String(exfat_preview_text(preview)),
            );
            payload.insert("clusters".to_string(), json!(chunks));
            payload.insert("no_fat_chain".to_string(), Value::Bool(no_fat_chain));
            payload.insert("truncated".to_string(), Value::Bool(truncated));
            payload.insert("cycle".to_string(), Value::Bool(cycle));
            if let Some(error) = &payload_error {
                payload.insert("error".to_string(), Value::String(error.clone()));
            }
            map.insert("payload".to_string(), Value::Object(payload));
            state.flat_entries.push(json!({
                "path": path,
                "kind": "file",
                "declared_size": data_length,
                "bytes_read": payload_data.len(),
                "sha256": digest,
                "preview_hex": preview_hex,
                "truncated": truncated,
                "cycle": cycle,
            }));
        }
        results.push(Value::Object(map));
    }
    results
}

fn read_exfat_root_directory(
    bytes: &[u8],
    geometry: &ExfatGeometry,
    fat_start: u64,
    fat_length_bytes: u64,
) -> Result<(Value, Value, bool, bool), String> {
    let max_data_bytes = EXFAT_MAX_ROOT_ENTRIES.saturating_mul(32);
    let raw = collect_exfat_data(
        bytes,
        geometry,
        fat_start,
        fat_length_bytes,
        geometry.root_directory_cluster,
        EXFAT_MAX_ROOT_CLUSTERS,
        max_data_bytes,
        None,
        false,
    );
    if raw.chain.is_empty() {
        return Err("exfat: root directory chain is empty".to_string());
    }
    let parsed = parse_exfat_directory_entries(&raw.data, EXFAT_MAX_ROOT_ENTRIES, raw.truncated);
    let root_truncated = parsed.truncated;
    let root_cycle = raw.cycle;

    let mut state = ExfatTraversal {
        entries_seen: parsed.entries.len(),
        directories_seen: 1,
        chunks_read: raw.chain.len(),
        payload_bytes_read: 0,
        visited_directories: BTreeSet::from([geometry.root_directory_cluster]),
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
    let context = ExfatContext {
        bytes,
        geometry,
        fat_start,
        fat_length_bytes,
    };
    let root_entry_count = parsed.entries.len();
    let entries = traverse_exfat_entries(parsed.entries, "", 0, &mut state, &context);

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
        "first_cluster": geometry.root_directory_cluster,
        "cluster_chain": raw.chain,
        "cluster_count": raw.chain.len(),
        "data_bytes": raw.data.len(),
        "data_sha256": hex(&Sha256::digest(&raw.data)),
        "entries": entries,
        "entry_count": root_entry_count,
        "volume_label": parsed.volume_label,
        "invalid_entry_sets": parsed.invalid_entry_sets,
        "deleted_entry_sets": parsed.deleted_entry_sets,
        "skipped_system_entries": parsed.skipped_system_entries,
        "end_marker": parsed.end_marker,
        "truncated": root_truncated,
        "cycle": root_cycle,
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
            "max_depth": EXFAT_MAX_DEPTH,
            "max_total_entries": EXFAT_MAX_TOTAL_ENTRIES,
            "max_directories": EXFAT_MAX_DIRECTORIES,
            "max_directory_clusters": EXFAT_MAX_DIRECTORY_CLUSTERS,
            "max_chain_clusters": EXFAT_MAX_CHAIN_CLUSTERS,
            "max_chunks": EXFAT_MAX_CHUNKS,
            "max_payload_bytes": EXFAT_MAX_PAYLOAD_BYTES,
            "max_file_payload_bytes": EXFAT_MAX_FILE_PAYLOAD_BYTES,
            "preview_bytes": EXFAT_PREVIEW_BYTES,
        },
    });
    Ok((root, filesystem, root_truncated, filesystem_truncated))
}

fn exfat_set_checksum(set_bytes: &[u8]) -> u16 {
    let mut checksum = 0u16;
    for (entry_index, entry) in set_bytes.as_chunks::<32>().0.iter().enumerate() {
        for (byte_index, &byte) in entry.iter().enumerate() {
            if entry_index == 0 && (byte_index == 2 || byte_index == 3) {
                continue;
            }
            checksum = checksum.rotate_right(1).wrapping_add(u16::from(byte));
        }
    }
    checksum
}

fn decode_exfat_attributes(raw: u16) -> Vec<Value> {
    let mut attributes = Vec::new();
    for (mask, name) in [
        (0x0001u16, "read-only"),
        (0x0002, "hidden"),
        (0x0004, "system"),
        (0x0010, "directory"),
        (0x0020, "archive"),
    ] {
        if raw & mask != 0 {
            attributes.push(Value::String(name.to_string()));
        }
    }
    attributes
}

fn exfat_timestamp_to_iso(raw: u32) -> Option<String> {
    if raw == 0 {
        return None;
    }
    let time = (raw & 0xffff) as u16;
    let date = (raw >> 16) as u16;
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

fn parse_exfat_entry_set(set_bytes: &[u8], primary_index: usize) -> Option<ExfatEntrySet> {
    let primary = set_bytes.get(..32)?;
    if primary.first().copied()? != 0x85 {
        return None;
    }
    let secondary_count = usize::from(primary.get(1).copied()?);
    if !(2..=EXFAT_MAX_ENTRY_SET_SECONDARIES).contains(&secondary_count) {
        return None;
    }
    let expected_bytes = (secondary_count + 1).checked_mul(32)?;
    if set_bytes.len() != expected_bytes {
        return None;
    }
    let stream = set_bytes.get(32..64)?;
    if stream.first().copied()? != 0xc0 {
        return None;
    }
    let name_length = usize::from(stream.get(3).copied()?);
    if name_length == 0 || name_length > 255 {
        return None;
    }
    let stream_flags = stream.get(1).copied().unwrap_or(0);
    let name_hash = read_u16_le(stream, 4).unwrap_or(0);
    let valid_data_length = read_u64_le(stream, 8).unwrap_or(0);
    let first_cluster = read_u32_le(stream, 20).unwrap_or(0);
    let data_length = read_u64_le(stream, 24).unwrap_or(0);
    let stored_checksum = read_u16_le(primary, 2).unwrap_or(0);
    let computed_checksum = exfat_set_checksum(set_bytes);
    let attributes_raw = read_u16_le(primary, 4).unwrap_or(0);
    let create_timestamp = read_u32_le(primary, 8).unwrap_or(0);
    let modify_timestamp = read_u32_le(primary, 12).unwrap_or(0);
    let access_timestamp = read_u32_le(primary, 16).unwrap_or(0);

    let mut name_units = Vec::with_capacity(name_length);
    let mut name_entries = 0u64;
    let mut malformed_secondary = false;
    for secondary in set_bytes
        .get(64..)?
        .as_chunks::<32>()
        .0
        .iter()
        .take(secondary_count.saturating_sub(1))
    {
        if secondary.first().copied() != Some(0xc1) {
            malformed_secondary = true;
            continue;
        }
        name_entries += 1;
        if name_units.len() >= name_length {
            continue;
        }
        let Some(name_bytes) = secondary.get(2..32) else {
            malformed_secondary = true;
            continue;
        };
        for pair in name_bytes.as_chunks::<2>().0 {
            if name_units.len() >= name_length {
                break;
            }
            let unit = u16::from_le_bytes(*pair);
            if unit == 0 {
                break;
            }
            name_units.push(unit);
        }
    }
    let name = String::from_utf16_lossy(&name_units);
    let directory = attributes_raw & 0x10 != 0;
    let name_complete = name_units.len() == name_length;
    let mut entry = Map::new();
    entry.insert("name".to_string(), Value::String(name.clone()));
    entry.insert(
        "name_complete".to_string(),
        Value::Bool(name_complete && !malformed_secondary),
    );
    entry.insert("entry_index".to_string(), json!(primary_index));
    entry.insert(
        "kind".to_string(),
        Value::String(if directory { "directory" } else { "file" }.to_string()),
    );
    entry.insert("directory".to_string(), Value::Bool(directory));
    entry.insert("attributes_raw".to_string(), json!(attributes_raw));
    entry.insert(
        "attributes".to_string(),
        Value::Array(decode_exfat_attributes(attributes_raw)),
    );
    entry.insert("set_checksum".to_string(), json!(stored_checksum));
    entry.insert(
        "checksum_valid".to_string(),
        Value::Bool(stored_checksum == computed_checksum),
    );
    entry.insert("secondary_count".to_string(), json!(secondary_count));
    entry.insert("name_entry_count".to_string(), json!(name_entries));
    entry.insert(
        "malformed_secondary".to_string(),
        Value::Bool(malformed_secondary),
    );
    entry.insert("create_timestamp_raw".to_string(), json!(create_timestamp));
    entry.insert("modify_timestamp_raw".to_string(), json!(modify_timestamp));
    entry.insert("access_timestamp_raw".to_string(), json!(access_timestamp));
    if let Some(iso) = exfat_timestamp_to_iso(create_timestamp) {
        entry.insert("created".to_string(), Value::String(iso));
    }
    if let Some(iso) = exfat_timestamp_to_iso(modify_timestamp) {
        entry.insert("modified".to_string(), Value::String(iso));
    }
    if let Some(iso) = exfat_timestamp_to_iso(access_timestamp) {
        entry.insert("accessed".to_string(), Value::String(iso));
    }
    entry.insert(
        "create_10ms_increment".to_string(),
        json!(primary.get(20).copied().unwrap_or(0)),
    );
    entry.insert(
        "modify_10ms_increment".to_string(),
        json!(primary.get(21).copied().unwrap_or(0)),
    );
    entry.insert(
        "create_utc_offset".to_string(),
        json!(primary.get(22).copied().unwrap_or(0) as i8),
    );
    entry.insert(
        "modify_utc_offset".to_string(),
        json!(primary.get(23).copied().unwrap_or(0) as i8),
    );
    entry.insert(
        "access_utc_offset".to_string(),
        json!(primary.get(24).copied().unwrap_or(0) as i8),
    );
    entry.insert(
        "stream".to_string(),
        json!({
            "general_secondary_flags": stream_flags,
            "allocation_possible": stream_flags & 0x01 != 0,
            "no_fat_chain": stream_flags & 0x02 != 0,
            "name_length": name_length,
            "name_hash": format!("0x{name_hash:04x}"),
            "valid_data_length": valid_data_length,
            "first_cluster": first_cluster,
            "data_length": data_length,
        }),
    );
    entry.insert(
        "raw_sha256".to_string(),
        Value::String(hex(&Sha256::digest(set_bytes))),
    );
    Some(ExfatEntrySet {
        map: entry,
        name,
        directory,
        first_cluster,
        data_length,
        valid_data_length,
        no_fat_chain: stream_flags & 0x02 != 0,
    })
}

#[cfg(test)]
#[path = "../../tests/unit/diff/exfat.rs"]
mod tests;
