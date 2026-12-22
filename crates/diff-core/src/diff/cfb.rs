//! Bounded OLE Compound File Binary (CFB / OLE2) container reader.
//!
//! This is the shared container layer for legacy Microsoft formats such as
//! Outlook `.msg`, Windows Installer `.msi`, Word 97-2003 `.doc` and
//! PowerPoint 97-2003 `.ppt`. The reader validates the header, FAT/DIFAT and
//! MiniFAT chains, walks the directory tree with cycle/depth/entry limits and
//! reads named streams as bounded bytes. All offsets use checked arithmetic and
//! malformed input returns an error instead of panicking.

use std::collections::HashSet;
use std::fmt::Write as _;

pub const CFB_SIGNATURE: [u8; 8] = [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];
pub const MAX_SECTORS: usize = 1_048_576;
pub const MAX_DIRECTORY_ENTRIES: usize = 65_536;
pub const MAX_TREE_DEPTH: usize = 256;
pub const MAX_FAT_SECTORS: usize = 65_536;
pub const MAX_DIFAT_SECTORS: usize = 65_536;
pub const MAX_FAT_ENTRIES: usize = 4_194_304;
pub const MAX_STREAM_BYTES: u64 = 64 * 1024 * 1024;

const ENDOFCHAIN: u32 = 0xFFFF_FFFE;
const FREESECT: u32 = 0xFFFF_FFFF;
const FATSECT: u32 = 0xFFFF_FFFD;
const DIFSECT: u32 = 0xFFFF_FFFC;
const MAXREGSECT: u32 = 0xFFFF_FFFA;
const NOSTREAM: u32 = 0xFFFF_FFFF;

/// Returns true when `bytes` starts with the CFB/OLE2 signature.
pub fn is_cfb(bytes: &[u8]) -> bool {
    bytes.starts_with(&CFB_SIGNATURE)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CfbEntryKind {
    Unknown,
    Storage,
    Stream,
    Root,
}

#[derive(Debug, Clone)]
pub struct CfbEntry {
    pub id: u32,
    pub name: String,
    pub path: String,
    pub kind: CfbEntryKind,
    pub size: u64,
    pub start_sector: u32,
    pub clsid: [u8; 16],
    pub clsid_string: String,
    pub state_bits: u32,
    pub creation_time: u64,
    pub modified_time: u64,
    /// Number of containing storages below the root (root is 0).
    pub depth: usize,
}

#[derive(Debug, Clone, Copy)]
struct Header {
    major_version: u16,
    minor_version: u16,
    sector_size: usize,
    mini_sector_size: usize,
    mini_cutoff: u32,
    header_size: usize,
    sector_count: usize,
    num_fat_sectors: u32,
    first_dir_sector: u32,
    first_mini_fat_sector: u32,
    num_mini_fat_sectors: u32,
    first_difat_sector: u32,
    num_difat_sectors: u32,
}

#[derive(Debug, Clone)]
struct RawDirectoryEntry {
    name: String,
    kind: CfbEntryKind,
    left: u32,
    right: u32,
    child: u32,
    start_sector: u32,
    size: u64,
    clsid: [u8; 16],
    state_bits: u32,
    creation_time: u64,
    modified_time: u64,
}

#[derive(Debug, Clone)]
pub struct Cfb<'a> {
    bytes: &'a [u8],
    header: Header,
    fat: Vec<u32>,
    mini_fat: Vec<u32>,
    root_start_sector: u32,
    root_size: u64,
    entries: Vec<CfbEntry>,
}

impl<'a> Cfb<'a> {
    /// Parse and validate a Compound File Binary container in memory.
    pub fn parse(bytes: &'a [u8]) -> Result<Self, String> {
        if bytes.len() < 512 {
            return Err("CFB: file is shorter than the 512-byte header".to_string());
        }
        if !is_cfb(bytes) {
            return Err("CFB: bad header signature".to_string());
        }
        let header = parse_header(bytes)?;
        let fat = parse_fat(bytes, &header)?;
        let mini_fat = parse_mini_fat(bytes, &header, &fat)?;
        let (entries, root_start_sector, root_size) = parse_directory(bytes, &header, &fat)?;

        Ok(Self {
            bytes,
            header,
            fat,
            mini_fat,
            root_start_sector,
            root_size,
            entries,
        })
    }

    pub fn major_version(&self) -> u16 {
        self.header.major_version
    }

    pub fn minor_version(&self) -> u16 {
        self.header.minor_version
    }

    pub fn sector_size(&self) -> usize {
        self.header.sector_size
    }

    pub fn mini_sector_size(&self) -> usize {
        self.header.mini_sector_size
    }

    pub fn entries(&self) -> &[CfbEntry] {
        &self.entries
    }

    pub fn streams(&self) -> impl Iterator<Item = &CfbEntry> {
        self.entries
            .iter()
            .filter(|entry| entry.kind == CfbEntryKind::Stream)
    }

    pub fn storages(&self) -> impl Iterator<Item = &CfbEntry> {
        self.entries
            .iter()
            .filter(|entry| entry.kind == CfbEntryKind::Storage)
    }

