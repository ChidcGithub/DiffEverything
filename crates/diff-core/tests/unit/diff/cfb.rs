//! Unit tests for the bounded CFB/OLE2 container reader and synthetic fixtures.
use super::*;

const ENDOFCHAIN_U32: u32 = 0xFFFF_FFFE;
const FREESECT_U32: u32 = 0xFFFF_FFFF;
const NOSTREAM_U32: u32 = 0xFFFF_FFFF;

#[derive(Clone)]
enum FixtureNode {
    Storage(Vec<(String, FixtureNode)>),
    Stream(Vec<u8>),
}

#[derive(Clone)]
struct RawFixtureEntry {
    name: String,
    kind: u8,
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

impl RawFixtureEntry {
    fn empty(name: &str, kind: u8) -> Self {
        Self {
            name: name.to_string(),
            kind,
            left: NOSTREAM_U32,
            right: NOSTREAM_U32,
            child: NOSTREAM_U32,
            start_sector: ENDOFCHAIN_U32,
            size: 0,
            clsid: [0; 16],
            state_bits: 0,
            creation_time: 0,
            modified_time: 0,
        }
    }

    fn encode(&self) -> [u8; 128] {
        let mut bytes = [0u8; 128];
        let units: Vec<u16> = self.name.encode_utf16().take(31).collect();
        for (index, unit) in units.iter().enumerate() {
            let offset = index * 2;
            let raw = unit.to_le_bytes();
            bytes[offset] = raw[0];
            bytes[offset + 1] = raw[1];
        }
        let name_len = ((units.len() + 1) * 2) as u16;
        bytes[64..66].copy_from_slice(&name_len.to_le_bytes());
        bytes[66] = self.kind;
        bytes[67] = 1;
        bytes[68..72].copy_from_slice(&self.left.to_le_bytes());
        bytes[72..76].copy_from_slice(&self.right.to_le_bytes());
        bytes[76..80].copy_from_slice(&self.child.to_le_bytes());
        bytes[80..96].copy_from_slice(&self.clsid);
        bytes[96..100].copy_from_slice(&self.state_bits.to_le_bytes());
        bytes[100..108].copy_from_slice(&self.creation_time.to_le_bytes());
        bytes[108..116].copy_from_slice(&self.modified_time.to_le_bytes());
        bytes[116..120].copy_from_slice(&self.start_sector.to_le_bytes());
        let size_low = (self.size & 0xFFFF_FFFF) as u32;
        let size_high = (self.size >> 32) as u32;
        bytes[120..124].copy_from_slice(&size_low.to_le_bytes());
        bytes[124..128].copy_from_slice(&size_high.to_le_bytes());
        bytes
    }
}

fn insert_fixture_path(children: &mut Vec<(String, FixtureNode)>, parts: &[&str], data: &[u8]) {
    if parts.len() == 1 {
        if let Some(slot) = children.iter_mut().find(|(name, _)| name == parts[0]) {
            slot.1 = FixtureNode::Stream(data.to_vec());
        } else {
            children.push((parts[0].to_string(), FixtureNode::Stream(data.to_vec())));
        }
        return;
    }
    let index = match children.iter().position(|(name, _)| name == parts[0]) {
        Some(index) => index,
        None => {
            children.push((parts[0].to_string(), FixtureNode::Storage(Vec::new())));
            children.len() - 1
        }
    };
    if let FixtureNode::Storage(sub) = &mut children[index].1 {
        insert_fixture_path(sub, &parts[1..], data);
    }
}

fn flatten_fixture_children(
    children: &[(String, FixtureNode)],
    entries: &mut Vec<RawFixtureEntry>,
    stream_data: &mut Vec<Option<Vec<u8>>>,
    next_id: &mut u32,
) -> u32 {
    let mut ids = Vec::new();
    for (name, node) in children {
        let id = *next_id;
        *next_id = next_id.saturating_add(1);
        entries.push(RawFixtureEntry::empty(name, 1));
        stream_data.push(None);
        let index = id as usize;
        match node {
            FixtureNode::Storage(sub) => {
                let child = flatten_fixture_children(sub, entries, stream_data, next_id);
                entries[index].kind = 1;
                entries[index].child = child;
            }
            FixtureNode::Stream(data) => {
                entries[index].kind = 2;
                entries[index].size = data.len() as u64;
                stream_data[index] = Some(data.clone());
            }
        }
        ids.push(id);
    }
    for pair in ids.windows(2) {
        entries[pair[0] as usize].right = pair[1];
    }
    ids.first().copied().unwrap_or(NOSTREAM_U32)
}

fn allocate_fixture_blocks(
    sectors: &mut Vec<Vec<u8>>,
    fat_entries: &mut Vec<u32>,
    data: &[u8],
    sector_size: usize,
) -> u32 {
    if data.is_empty() {
        return ENDOFCHAIN_U32;
    }
    let first = sectors.len() as u32;
    let count = data.len().div_ceil(sector_size);
    for index in 0..count {
        let start = index * sector_size;
        let end = (start + sector_size).min(data.len());
        let mut block = vec![0u8; sector_size];
        if let Some(chunk) = data.get(start..end) {
            block[..chunk.len()].copy_from_slice(chunk);
        }
        let sector_id = sectors.len() as u32;
        sectors.push(block);
        fat_entries.push(if index + 1 < count {
            sector_id + 1
        } else {
            ENDOFCHAIN_U32
        });
    }
    first
}

/// Build a valid synthetic CFB container (version 3 or 4) for tests.
pub(crate) fn build_cfb_version(streams: &[(&str, &[u8])], major_version: u16) -> Vec<u8> {
    let sector_size = if major_version == 4 {
        4096usize
    } else {
        512usize
    };
    let sector_shift: u16 = if major_version == 4 { 12 } else { 9 };
    let mut root_children = Vec::new();
    for (path, data) in streams {
        let parts: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
        if !parts.is_empty() {
            insert_fixture_path(&mut root_children, &parts, data);
        }
    }

    let mut entries = vec![RawFixtureEntry::empty("Root Entry", 5)];
    let mut stream_data: Vec<Option<Vec<u8>>> = vec![None];
    let mut next_id = 1u32;
    let root_child =
        flatten_fixture_children(&root_children, &mut entries, &mut stream_data, &mut next_id);
    entries[0].child = root_child;
    entries[0].clsid = [
        0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF,
        0x01,
    ];
    entries[0].creation_time = 132_000_000_000_000_000;
    entries[0].modified_time = 132_000_000_000_000_001;
    for entry in entries.iter_mut().skip(1) {
        entry.clsid = [0xAB; 16];
        entry.creation_time = 132_000_000_000_000_002;
        entry.modified_time = 132_000_000_000_000_003;
        entry.state_bits = 0x1234_5678;
    }

    let mut mini_stream: Vec<u8> = Vec::new();
    let mut mini_fat: Vec<u32> = Vec::new();
    for (id, entry) in entries.iter_mut().enumerate().skip(1) {
        if entry.kind != 2 {
            continue;
        }
        let Some(data) = stream_data.get(id).cloned().flatten() else {
            continue;
        };
        entry.size = data.len() as u64;
        if data.is_empty() {
            entry.start_sector = ENDOFCHAIN_U32;
        } else if data.len() < 4096 {
            let chunks = data.len().div_ceil(64);
            let start_mini = mini_fat.len() as u32;
            entry.start_sector = start_mini;
            for index in 0..chunks {
                let mini_index = start_mini + index as u32;
                mini_fat.push(if index + 1 < chunks {
                    mini_index + 1
                } else {
                    ENDOFCHAIN_U32
                });
            }
            let start = index_to_usize(entry.start_sector) * 64;
            mini_stream.resize(start + chunks * 64, 0);
            if let Some(slot) = mini_stream.get_mut(start..start + data.len()) {
                slot.copy_from_slice(&data);
            }
        }
    }

    let mut sectors: Vec<Vec<u8>> = Vec::new();
    let mut fat_entries: Vec<u32> = Vec::new();
    if mini_stream.is_empty() {
        entries[0].start_sector = ENDOFCHAIN_U32;
        entries[0].size = 0;
    } else {
        entries[0].size = mini_stream.len() as u64;
        entries[0].start_sector =
            allocate_fixture_blocks(&mut sectors, &mut fat_entries, &mini_stream, sector_size);
    }

    let mut first_mini_fat = ENDOFCHAIN_U32;
    let mut num_mini_fat = 0u32;
    if !mini_fat.is_empty() {
        let mut bytes = Vec::with_capacity(mini_fat.len() * 4);
        for entry in &mini_fat {
            bytes.extend_from_slice(&entry.to_le_bytes());
        }
        let needed_bytes = bytes.len().div_ceil(sector_size) * sector_size;
        bytes.resize(needed_bytes, 0);
        num_mini_fat = (needed_bytes / sector_size) as u32;
        first_mini_fat =
            allocate_fixture_blocks(&mut sectors, &mut fat_entries, &bytes, sector_size);
    }

    for (id, entry) in entries.iter_mut().enumerate().skip(1) {
        if entry.kind != 2 {
            continue;
        }
        let Some(data) = stream_data.get(id).cloned().flatten() else {
            continue;
        };
        if data.len() >= 4096 {
            entry.size = data.len() as u64;
            entry.start_sector =
                allocate_fixture_blocks(&mut sectors, &mut fat_entries, &data, sector_size);
        }
    }

    let mut directory_bytes = Vec::with_capacity(entries.len() * 128);
    for entry in &entries {
        directory_bytes.extend_from_slice(&entry.encode());
    }
    let directory_needed = directory_bytes.len().div_ceil(sector_size) * sector_size;
    directory_bytes.resize(directory_needed, 0);
    let first_dir_sector = allocate_fixture_blocks(
        &mut sectors,
        &mut fat_entries,
        &directory_bytes,
        sector_size,
    );

    let entries_per_fat = sector_size / 4;
    let data_sectors = sectors.len();
    let mut num_fat_sectors = 1usize;
    loop {
        let total = data_sectors + num_fat_sectors;
        let needed = total.div_ceil(entries_per_fat);
        if needed == num_fat_sectors {
            break;
        }
        num_fat_sectors = needed;
    }
    let first_fat_sector = data_sectors as u32;
    fat_entries.extend(std::iter::repeat_n(0xFFFF_FFFD, num_fat_sectors));
    let fat_len = num_fat_sectors * entries_per_fat;
    fat_entries.resize(fat_len, FREESECT_U32);
    for fat_index in 0..num_fat_sectors {
        let start = fat_index * entries_per_fat;
        let end = start + entries_per_fat;
        let mut block = vec![0u8; sector_size];
        if let Some(slice) = fat_entries.get(start..end) {
            for (index, entry) in slice.iter().enumerate() {
                let offset = index * 4;
                block[offset..offset + 4].copy_from_slice(&entry.to_le_bytes());
            }
        }
        sectors.push(block);
    }

    let mut header = vec![0u8; sector_size];
    header[..8].copy_from_slice(&CFB_SIGNATURE);
    header[0x18..0x1A].copy_from_slice(&0x003Eu16.to_le_bytes());
    header[0x1A..0x1C].copy_from_slice(&major_version.to_le_bytes());
    header[0x1C..0x1E].copy_from_slice(&0xFFFEu16.to_le_bytes());
    header[0x1E..0x20].copy_from_slice(&sector_shift.to_le_bytes());
    header[0x20..0x22].copy_from_slice(&6u16.to_le_bytes());
    header[0x2C..0x30].copy_from_slice(&(num_fat_sectors as u32).to_le_bytes());
    header[0x30..0x34].copy_from_slice(&first_dir_sector.to_le_bytes());
    header[0x38..0x3C].copy_from_slice(&4096u32.to_le_bytes());
    header[0x3C..0x40].copy_from_slice(&first_mini_fat.to_le_bytes());
    header[0x40..0x44].copy_from_slice(&num_mini_fat.to_le_bytes());
    header[0x44..0x48].copy_from_slice(&ENDOFCHAIN_U32.to_le_bytes());
    header[0x48..0x4C].copy_from_slice(&0u32.to_le_bytes());
    for index in 0..109usize {
        let value = if index < num_fat_sectors {
            first_fat_sector + index as u32
        } else {
            FREESECT_U32
        };
        let offset = 0x4C + index * 4;
        header[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }
    let mut output = header;
    for sector in sectors {
        output.extend_from_slice(&sector);
    }
    output
}

fn index_to_usize(value: u32) -> usize {
    usize::try_from(value).unwrap_or(0)
}

pub(crate) fn build_cfb(streams: &[(&str, &[u8])]) -> Vec<u8> {
    build_cfb_version(streams, 3)
}

#[test]
fn reads_mini_and_regular_streams_with_metadata() {
    let regular: Vec<u8> = (0..5000u32).map(|value| (value % 251) as u8).collect();
    let bytes = build_cfb(&[
        ("Subject", b"hello mini".as_slice()),
        ("Storage/Nested", b"nested data".as_slice()),
        ("Big", regular.as_slice()),
        ("Empty", b"".as_slice()),
    ]);
    let cfb = Cfb::parse(&bytes).expect("valid CFB");
    assert_eq!(cfb.major_version(), 3);
    assert_eq!(cfb.sector_size(), 512);
    let root = cfb.find_entry("Root Entry").expect("root");
    assert_eq!(root.kind, CfbEntryKind::Root);
    assert_eq!(root.clsid_string, "{44332211-6655-8877-99AA-BBCCDDEEFF01}");
    assert_eq!(root.creation_time, 132_000_000_000_000_000);
    assert_eq!(
        cfb.find_entry("Root Entry/Subject").expect("subject").size,
        10
    );
    let storage = cfb.find_entry("Root Entry/Storage").expect("storage entry");
    assert_eq!(storage.kind, CfbEntryKind::Storage);
    assert_eq!(
        storage.clsid_string,
        "{ABABABAB-ABAB-ABAB-ABAB-ABABABABABAB}"
    );
    assert_eq!(storage.state_bits, 0x1234_5678);
    assert_eq!(storage.modified_time, 132_000_000_000_000_003);

    assert_eq!(cfb.read_stream("Subject").expect("subject"), b"hello mini");
    assert_eq!(
        cfb.read_stream("Root Entry/Storage/Nested")
            .expect("nested"),
        b"nested data"
    );
    assert_eq!(cfb.read_stream("Big").expect("regular"), regular);
    assert!(cfb.read_stream("Empty").expect("empty").is_empty());
    assert!(cfb.read_stream_bounded("Big", 100).is_err());
    assert_eq!(cfb.streams().count(), 4);
    assert_eq!(cfb.storages().count(), 1);
}

#[test]
fn reads_version_4_container() {
    let large = vec![0x5Au8; 5000];
    let bytes = build_cfb_version(
        &[
            ("Small", b"version four mini".as_slice()),
            ("Large", large.as_slice()),
        ],
        4,
    );
    let cfb = Cfb::parse(&bytes).expect("valid v4 CFB");
    assert_eq!(cfb.major_version(), 4);
    assert_eq!(cfb.sector_size(), 4096);
    assert_eq!(
        cfb.read_stream("Small").expect("small"),
        b"version four mini"
    );
    assert!(
        cfb.read_stream("Large")
            .expect("large")
            .iter()
            .all(|byte| *byte == 0x5A)
    );
}

#[test]
fn rejects_invalid_header_fields() {
    let valid = build_cfb(&[("A", b"abc")]);
    assert!(Cfb::parse(&valid).is_ok());
    let mut bad = valid.clone();
    bad[0] ^= 0xFF;
    assert!(Cfb::parse(&bad).is_err());

    let mut bad = valid.clone();
    bad[0x1A..0x1C].copy_from_slice(&5u16.to_le_bytes());
    assert!(Cfb::parse(&bad).is_err());

    let mut bad = valid.clone();
    bad[0x1E..0x20].copy_from_slice(&10u16.to_le_bytes());
    assert!(Cfb::parse(&bad).is_err());

    let mut bad = valid.clone();
    bad[0x20..0x22].copy_from_slice(&7u16.to_le_bytes());
    assert!(Cfb::parse(&bad).is_err());

    let mut bad = valid.clone();
    bad[0x38..0x3C].copy_from_slice(&512u32.to_le_bytes());
    assert!(Cfb::parse(&bad).is_err());

    assert!(Cfb::parse(&valid[..100]).is_err());
}

#[test]
fn detects_directory_and_fat_cycles() {
    let bytes = build_cfb(&[("One", b"one"), ("Two", b"two")]);
    let first_dir = u32::from_le_bytes([bytes[0x30], bytes[0x31], bytes[0x32], bytes[0x33]]);
    let dir_offset = 512 + index_to_usize(first_dir) * 512;
    let mut cycle = bytes.clone();
    // Entry 1's right sibling points back to itself.
    cycle[dir_offset + 128 + 72..dir_offset + 128 + 76].copy_from_slice(&1u32.to_le_bytes());
    let error = Cfb::parse(&cycle).expect_err("directory cycle must fail");
    assert!(
        error.contains("cycle") || error.contains("duplicate"),
        "{error}"
    );

    let large = vec![0x33u8; 5000];
    let bytes = build_cfb(&[("Large", large.as_slice())]);
    let first_dir = u32::from_le_bytes([bytes[0x30], bytes[0x31], bytes[0x32], bytes[0x33]]);
    let dir_offset = 512 + index_to_usize(first_dir) * 512;
    let start_sector = u32::from_le_bytes([
        bytes[dir_offset + 128 + 116],
        bytes[dir_offset + 128 + 117],
        bytes[dir_offset + 128 + 118],
        bytes[dir_offset + 128 + 119],
    ]);
    let fat_sector = u32::from_le_bytes([bytes[0x4C], bytes[0x4D], bytes[0x4E], bytes[0x4F]]);
    let fat_offset = 512 + index_to_usize(fat_sector) * 512 + index_to_usize(start_sector) * 4;
    let mut broken = bytes.clone();
    broken[fat_offset..fat_offset + 4].copy_from_slice(&start_sector.to_le_bytes());
    let cfb = Cfb::parse(&broken).expect("parse does not follow stream chains");
    let error = cfb.read_stream("Large").expect_err("FAT cycle must fail");
    assert!(error.contains("cycle"), "{error}");

    let small = vec![0xABu8; 200];
    let bytes = build_cfb(&[("Small", small.as_slice())]);
    let mini_fat_sector = u32::from_le_bytes([bytes[0x3C], bytes[0x3D], bytes[0x3E], bytes[0x3F]]);
    let mini_fat_offset = 512 + index_to_usize(mini_fat_sector) * 512;
    let mut broken = bytes.clone();
    broken[mini_fat_offset..mini_fat_offset + 4].copy_from_slice(&0u32.to_le_bytes());
    let cfb = Cfb::parse(&broken).expect("parse does not follow mini chains");
    let error = cfb
        .read_stream("Small")
        .expect_err("MiniFAT cycle must fail");
    assert!(error.contains("cycle"), "{error}");
}

#[test]
fn enforces_directory_depth_limit_and_truncation() {
    let names: Vec<String> = (0..300).map(|index| format!("S{index:03}")).collect();
    let empty: Vec<u8> = Vec::new();
    let streams: Vec<(&str, &[u8])> = names
        .iter()
        .map(|name| (name.as_str(), empty.as_slice()))
        .collect();
    let bytes = build_cfb(&streams);
    let error = Cfb::parse(&bytes).expect_err("sibling chain exceeds depth limit");
    assert!(
        error.contains("depth") || error.contains("limit"),
        "{error}"
    );

    let truncated = build_cfb(&[("A", b"abcdef")]);
    let mut short = truncated[..520].to_vec();
    assert!(Cfb::parse(&short).is_err());
    short.extend_from_slice(&[0u8; 10]);
    assert!(Cfb::parse(&short).is_err());
}

#[test]
fn filetime_formatting_is_deterministic() {
    // 1970-01-01T00:00:00Z in Windows FILETIME ticks.
    assert_eq!(
        filetime_to_iso(116_444_736_000_000_000).as_deref(),
        Some("1970-01-01T00:00:00Z")
    );
    assert_eq!(
        filetime_to_iso(132_000_000_000_000_000).as_deref(),
        Some("2019-04-17T18:40:00Z")
    );
    assert_eq!(filetime_to_iso(0), None);
}
