use diff_core::model::{DiffBody, DiffStatus};
use diff_core::{DiffEngine, DiffOptions};
use std::path::{Path, PathBuf};

const ENDOFCHAIN: u32 = 0xFFFF_FFFE;
const FREESECT: u32 = 0xFFFF_FFFF;
const NOSTREAM: u32 = 0xFFFF_FFFF;

fn engine() -> DiffEngine {
    DiffEngine::new(DiffOptions::default())
}

fn lazy_engine() -> DiffEngine {
    let mut options = DiffOptions::default();
    options.lazy = true;
    options.jobs = 1;
    DiffEngine::new(options)
}

#[derive(Clone)]
enum CfbNode {
    Storage(Vec<(String, CfbNode)>),
    Stream(Vec<u8>),
}

#[derive(Clone)]
struct RawEntry {
    name: String,
    kind: u8,
    left: u32,
    right: u32,
    child: u32,
    start: u32,
    size: u64,
}

impl RawEntry {
    fn new(name: &str, kind: u8) -> Self {
        Self {
            name: name.to_string(),
            kind,
            left: NOSTREAM,
            right: NOSTREAM,
            child: NOSTREAM,
            start: ENDOFCHAIN,
            size: 0,
        }
    }

    fn encode(&self) -> [u8; 128] {
        let mut bytes = [0u8; 128];
        for (index, unit) in self.name.encode_utf16().take(31).enumerate() {
            let offset = index * 2;
            let raw = unit.to_le_bytes();
            bytes[offset] = raw[0];
            bytes[offset + 1] = raw[1];
        }
        let units = self.name.encode_utf16().count().min(31) + 1;
        bytes[64..66].copy_from_slice(&((units * 2) as u16).to_le_bytes());
        bytes[66] = self.kind;
        bytes[67] = 1;
        bytes[68..72].copy_from_slice(&self.left.to_le_bytes());
        bytes[72..76].copy_from_slice(&self.right.to_le_bytes());
        bytes[76..80].copy_from_slice(&self.child.to_le_bytes());
        bytes[116..120].copy_from_slice(&self.start.to_le_bytes());
        let low = (self.size & 0xFFFF_FFFF) as u32;
        let high = (self.size >> 32) as u32;
        bytes[120..124].copy_from_slice(&low.to_le_bytes());
        bytes[124..128].copy_from_slice(&high.to_le_bytes());
        bytes
    }
}

fn insert_path(children: &mut Vec<(String, CfbNode)>, parts: &[&str], data: &[u8]) {
    if parts.len() == 1 {
        if let Some(slot) = children.iter_mut().find(|(name, _)| name == parts[0]) {
            slot.1 = CfbNode::Stream(data.to_vec());
        } else {
            children.push((parts[0].to_string(), CfbNode::Stream(data.to_vec())));
        }
        return;
    }
    let index = match children.iter().position(|(name, _)| name == parts[0]) {
        Some(index) => index,
        None => {
            children.push((parts[0].to_string(), CfbNode::Storage(Vec::new())));
            children.len() - 1
        }
    };
    if let CfbNode::Storage(sub) = &mut children[index].1 {
        insert_path(sub, &parts[1..], data);
    }
}

fn flatten(
    children: &[(String, CfbNode)],
    entries: &mut Vec<RawEntry>,
    streams: &mut Vec<Option<Vec<u8>>>,
    next_id: &mut u32,
) -> u32 {
    let mut ids = Vec::new();
    for (name, node) in children {
        let id = *next_id;
        *next_id += 1;
        entries.push(RawEntry::new(name, 1));
        streams.push(None);
        let index = id as usize;
        match node {
            CfbNode::Storage(sub) => {
                let child = flatten(sub, entries, streams, next_id);
                entries[index].child = child;
            }
            CfbNode::Stream(data) => {
                entries[index].kind = 2;
                entries[index].size = data.len() as u64;
                streams[index] = Some(data.clone());
            }
        }
        ids.push(id);
    }
    for pair in ids.windows(2) {
        entries[pair[0] as usize].right = pair[1];
    }
    ids.first().copied().unwrap_or(NOSTREAM)
}