    /// Look up an entry by path (`Root Entry/...`), root-level name or unique
    /// plain entry name. Comparison is case-insensitive for ASCII names.
    pub fn find_entry(&self, name: &str) -> Option<&CfbEntry> {
        let normalized = name.replace('\\', "/");
        let target = if normalized.starts_with("Root Entry/") {
            normalized.clone()
        } else {
            format!("Root Entry/{normalized}")
        };
        if let Some(entry) = self
            .entries
            .iter()
            .find(|entry| entry.path.eq_ignore_ascii_case(&target) || entry.path == target)
        {
            return Some(entry);
        }
        if !normalized.contains('/') {
            if let Some(entry) = self.entries.iter().find(|entry| {
                entry.path.starts_with("Root Entry/")
                    && !entry.path["Root Entry/".len()..].contains('/')
                    && (entry.name.eq_ignore_ascii_case(&normalized) || entry.name == normalized)
            }) {
                return Some(entry);
            }
            if let Some(entry) = self.entries.iter().find(|entry| {
                entry.name.eq_ignore_ascii_case(&normalized) || entry.name == normalized
            }) {
                return Some(entry);
            }
        }
        None
    }

    /// Read a named stream with the default 64 MiB stream cap.
    pub fn read_stream(&self, name: &str) -> Result<Vec<u8>, String> {
        self.read_stream_bounded(name, MAX_STREAM_BYTES)
    }

    /// Read a named stream, rejecting streams larger than `max_bytes`.
    pub fn read_stream_bounded(&self, name: &str, max_bytes: u64) -> Result<Vec<u8>, String> {
        let entry = self
            .find_entry(name)
            .ok_or_else(|| format!("CFB: stream '{name}' not found"))?;
        if entry.kind != CfbEntryKind::Stream {
            return Err(format!("CFB: '{name}' is not a stream"));
        }
        let cap = max_bytes.min(MAX_STREAM_BYTES);
        if entry.size > cap {
            return Err(format!(
                "CFB: stream '{}' size {} exceeds limit of {cap} bytes",
                entry.path, entry.size
            ));
        }
        self.read_entry(entry)
    }

    fn read_entry(&self, entry: &CfbEntry) -> Result<Vec<u8>, String> {
        if entry.size == 0 {
            return Ok(Vec::new());
        }
        if entry.size < u64::from(self.header.mini_cutoff) {
            self.read_mini_stream_entry(entry)
        } else {
            read_regular_stream(
                self.bytes,
                &self.header,
                &self.fat,
                entry.start_sector,
                entry.size,
                &entry.path,
            )
        }
    }

    fn read_mini_stream_entry(&self, entry: &CfbEntry) -> Result<Vec<u8>, String> {
        if self.mini_fat.is_empty() {
            return Err(format!(
                "CFB: stream '{}' uses the mini stream but the MiniFAT is empty",
                entry.path
            ));
        }
        if self.root_size == 0 {
            return Err(format!(
                "CFB: stream '{}' is stored in an empty mini stream",
                entry.path
            ));
        }
        let size = usize::try_from(entry.size).map_err(|_| {
            format!(
                "CFB: stream '{}' size exceeds addressable memory",
                entry.path
            )
        })?;
        let mini_size = u64::try_from(self.header.mini_sector_size)
            .map_err(|_| "CFB: invalid mini sector size".to_string())?;
        let needed_u64 = entry.size.div_ceil(mini_size);
        let needed = usize::try_from(needed_u64)
            .map_err(|_| format!("CFB: stream '{}' has too many mini sectors", entry.path))?;
        if needed > MAX_SECTORS {
            return Err(format!(
                "CFB: stream '{}' exceeds the sector limit",
                entry.path
            ));
        }

        let mut chain = Vec::with_capacity(needed.min(4096));
        let mut seen = HashSet::new();
        let mut current = entry.start_sector;
        for index in 0..needed {
            if current >= MAXREGSECT {
                return Err(format!(
                    "CFB: stream '{}' has invalid mini sector 0x{current:08X}",
                    entry.path
                ));
            }
            if !seen.insert(current) {
                return Err(format!(
                    "CFB: stream '{}' MiniFAT cycle at mini sector {current}",
                    entry.path
                ));
            }
            if current as usize >= self.mini_fat.len() {
                return Err(format!(
                    "CFB: stream '{}' mini sector {current} is outside the MiniFAT",
                    entry.path
                ));
            }
            chain.push(current);
            if index + 1 < needed {
                let next = self.mini_fat[current as usize];
                if next == ENDOFCHAIN {
                    return Err(format!(
                        "CFB: stream '{}' MiniFAT chain ends early",
                        entry.path
                    ));
                }
                current = next;
            }
        }

        let root_sector_size = u64::try_from(self.header.sector_size)
            .map_err(|_| "CFB: invalid sector size".to_string())?;
        let root_needed_u64 = self.root_size.div_ceil(root_sector_size);
        let root_needed = usize::try_from(root_needed_u64)
            .map_err(|_| "CFB: mini stream is too large".to_string())?;
        let root_chain = collect_chain_exact(
            &self.header,
            &self.fat,
            self.root_start_sector,
            root_needed,
            "root mini stream",
        )?;

        let mut data = Vec::with_capacity(size.min(MAX_STREAM_BYTES as usize));
        let mut remaining = size;
        let sector_size = self.header.sector_size;
        for mini_sector in chain {
            if remaining == 0 {
                break;
            }
            let position = u64::from(mini_sector)
                .checked_mul(mini_size)
                .ok_or_else(|| "CFB: mini sector offset overflow".to_string())?;
            let end = position
                .checked_add(mini_size)
                .ok_or_else(|| "CFB: mini sector offset overflow".to_string())?;
            if end > self.root_size {
                return Err(format!(
                    "CFB: stream '{}' mini sector {mini_sector} exceeds the mini stream",
                    entry.path
                ));
            }
            let position = usize::try_from(position)
                .map_err(|_| "CFB: mini sector offset exceeds addressable memory".to_string())?;
            let regular_index = position / sector_size;
            let in_sector = position % sector_size;
            let sector_id = root_chain.get(regular_index).copied().ok_or_else(|| {
                format!(
                    "CFB: stream '{}' mini stream chain is shorter than its size",
                    entry.path
                )
            })?;
            let sector = sector_slice(self.bytes, &self.header, sector_id, "mini stream")?;
            let end_in_sector = in_sector
                .checked_add(self.header.mini_sector_size)
                .ok_or_else(|| "CFB: mini sector slice overflow".to_string())?;
            let mini_bytes = sector.get(in_sector..end_in_sector).ok_or_else(|| {
                format!(
                    "CFB: stream '{}' mini sector crosses the regular sector boundary",
                    entry.path
                )
            })?;
            let take = remaining.min(mini_bytes.len());
            let chunk = mini_bytes
                .get(..take)
                .ok_or_else(|| "CFB: mini sector slice out of bounds".to_string())?;
            data.extend_from_slice(chunk);
            remaining -= take;
        }
        if remaining != 0 {
            return Err(format!(
                "CFB: stream '{}' is truncated ({} bytes missing)",
                entry.path, remaining
            ));
        }
        Ok(data)
    }
}

fn parse_header(bytes: &[u8]) -> Result<Header, String> {
    let major_version = read_u16(bytes, 0x1A, "CFB header major version")?;
    let minor_version = read_u16(bytes, 0x18, "CFB header minor version")?;
    if !matches!(major_version, 3 | 4) {
        return Err(format!(
            "CFB: unsupported major version {major_version} (expected 3 or 4)"
        ));
    }
    let sector_shift = read_u16(bytes, 0x1E, "CFB header sector shift")?;
    let expected_shift = if major_version == 3 { 9 } else { 12 };
    if sector_shift != expected_shift {
        return Err(format!(
            "CFB: invalid sector shift {sector_shift} for version {major_version} (expected {expected_shift})"
        ));
    }
    let byte_order = read_u16(bytes, 0x1C, "CFB header byte order")?;
    if byte_order != 0xFFFE {
        return Err(format!("CFB: invalid byte order mark 0x{byte_order:04X}"));
    }
    let mini_sector_shift = read_u16(bytes, 0x20, "CFB header mini sector shift")?;
    if mini_sector_shift != 6 {
        return Err(format!(
            "CFB: invalid mini sector shift {mini_sector_shift} (expected 6)"
        ));
    }
    let mini_cutoff = read_u32(bytes, 0x38, "CFB header mini stream cutoff")?;
    if mini_cutoff != 4096 {
        return Err(format!(
            "CFB: invalid mini stream cutoff {mini_cutoff} (expected 4096)"
        ));
    }
    let sector_size = 1usize
        .checked_shl(u32::from(sector_shift))
        .ok_or_else(|| "CFB: invalid sector size".to_string())?;
    let mini_sector_size = 1usize
        .checked_shl(u32::from(mini_sector_shift))
        .ok_or_else(|| "CFB: invalid mini sector size".to_string())?;
    let header_size = if major_version == 4 { 4096 } else { 512 };
    if bytes.len() < header_size {
        return Err(format!(
            "CFB: version {major_version} file is shorter than its {header_size}-byte header sector"
        ));
    }
    let data_len = bytes.len() - header_size;
    let sector_count = data_len / sector_size;
    if sector_count == 0 {
        return Err("CFB: file contains no sectors".to_string());
    }
    if sector_count > MAX_SECTORS {
        return Err(format!(
            "CFB: sector count {sector_count} exceeds limit of {MAX_SECTORS}"
        ));
    }

    let num_fat_sectors = read_u32(bytes, 0x2C, "CFB header FAT sector count")?;
    if num_fat_sectors == 0 {
        return Err("CFB: FAT sector count is zero".to_string());
    }
    if num_fat_sectors as usize > MAX_FAT_SECTORS {
        return Err(format!(
            "CFB: FAT sector count {num_fat_sectors} exceeds limit of {MAX_FAT_SECTORS}"
        ));
    }
    let first_dir_sector = read_u32(bytes, 0x30, "CFB header first directory sector")?;
    validate_regular_sector(first_dir_sector, sector_count, "first directory sector")?;
    let first_mini_fat_sector = read_u32(bytes, 0x3C, "CFB header first MiniFAT sector")?;
    let num_mini_fat_sectors = read_u32(bytes, 0x40, "CFB header MiniFAT sector count")?;
    let first_difat_sector = read_u32(bytes, 0x44, "CFB header first DIFAT sector")?;
    let num_difat_sectors = read_u32(bytes, 0x48, "CFB header DIFAT sector count")?;
    if num_difat_sectors as usize > MAX_DIFAT_SECTORS {
        return Err(format!(
            "CFB: DIFAT sector count {num_difat_sectors} exceeds limit of {MAX_DIFAT_SECTORS}"
        ));
    }
    let num_mini_fat_limit = MAX_FAT_SECTORS.min(MAX_DIFAT_SECTORS);
    if num_mini_fat_sectors as usize > num_mini_fat_limit {
        return Err(format!(
            "CFB: MiniFAT sector count {num_mini_fat_sectors} exceeds limit of {num_mini_fat_limit}"
        ));
    }

    Ok(Header {
        major_version,
        minor_version,
        sector_size,
        mini_sector_size,
        mini_cutoff,
        header_size,
        sector_count,
        num_fat_sectors,
        first_dir_sector,
        first_mini_fat_sector,
        num_mini_fat_sectors,
        first_difat_sector,
        num_difat_sectors,
    })
}