fn allocate_blocks(sectors: &mut Vec<Vec<u8>>, fat: &mut Vec<u32>, data: &[u8]) -> u32 {
    if data.is_empty() {
        return ENDOFCHAIN;
    }
    let first = sectors.len() as u32;
    let count = data.len().div_ceil(512);
    for index in 0..count {
        let start = index * 512;
        let end = (start + 512).min(data.len());
        let mut block = vec![0u8; 512];
        if let Some(chunk) = data.get(start..end) {
            block[..chunk.len()].copy_from_slice(chunk);
        }
        let sector_id = sectors.len() as u32;
        sectors.push(block);
        fat.push(if index + 1 < count {
            sector_id + 1
        } else {
            ENDOFCHAIN
        });
    }
    first
}

fn build_cfb(streams: &[(&str, &[u8])]) -> Vec<u8> {
    let mut root_children = Vec::new();
    for (path, data) in streams {
        let parts: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
        if !parts.is_empty() {
            insert_path(&mut root_children, &parts, data);
        }
    }
    let mut entries = vec![RawEntry::new("Root Entry", 5)];
    let mut stream_data: Vec<Option<Vec<u8>>> = vec![None];
    let mut next_id = 1u32;
    let root_child = flatten(&root_children, &mut entries, &mut stream_data, &mut next_id);
    entries[0].child = root_child;

    let mut mini_stream = Vec::new();
    let mut mini_fat = Vec::new();
    for (id, entry) in entries.iter_mut().enumerate().skip(1) {
        if entry.kind != 2 {
            continue;
        }
        let Some(data) = stream_data.get(id).cloned().flatten() else {
            continue;
        };
        entry.size = data.len() as u64;
        if data.is_empty() || data.len() >= 4096 {
            continue;
        }
        let chunks = data.len().div_ceil(64);
        let start_mini = mini_fat.len() as u32;
        entry.start = start_mini;
        for index in 0..chunks {
            let current = start_mini + index as u32;
            mini_fat.push(if index + 1 < chunks {
                current + 1
            } else {
                ENDOFCHAIN
            });
        }
        let start = usize::try_from(start_mini).unwrap_or(0) * 64;
        mini_stream.resize(start + chunks * 64, 0);
        if let Some(slot) = mini_stream.get_mut(start..start + data.len()) {
            slot.copy_from_slice(&data);
        }
    }

    let mut sectors: Vec<Vec<u8>> = Vec::new();
    let mut fat_entries: Vec<u32> = Vec::new();
    if mini_stream.is_empty() {
        entries[0].start = ENDOFCHAIN;
        entries[0].size = 0;
    } else {
        entries[0].size = mini_stream.len() as u64;
        entries[0].start = allocate_blocks(&mut sectors, &mut fat_entries, &mini_stream);
    }

    let mut first_mini_fat = ENDOFCHAIN;
    let mut num_mini_fat = 0u32;
    if !mini_fat.is_empty() {
        let mut bytes = Vec::with_capacity(mini_fat.len() * 4);
        for entry in &mini_fat {
            bytes.extend_from_slice(&entry.to_le_bytes());
        }
        let padded = bytes.len().div_ceil(512) * 512;
        bytes.resize(padded, 0);
        num_mini_fat = (padded / 512) as u32;
        first_mini_fat = allocate_blocks(&mut sectors, &mut fat_entries, &bytes);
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
            entry.start = allocate_blocks(&mut sectors, &mut fat_entries, &data);
        }
    }

    let mut directory = Vec::with_capacity(entries.len() * 128);
    for entry in &entries {
        directory.extend_from_slice(&entry.encode());
    }
    let padded = directory.len().div_ceil(512) * 512;
    directory.resize(padded, 0);
    let first_dir = allocate_blocks(&mut sectors, &mut fat_entries, &directory);

    let data_sectors = sectors.len();
    let mut num_fat = 1usize;
    loop {
        let total = data_sectors + num_fat;
        let needed = total.div_ceil(128);
        if needed == num_fat {
            break;
        }
        num_fat = needed;
    }
    let first_fat = data_sectors as u32;
    fat_entries.extend(std::iter::repeat_n(0xFFFF_FFFD, num_fat));
    fat_entries.resize(num_fat * 128, FREESECT);
    for fat_index in 0..num_fat {
        let mut block = vec![0u8; 512];
        let start = fat_index * 128;
        if let Some(slice) = fat_entries.get(start..start + 128) {
            for (index, entry) in slice.iter().enumerate() {
                let offset = index * 4;
                block[offset..offset + 4].copy_from_slice(&entry.to_le_bytes());
            }
        }
        sectors.push(block);
    }

    let mut header = vec![0u8; 512];
    header[..8].copy_from_slice(&[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1]);
    header[0x18..0x1A].copy_from_slice(&0x003Eu16.to_le_bytes());
    header[0x1A..0x1C].copy_from_slice(&3u16.to_le_bytes());
    header[0x1C..0x1E].copy_from_slice(&0xFFFEu16.to_le_bytes());
    header[0x1E..0x20].copy_from_slice(&9u16.to_le_bytes());
    header[0x20..0x22].copy_from_slice(&6u16.to_le_bytes());
    header[0x2C..0x30].copy_from_slice(&(num_fat as u32).to_le_bytes());
    header[0x30..0x34].copy_from_slice(&first_dir.to_le_bytes());
    header[0x38..0x3C].copy_from_slice(&4096u32.to_le_bytes());
    header[0x3C..0x40].copy_from_slice(&first_mini_fat.to_le_bytes());
    header[0x40..0x44].copy_from_slice(&num_mini_fat.to_le_bytes());
    header[0x44..0x48].copy_from_slice(&ENDOFCHAIN.to_le_bytes());
    for index in 0..109usize {
        let value = if index < num_fat {
            first_fat + index as u32
        } else {
            FREESECT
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

fn utf16(value: &str) -> Vec<u8> {
    value
        .encode_utf16()
        .flat_map(|unit| unit.to_le_bytes())
        .collect()
}

fn msg_fixture(subject: &str, body: &str, attachment: &[u8]) -> Vec<u8> {
    build_cfb(&[
        ("__properties_version1.0", &[0u8; 32]),
        ("__substg1.0_001A001F", &utf16("IPM.Note")),
        ("__substg1.0_0037001F", &utf16(subject)),
        ("__substg1.0_0C1A001F", &utf16("Alice")),
        ("__substg1.0_0C1F001E", b"alice@example.com"),
        ("__substg1.0_1000001F", &utf16(body)),
        ("__substg1.0_1013001F", &utf16("<p>html</p>")),
        (
            "__recip_version1.0_#00000000/__substg1.0_5D01001F",
            &utf16("Bob"),
        ),
        (
            "__recip_version1.0_#00000000/__substg1.0_5D02001E",
            b"bob@example.com",
        ),
        (
            "__recip_version1.0_#00000000/__substg1.0_0C150003",
            &1i32.to_le_bytes(),
        ),
        (
            "__attach_version1.0_#00000000/__substg1.0_3704001F",
            &utf16("note.txt"),
        ),
        (
            "__attach_version1.0_#00000000/__substg1.0_37010003",
            &1i32.to_le_bytes(),
        ),
        (
            "__attach_version1.0_#00000000/__substg1.0_37050102",
            attachment,
        ),
    ])
}

fn msi_fixture(product: &str) -> Vec<u8> {
    let strings = ["Property", "Value", "ProductName", product];
    let mut pool = Vec::new();
    pool.extend_from_slice(&1252u16.to_le_bytes());
    pool.extend_from_slice(&0u16.to_le_bytes());
    let mut data = Vec::new();
    for text in strings {
        let bytes = text.as_bytes();
        pool.extend_from_slice(&(bytes.len() as u16).to_le_bytes());
        pool.extend_from_slice(&1u16.to_le_bytes());
        data.extend_from_slice(bytes);
    }
    let tables = 1u16.to_le_bytes().to_vec();
    let mut columns = Vec::new();
    // Column-major: row count 2, table Property; column 0 ids, column 1
    // encoded numbers, column 2 names, column 3 type values.
    columns.extend_from_slice(&1u16.to_le_bytes()); // Table ids: both Property
    columns.extend_from_slice(&1u16.to_le_bytes());
    columns.extend_from_slice(&(0x8000u16 + 1).to_le_bytes()); // Number 1
    columns.extend_from_slice(&(0x8000u16 + 2).to_le_bytes()); // Number 2
    columns.extend_from_slice(&1u16.to_le_bytes()); // Name: Property
    columns.extend_from_slice(&2u16.to_le_bytes()); // Name: Value
    columns.extend_from_slice(&(0x8000u16 + 0x2940).to_le_bytes()); // Type string key
    columns.extend_from_slice(&(0x8000u16 + 0x0940).to_le_bytes()); // Type string
    let mut property = Vec::new();
    property.extend_from_slice(&3u16.to_le_bytes());
    property.extend_from_slice(&4u16.to_le_bytes());
    build_cfb(&[
        ("_StringPool", pool.as_slice()),
        ("_StringData", data.as_slice()),
        ("_Tables", tables.as_slice()),
        ("_Columns", columns.as_slice()),
        ("Property", property.as_slice()),
    ])
}

fn doc_fixture(text: &str) -> Vec<u8> {
    let chars = text.len() as u32;
    let mut clx = Vec::new();
    clx.push(0x02);
    clx.extend_from_slice(&(4u32 * 2 + 8).to_le_bytes());
    clx.extend_from_slice(&0u32.to_le_bytes());
    clx.extend_from_slice(&chars.to_le_bytes());
    let fc = (0x200u32 * 2) | 0x4000_0000;
    clx.extend_from_slice(&[0, 0]);
    clx.extend_from_slice(&fc.to_le_bytes());
    clx.extend_from_slice(&[0, 0]);

    let mut word = vec![0u8; 0x200];
    word[0..2].copy_from_slice(&0xA5ECu16.to_le_bytes());
    word[2..4].copy_from_slice(&0x00C1u16.to_le_bytes());
    word[0x0A..0x0C].copy_from_slice(&0x0200u16.to_le_bytes());
    word[0x4C..0x50].copy_from_slice(&chars.to_le_bytes());
    word[0x98..0x9A].copy_from_slice(&93u16.to_le_bytes());
    word[0x1A2..0x1A6].copy_from_slice(&0u32.to_le_bytes());
    word[0x1A6..0x1AA].copy_from_slice(&(clx.len() as u32).to_le_bytes());
    word.extend_from_slice(text.as_bytes());
    build_cfb(&[
        ("WordDocument", word.as_slice()),
        ("1Table", clx.as_slice()),
    ])
}

fn ppt_record(rec_type: u16, instance: u16, container: bool, payload: &[u8]) -> Vec<u8> {
    let ver: u16 = if container { 0xF } else { 0 };
    let ver_instance = ((instance & 0x0FFF) << 4) | ver;
    let mut out = Vec::new();
    out.extend_from_slice(&ver_instance.to_le_bytes());
    out.extend_from_slice(&rec_type.to_le_bytes());
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(payload);
    out
}

fn ppt_fixture(slide_text: &str) -> Vec<u8> {
    let mut persist = Vec::new();
    persist.extend_from_slice(&1u32.to_le_bytes());
    persist.extend_from_slice(&0u32.to_le_bytes());
    persist.extend_from_slice(&1u32.to_le_bytes());
    persist.extend_from_slice(&256u32.to_le_bytes());
    persist.extend_from_slice(&0u32.to_le_bytes());
    let mut slide_list = ppt_record(1011, 0, false, &persist);
    slide_list.extend(ppt_record(4000, 0, false, &utf16(slide_text)));
    let slide_list_record = ppt_record(4080, 1, true, &slide_list);
    let document = ppt_record(1000, 0, true, &slide_list_record);
    build_cfb(&[("PowerPoint Document", document.as_slice())])
}

fn write_case(dir: &Path, stem: &str, extension: &str, bytes: &[u8]) -> PathBuf {
    let path = dir.join(format!("{stem}.{extension}"));
    std::fs::write(&path, bytes).expect("write fixture");
    path
}

#[test]
fn compares_ole_cfb_formats_semantically_and_lazily() {
    let dir = tempfile::tempdir().expect("tempdir");
    let cases = [
        (
            "message",
            "msg",
            "msg",
            "subject",
            msg_fixture("Old subject", "Old body", b"old attachment"),
            msg_fixture("New subject", "New body", b"new attachment"),
        ),
        (
            "installer",
            "msi",
            "msi",
            "Property",
            msi_fixture("OldProduct"),
            msi_fixture("NewProduct"),
        ),
        (
            "word",
            "doc",
            "doc",
            "text",
            doc_fixture("Old Word text"),
            doc_fixture("New Word text"),
        ),
        (
            "slides",
            "ppt",
            "ppt",
            "text",
            ppt_fixture("Old Slide"),
            ppt_fixture("New Slide"),
        ),
    ];
    for (stem, extension, expected_format, path_fragment, old_bytes, new_bytes) in cases {
        let old = write_case(dir.path(), &format!("old-{stem}"), extension, &old_bytes);
        let new = write_case(dir.path(), &format!("new-{stem}"), extension, &new_bytes);
        let report = engine().compare(&old, &new).expect("compare");
        assert_eq!(report.status, DiffStatus::Different, "{stem}");
        assert!(report.warnings.is_empty(), "{stem}: {:?}", report.warnings);
        match &report.root.body {
            DiffBody::Structured(diff) => {
                assert_eq!(diff.format, expected_format, "{stem}");
                assert!(
                    diff.changes
                        .iter()
                        .any(|change| change.path.contains(path_fragment)),
                    "{stem}: expected change containing {path_fragment}, got {:?}",
                    diff.changes
                        .iter()
                        .map(|change| &change.path)
                        .collect::<Vec<_>>()
                );
            }
            other => panic!("expected structured diff for {stem}, got {other:?}"),
        }
        let equal = engine().compare(&old, &old).expect("self compare");
        assert_eq!(equal.status, DiffStatus::Equal, "{stem} self compare");

        let lazy = lazy_engine().compare(&old, &new).expect("lazy compare");
        assert_eq!(lazy.status, DiffStatus::Different, "{stem} lazy");
        assert!(lazy.warnings.is_empty(), "{stem} lazy: {:?}", lazy.warnings);
        match &lazy.root.body {
            DiffBody::Structured(diff) => assert_eq!(diff.format, expected_format, "{stem} lazy"),
            other => panic!("expected lazy structured diff for {stem}, got {other:?}"),
        }
    }
}

#[test]
fn malformed_ole_cfb_formats_fall_back_to_binary() {
    let dir = tempfile::tempdir().expect("tempdir");
    for extension in ["msg", "msi", "doc", "ppt"] {
        let old = write_case(
            dir.path(),
            &format!("bad-old-{extension}"),
            extension,
            b"not a valid compound file A",
        );
        let new = write_case(
            dir.path(),
            &format!("bad-new-{extension}"),
            extension,
            b"not a valid compound file B",
        );
        let report = engine().compare(&old, &new).expect("compare");
        assert_eq!(report.status, DiffStatus::Different, "{extension}");
        assert!(
            report
                .warnings
                .iter()
                .any(|warning| warning.contains("falling back to binary")),
            "{extension}: {:?}",
            report.warnings
        );
        assert!(
            matches!(report.root.body, DiffBody::Binary(_)),
            "{extension}: expected binary fallback, got {:?}",
            report.root.body
        );
        let lazy = lazy_engine().compare(&old, &new).expect("lazy compare");
        assert_eq!(lazy.status, DiffStatus::Different, "{extension} lazy");
        assert!(
            matches!(lazy.root.body, DiffBody::Binary(_)),
            "{extension} lazy: expected binary fallback"
        );
    }
}