fn parse_fat(bytes: &[u8], header: &Header) -> Result<Vec<u32>, String> {
    let num_fat = header.num_fat_sectors as usize;
    let entries_per_sector = header.sector_size / 4;
    let fat_entries = num_fat
        .checked_mul(entries_per_sector)
        .ok_or_else(|| "CFB: FAT size overflow".to_string())?;
    if fat_entries > MAX_FAT_ENTRIES {
        return Err(format!(
            "CFB: FAT contains {fat_entries} entries; limit is {MAX_FAT_ENTRIES}"
        ));
    }

    let mut fat_sector_ids = Vec::with_capacity(num_fat.min(4096));
    let header_difat_count = num_fat.min(109);
    for index in 0..header_difat_count {
        let offset = 0x4Cusize
            .checked_add(
                index
                    .checked_mul(4)
                    .ok_or_else(|| "CFB: DIFAT offset overflow".to_string())?,
            )
            .ok_or_else(|| "CFB: DIFAT offset overflow".to_string())?;
        let sector = read_u32(bytes, offset, "CFB header DIFAT entry")?;
        validate_regular_sector(sector, header.sector_count, "FAT sector")?;
        fat_sector_ids.push(sector);
    }

    let num_difat = header.num_difat_sectors as usize;
    if num_difat > 0 {
        let entries_per_difat = entries_per_sector
            .checked_sub(1)
            .ok_or_else(|| "CFB: invalid DIFAT sector size".to_string())?;
        let mut current = header.first_difat_sector;
        let mut seen = HashSet::new();
        for _ in 0..num_difat {
            if current == ENDOFCHAIN || current == FREESECT {
                return Err("CFB: DIFAT chain ended before its declared sector count".to_string());
            }
            validate_regular_sector(current, header.sector_count, "DIFAT sector")?;
            if !seen.insert(current) {
                return Err(format!("CFB: DIFAT chain cycle at sector {current}"));
            }
            let sector = sector_slice(bytes, header, current, "DIFAT sector")?;
            let entries_bytes = entries_per_difat
                .checked_mul(4)
                .ok_or_else(|| "CFB: DIFAT entries overflow".to_string())?;
            let entries = sector
                .get(..entries_bytes)
                .ok_or_else(|| "CFB: DIFAT sector is truncated".to_string())?;
            for chunk in entries.as_chunks::<4>().0 {
                if fat_sector_ids.len() < num_fat {
                    let value = u32::from_le_bytes(*chunk);
                    validate_regular_sector(value, header.sector_count, "FAT sector")?;
                    fat_sector_ids.push(value);
                }
            }
            let next_offset = entries_bytes;
            let next_end = next_offset
                .checked_add(4)
                .ok_or_else(|| "CFB: DIFAT next offset overflow".to_string())?;
            let next_bytes = sector
                .get(next_offset..next_end)
                .ok_or_else(|| "CFB: DIFAT next pointer is truncated".to_string())?;
            current =
                u32::from_le_bytes([next_bytes[0], next_bytes[1], next_bytes[2], next_bytes[3]]);
        }
        if current != ENDOFCHAIN && current != FREESECT {
            return Err("CFB: DIFAT chain is longer than its declared sector count".to_string());
        }
    } else if num_fat > 109 {
        return Err(
            "CFB: header declares more than 109 FAT sectors but no DIFAT chain".to_string(),
        );
    }

    if fat_sector_ids.len() < num_fat {
        return Err("CFB: DIFAT does not list enough FAT sectors".to_string());
    }
    fat_sector_ids.truncate(num_fat);

    let mut unique_fat_sectors = HashSet::new();
    for &sector_id in &fat_sector_ids {
        if !unique_fat_sectors.insert(sector_id) {
            return Err(format!(
                "CFB: FAT sector {sector_id} is referenced more than once"
            ));
        }
    }

    let mut fat = Vec::with_capacity(fat_entries);
    for sector_id in fat_sector_ids {
        let sector = sector_slice(bytes, header, sector_id, "FAT sector")?;
        for chunk in sector.as_chunks::<4>().0 {
            fat.push(u32::from_le_bytes(*chunk));
        }
    }
    Ok(fat)
}

fn parse_mini_fat(bytes: &[u8], header: &Header, fat: &[u32]) -> Result<Vec<u32>, String> {
    let num_mini_fat = header.num_mini_fat_sectors as usize;
    if num_mini_fat == 0 {
        return Ok(Vec::new());
    }
    let entries_per_sector = header.sector_size / 4;
    let total_entries = num_mini_fat
        .checked_mul(entries_per_sector)
        .ok_or_else(|| "CFB: MiniFAT size overflow".to_string())?;
    if total_entries > MAX_FAT_ENTRIES {
        return Err(format!(
            "CFB: MiniFAT contains {total_entries} entries; limit is {MAX_FAT_ENTRIES}"
        ));
    }
    let chain = collect_chain_full(
        header,
        fat,
        header.first_mini_fat_sector,
        num_mini_fat,
        "MiniFAT",
    )?;
    if chain.len() != num_mini_fat {
        return Err(format!(
            "CFB: MiniFAT chain has {} sectors; header declares {num_mini_fat}",
            chain.len()
        ));
    }
    let mut mini_fat = Vec::with_capacity(total_entries);
    for sector_id in chain {
        let sector = sector_slice(bytes, header, sector_id, "MiniFAT sector")?;
        for chunk in sector.as_chunks::<4>().0 {
            mini_fat.push(u32::from_le_bytes(*chunk));
        }
    }
    Ok(mini_fat)
}

fn parse_directory(
    bytes: &[u8],
    header: &Header,
    fat: &[u32],
) -> Result<(Vec<CfbEntry>, u32, u64), String> {
    let entry_bytes = 128usize;
    let max_dir_bytes = MAX_DIRECTORY_ENTRIES
        .checked_mul(entry_bytes)
        .ok_or_else(|| "CFB: directory size overflow".to_string())?;
    let max_dir_sectors = max_dir_bytes.div_ceil(header.sector_size);
    let directory_chain = collect_chain_full(
        header,
        fat,
        header.first_dir_sector,
        max_dir_sectors,
        "directory",
    )?;
    if directory_chain.is_empty() {
        return Err("CFB: directory chain is empty".to_string());
    }
    let directory_bytes = directory_chain
        .len()
        .checked_mul(header.sector_size)
        .ok_or_else(|| "CFB: directory size overflow".to_string())?;
    let entry_count = directory_bytes / entry_bytes;
    if entry_count == 0 {
        return Err("CFB: directory contains no entries".to_string());
    }
    if entry_count > MAX_DIRECTORY_ENTRIES {
        return Err(format!(
            "CFB: directory entry count {entry_count} exceeds limit of {MAX_DIRECTORY_ENTRIES}"
        ));
    }

    let raw_entry = |id: u32| -> Result<RawDirectoryEntry, String> {
        let id_usize = usize::try_from(id)
            .map_err(|_| format!("CFB: directory entry id {id} is out of range"))?;
        if id_usize >= entry_count {
            return Err(format!(
                "CFB: directory entry id {id} is out of range (entries: {entry_count})"
            ));
        }
        let offset = id_usize
            .checked_mul(entry_bytes)
            .ok_or_else(|| "CFB: directory entry offset overflow".to_string())?;
        let sector_index = offset / header.sector_size;
        let in_sector = offset % header.sector_size;
        let sector_id = directory_chain
            .get(sector_index)
            .copied()
            .ok_or_else(|| "CFB: directory chain is shorter than expected".to_string())?;
        let sector = sector_slice(bytes, header, sector_id, "directory")?;
        let end = in_sector
            .checked_add(entry_bytes)
            .ok_or_else(|| "CFB: directory entry slice overflow".to_string())?;
        let bytes = sector
            .get(in_sector..end)
            .ok_or_else(|| "CFB: directory entry crosses a sector boundary".to_string())?;
        parse_raw_entry(bytes, header.major_version)
    };

    let root_raw = raw_entry(0)?;
    if root_raw.kind != CfbEntryKind::Root {
        return Err("CFB: directory entry 0 is not the root storage".to_string());
    }
    if root_raw.size > MAX_STREAM_BYTES {
        return Err(format!(
            "CFB: mini stream size {} exceeds limit of {MAX_STREAM_BYTES} bytes",
            root_raw.size
        ));
    }
    let root_start_sector = root_raw.start_sector;
    let root_size = root_raw.size;
    let root_info = raw_to_entry(0, root_raw.clone(), "Root Entry".to_string(), 0)?;
    let mut entries = Vec::new();
    entries.push(root_info);

    let mut visited = HashSet::new();
    visited.insert(0u32);
    let mut stack: Vec<(u32, String, usize, usize)> = Vec::new();
    if root_raw.child != NOSTREAM {
        push_directory_node(&mut stack, root_raw.child, "Root Entry".to_string(), 0, 1)?;
    }

    while let Some((id, parent_path, storage_depth, tree_depth)) = stack.pop() {
        if tree_depth > MAX_TREE_DEPTH || storage_depth > MAX_TREE_DEPTH {
            return Err(format!(
                "CFB: directory tree depth exceeds limit of {MAX_TREE_DEPTH}"
            ));
        }
        if !visited.insert(id) {
            return Err(format!(
                "CFB: directory tree cycle or duplicate reference at entry {id}"
            ));
        }
        if entries.len() >= MAX_DIRECTORY_ENTRIES {
            return Err(format!(
                "CFB: directory entry count exceeds limit of {MAX_DIRECTORY_ENTRIES}"
            ));
        }
        let raw = raw_entry(id)?;
        if !matches!(raw.kind, CfbEntryKind::Storage | CfbEntryKind::Stream) {
            return Err(format!(
                "CFB: directory entry {id} has invalid object type for a referenced entry"
            ));
        }
        if raw.size > MAX_STREAM_BYTES {
            return Err(format!(
                "CFB: stream '{}' size {} exceeds limit of {MAX_STREAM_BYTES} bytes",
                raw.name, raw.size
            ));
        }
        let path = format!("{parent_path}/{}", raw.name);
        let entry = raw_to_entry(id, raw.clone(), path.clone(), storage_depth)?;
        entries.push(entry);

        if raw.right != NOSTREAM {
            push_directory_node(
                &mut stack,
                raw.right,
                parent_path.clone(),
                storage_depth,
                tree_depth + 1,
            )?;
        }
        if raw.left != NOSTREAM {
            push_directory_node(
                &mut stack,
                raw.left,
                parent_path.clone(),
                storage_depth,
                tree_depth + 1,
            )?;
        }
        if raw.kind == CfbEntryKind::Storage && raw.child != NOSTREAM {
            push_directory_node(&mut stack, raw.child, path, storage_depth + 1, 1)?;
        }
    }

    if entries.len() > 1 {
        let root = entries.remove(0);
        entries.sort_by(|left, right| {
            left.path
                .cmp(&right.path)
                .then_with(|| left.id.cmp(&right.id))
        });
        entries.insert(0, root);
    }
    Ok((entries, root_start_sector, root_size))
}

fn push_directory_node(
    stack: &mut Vec<(u32, String, usize, usize)>,
    id: u32,
    parent_path: String,
    storage_depth: usize,
    tree_depth: usize,
) -> Result<(), String> {
    if id == NOSTREAM {
        return Ok(());
    }
    if id >= MAXREGSECT {
        return Err(format!("CFB: invalid directory entry reference 0x{id:08X}"));
    }
    stack.push((id, parent_path, storage_depth, tree_depth));
    Ok(())
}

fn parse_raw_entry(bytes: &[u8], major_version: u16) -> Result<RawDirectoryEntry, String> {
    if bytes.len() < 128 {
        return Err("CFB: truncated directory entry".to_string());
    }
    let name_len_bytes = u16::from_le_bytes([bytes[64], bytes[65]]) as usize;
    if !(2..=64).contains(&name_len_bytes) || !name_len_bytes.is_multiple_of(2) {
        return Err(format!(
            "CFB: invalid directory entry name length {name_len_bytes}"
        ));
    }
    let units_count = name_len_bytes / 2;
    let mut units = Vec::with_capacity(units_count.saturating_sub(1));
    for index in 0..units_count {
        let offset = index * 2;
        let unit = u16::from_le_bytes([bytes[offset], bytes[offset + 1]]);
        if index + 1 == units_count {
            if unit != 0 {
                return Err("CFB: directory entry name is not null terminated".to_string());
            }
        } else {
            if unit == 0 {
                return Err("CFB: directory entry name contains an embedded NUL".to_string());
            }
            units.push(unit);
        }
    }
    let name = String::from_utf16(&units)
        .map_err(|_| "CFB: directory entry name is invalid UTF-16".to_string())?;
    let kind = match bytes[66] {
        0 => CfbEntryKind::Unknown,
        1 => CfbEntryKind::Storage,
        2 => CfbEntryKind::Stream,
        5 => CfbEntryKind::Root,
        other => {
            return Err(format!(
                "CFB: directory entry has unknown object type {other}"
            ));
        }
    };
    let left = u32::from_le_bytes([bytes[68], bytes[69], bytes[70], bytes[71]]);
    let right = u32::from_le_bytes([bytes[72], bytes[73], bytes[74], bytes[75]]);
    let child = u32::from_le_bytes([bytes[76], bytes[77], bytes[78], bytes[79]]);
    let mut clsid = [0u8; 16];
    if let Some(source) = bytes.get(80..96) {
        clsid.copy_from_slice(source);
    } else {
        return Err("CFB: truncated directory CLSID".to_string());
    }
    let state_bits = u32::from_le_bytes([bytes[96], bytes[97], bytes[98], bytes[99]]);
    let creation_time = u64::from_le_bytes([
        bytes[100], bytes[101], bytes[102], bytes[103], bytes[104], bytes[105], bytes[106],
        bytes[107],
    ]);
    let modified_time = u64::from_le_bytes([
        bytes[108], bytes[109], bytes[110], bytes[111], bytes[112], bytes[113], bytes[114],
        bytes[115],
    ]);
    let start_sector = u32::from_le_bytes([bytes[116], bytes[117], bytes[118], bytes[119]]);
    let size_low = u32::from_le_bytes([bytes[120], bytes[121], bytes[122], bytes[123]]);
    let size_high = u32::from_le_bytes([bytes[124], bytes[125], bytes[126], bytes[127]]);
    let size = if major_version == 3 {
        u64::from(size_low)
    } else {
        (u64::from(size_high) << 32) | u64::from(size_low)
    };
    Ok(RawDirectoryEntry {
        name,
        kind,
        left,
        right,
        child,
        start_sector,
        size,
        clsid,
        state_bits,
        creation_time,
        modified_time,
    })
}

fn raw_to_entry(
    id: u32,
    raw: RawDirectoryEntry,
    path: String,
    depth: usize,
) -> Result<CfbEntry, String> {
    let clsid_string = format_clsid(&raw.clsid);
    Ok(CfbEntry {
        id,
        name: raw.name,
        path,
        kind: raw.kind,
        size: raw.size,
        start_sector: raw.start_sector,
        clsid: raw.clsid,
        clsid_string,
        state_bits: raw.state_bits,
        creation_time: raw.creation_time,
        modified_time: raw.modified_time,
        depth,
    })
}

fn parse_fat_sector_entry(fat: &[u32], sector: u32, label: &str) -> Result<u32, String> {
    let index = usize::try_from(sector)
        .map_err(|_| format!("CFB: {label}: sector index exceeds addressable memory"))?;
    fat.get(index)
        .copied()
        .ok_or_else(|| format!("CFB: {label}: sector {sector} is outside the FAT"))
}

fn collect_chain_full(
    header: &Header,
    fat: &[u32],
    start: u32,
    max_sectors: usize,
    label: &str,
) -> Result<Vec<u32>, String> {
    if start == ENDOFCHAIN {
        return Ok(Vec::new());
    }
    if max_sectors == 0 {
        return Err(format!("CFB: {label}: sector limit is zero"));
    }
    let mut chain = Vec::new();
    let mut seen = HashSet::new();
    let mut current = start;
    loop {
        if chain.len() >= max_sectors {
            return Err(format!(
                "CFB: {label}: sector chain exceeds limit of {max_sectors} sectors"
            ));
        }
        if current >= MAXREGSECT {
            return Err(format!(
                "CFB: {label}: invalid or special sector reference 0x{current:08X}"
            ));
        }
        let index = usize::try_from(current)
            .map_err(|_| format!("CFB: {label}: sector index exceeds addressable memory"))?;
        if index >= header.sector_count {
            return Err(format!(
                "CFB: {label}: sector {current} is outside the file (sectors: {})",
                header.sector_count
            ));
        }
        if !seen.insert(current) {
            return Err(format!(
                "CFB: {label}: sector chain cycle at sector {current}"
            ));
        }
        chain.push(current);
        let next = parse_fat_sector_entry(fat, current, label)?;
        if next == ENDOFCHAIN {
            break;
        }
        if matches!(next, FREESECT | FATSECT | DIFSECT) {
            return Err(format!(
                "CFB: {label}: FAT entry for sector {current} is a special marker 0x{next:08X}"
            ));
        }
        current = next;
    }
    Ok(chain)
}

fn collect_chain_exact(
    header: &Header,
    fat: &[u32],
    start: u32,
    needed: usize,
    label: &str,
) -> Result<Vec<u32>, String> {
    if needed == 0 {
        return Ok(Vec::new());
    }
    if start >= MAXREGSECT {
        return Err(format!(
            "CFB: {label}: invalid or special start sector 0x{start:08X}"
        ));
    }
    if needed > MAX_SECTORS {
        return Err(format!(
            "CFB: {label}: required sector count {needed} exceeds limit of {MAX_SECTORS}"
        ));
    }
    let mut chain = Vec::with_capacity(needed.min(4096));
    let mut seen = HashSet::new();
    let mut current = start;
    for index in 0..needed {
        if current >= MAXREGSECT {
            return Err(format!(
                "CFB: {label}: invalid or special sector reference 0x{current:08X}"
            ));
        }
        let sector_index = usize::try_from(current)
            .map_err(|_| format!("CFB: {label}: sector index exceeds addressable memory"))?;
        if sector_index >= header.sector_count {
            return Err(format!(
                "CFB: {label}: sector {current} is outside the file (sectors: {})",
                header.sector_count
            ));
        }
        if !seen.insert(current) {
            return Err(format!("CFB: {label}: FAT chain cycle at sector {current}"));
        }
        chain.push(current);
        if index + 1 < needed {
            let next = parse_fat_sector_entry(fat, current, label)?;
            if next == ENDOFCHAIN {
                return Err(format!(
                    "CFB: {label}: FAT chain ends before the declared size"
                ));
            }
            current = next;
        }
    }
    Ok(chain)
}

fn read_regular_stream(
    bytes: &[u8],
    header: &Header,
    fat: &[u32],
    start: u32,
    size: u64,
    label: &str,
) -> Result<Vec<u8>, String> {
    let sector_size =
        u64::try_from(header.sector_size).map_err(|_| "CFB: invalid sector size".to_string())?;
    let needed_u64 = size.div_ceil(sector_size);
    let needed = usize::try_from(needed_u64)
        .map_err(|_| format!("CFB: {label}: stream size exceeds addressable memory"))?;
    let chain = collect_chain_exact(header, fat, start, needed, label)?;
    let size_usize = usize::try_from(size)
        .map_err(|_| format!("CFB: {label}: stream size exceeds addressable memory"))?;
    let mut data = Vec::with_capacity(size_usize.min(MAX_STREAM_BYTES as usize));
    let mut remaining = size_usize;
    for sector_id in chain {
        if remaining == 0 {
            break;
        }
        let sector = sector_slice(bytes, header, sector_id, label)?;
        let take = remaining.min(sector.len());
        let chunk = sector
            .get(..take)
            .ok_or_else(|| format!("CFB: {label}: truncated sector data"))?;
        data.extend_from_slice(chunk);
        remaining -= take;
    }
    if remaining != 0 {
        return Err(format!(
            "CFB: {label}: stream is truncated ({remaining} bytes missing)"
        ));
    }
    Ok(data)
}

fn validate_regular_sector(sector: u32, sector_count: usize, label: &str) -> Result<(), String> {
    if sector >= MAXREGSECT {
        return Err(format!(
            "CFB: {label}: invalid or special sector reference 0x{sector:08X}"
        ));
    }
    let index = usize::try_from(sector)
        .map_err(|_| format!("CFB: {label}: sector index exceeds addressable memory"))?;
    if index >= sector_count {
        return Err(format!(
            "CFB: {label}: sector {sector} is outside the file (sectors: {sector_count})"
        ));
    }
    Ok(())
}

fn sector_slice<'a>(
    bytes: &'a [u8],
    header: &Header,
    sector: u32,
    label: &str,
) -> Result<&'a [u8], String> {
    validate_regular_sector(sector, header.sector_count, label)?;
    let index = usize::try_from(sector)
        .map_err(|_| format!("CFB: {label}: sector index exceeds addressable memory"))?;
    let offset = index
        .checked_mul(header.sector_size)
        .and_then(|offset| header.header_size.checked_add(offset))
        .ok_or_else(|| format!("CFB: {label}: sector offset overflow"))?;
    let end = offset
        .checked_add(header.sector_size)
        .ok_or_else(|| format!("CFB: {label}: sector end overflow"))?;
    bytes
        .get(offset..end)
        .ok_or_else(|| format!("CFB: {label}: sector {sector} is truncated"))
}

fn read_u16(bytes: &[u8], offset: usize, label: &str) -> Result<u16, String> {
    let end = offset
        .checked_add(2)
        .ok_or_else(|| format!("CFB: {label}: offset overflow"))?;
    let raw: [u8; 2] = bytes
        .get(offset..end)
        .ok_or_else(|| format!("CFB: {label}: truncated"))?
        .try_into()
        .map_err(|_| format!("CFB: {label}: truncated"))?;
    Ok(u16::from_le_bytes(raw))
}

fn read_u32(bytes: &[u8], offset: usize, label: &str) -> Result<u32, String> {
    let end = offset
        .checked_add(4)
        .ok_or_else(|| format!("CFB: {label}: offset overflow"))?;
    let raw: [u8; 4] = bytes
        .get(offset..end)
        .ok_or_else(|| format!("CFB: {label}: truncated"))?
        .try_into()
        .map_err(|_| format!("CFB: {label}: truncated"))?;
    Ok(u32::from_le_bytes(raw))
}

fn format_clsid(clsid: &[u8; 16]) -> String {
    let data1 = u32::from_le_bytes([clsid[0], clsid[1], clsid[2], clsid[3]]);
    let data2 = u16::from_le_bytes([clsid[4], clsid[5]]);
    let data3 = u16::from_le_bytes([clsid[6], clsid[7]]);
    let mut out = String::new();
    let _ = write!(
        out,
        "{{{data1:08X}-{data2:04X}-{data3:04X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}}}",
        clsid[8], clsid[9], clsid[10], clsid[11], clsid[12], clsid[13], clsid[14], clsid[15]
    );
    out
}

/// Formats a Windows FILETIME (100 ns ticks since 1601-01-01 UTC) as ISO-8601.
pub(crate) fn filetime_to_iso(filetime: u64) -> Option<String> {
    if filetime == 0 {
        return None;
    }
    let ticks = i128::from(filetime);
    let unix_seconds = ticks / 10_000_000 - 11_644_473_600i128;
    let unix_seconds = i64::try_from(unix_seconds).ok()?;
    let days = unix_seconds.div_euclid(86_400);
    let seconds_in_day = unix_seconds.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    if !(1..=9999).contains(&year) {
        return None;
    }
    let hour = seconds_in_day / 3600;
    let minute = (seconds_in_day % 3600) / 60;
    let second = seconds_in_day % 60;
    Some(format!(
        "{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z"
    ))
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    let year = y + if month <= 2 { 1 } else { 0 };
    (year, month, day)
}

#[cfg(test)]
#[path = "../../tests/unit/diff/cfb.rs"]
pub(crate) mod tests;
