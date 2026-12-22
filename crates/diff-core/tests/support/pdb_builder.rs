//! Test-only builder for minimal MSF 7.00/2.00 PDB containers.
//!
//! Shared by the unit tests in `tests/unit/diff/pdb.rs` and the integration
//! tests in `tests/cases/pdb.rs`.

use std::collections::BTreeMap;

pub const MSF7_BLOCK_SIZE: usize = 4096;
pub const MSF7_MAGIC: &[u8] = b"Microsoft C/C++ MSF 7.00\r\n\x1aDS\0\0\0";
pub const MSF2_MAGIC: &[u8] = b"Microsoft C/C++ program database 2.00\r\n\x1aJG\0\0";

const PDB_INFO_VC140: u32 = 20140508;
const PDB_TPI_V80: u32 = 20040203;
const PDB_DBI_V110: u32 = 20091201;
const DBI_SEC_CONTRIB_VER60: u32 = 0xEFFE_0000 + 19970605;
const NAMES_STRING_TABLE_SIGNATURE: u32 = 0xEFFE_EFFE;
const INVALID_STREAM_INDEX: u16 = u16::MAX;

fn push_u16(out: &mut Vec<u8>, value: u16) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn push_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn write_u16(buf: &mut [u8], offset: usize, value: u16) {
    buf[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
}

fn write_u32(buf: &mut [u8], offset: usize, value: u32) {
    buf[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn hash_string_v1(name: &[u8]) -> u32 {
    let mut result = 0u32;
    let (chunks, remainder) = name.as_chunks::<4>();
    for chunk in chunks {
        result ^= u32::from_le_bytes(*chunk);
    }
    if remainder.len() >= 2 {
        result ^= u32::from(u16::from_le_bytes([remainder[0], remainder[1]]));
        if remainder.len() == 3 {
            result ^= u32::from(remainder[2]);
        }
    } else if remainder.len() == 1 {
        result ^= u32::from(remainder[0]);
    }
    result |= 0x2020_2020;
    result ^= result >> 11;
    result ^ (result >> 16)
}

#[derive(Clone)]
pub struct ModuleSpec {
    pub module_name: String,
    pub object_file: String,
    pub stream_index: u16,
    pub flags: u16,
    pub sym_bytes: u32,
    pub c11_bytes: u32,
    pub c13_bytes: u32,
    pub source_files: Vec<String>,
}

#[derive(Clone, Copy)]
pub struct SectionContribSpec {
    pub section: u16,
    pub offset: i32,
    pub size: i32,
}

pub struct DbiSpec {
    pub version: u32,
    pub age: u32,
    pub build_number: u16,
    pub machine_type: u16,
    pub flags: u16,
    pub global_stream: u16,
    pub public_stream: u16,
    pub symbol_record_stream: u16,
    pub modules: Vec<ModuleSpec>,
    pub section_contribs: Vec<SectionContribSpec>,
    pub debug_header: Vec<u16>,
    pub ec: Vec<u8>,
}

fn build_info_stream(
    version: u32,
    timestamp: u32,
    age: u32,
    guid: [u8; 16],
    named_streams: &[(&str, u32)],
    features: &[u32],
) -> Vec<u8> {
    let mut out = Vec::new();
    push_u32(&mut out, version);
    push_u32(&mut out, timestamp);
    push_u32(&mut out, age);
    out.extend_from_slice(&guid);

    let mut string_buffer = Vec::new();
    let mut offsets = Vec::new();
    for (name, _) in named_streams {
        offsets.push(string_buffer.len() as u32);
        string_buffer.extend_from_slice(name.as_bytes());
        string_buffer.push(0);
    }
    push_u32(&mut out, string_buffer.len() as u32);
    out.extend_from_slice(&string_buffer);

    let count = named_streams.len() as u32;
    let capacity = if count == 0 { 1 } else { count * 2 };
    push_u32(&mut out, count);
    push_u32(&mut out, capacity);
    let word_count = capacity.div_ceil(32);
    push_u32(&mut out, word_count);
    for word_index in 0..word_count {
        let mut word = 0u32;
        for bit in 0..32u32 {
            let slot = word_index * 32 + bit;
            if slot < count {
                word |= 1 << bit;
            }
        }
        push_u32(&mut out, word);
    }
    push_u32(&mut out, 0); // Deleted sparse bit vector: zero words.
    for (index, (_, stream_index)) in named_streams.iter().enumerate() {
        push_u32(&mut out, offsets[index]);
        push_u32(&mut out, *stream_index);
    }
    push_u32(&mut out, 0); // NMTNI::niMac
    for feature in features {
        push_u32(&mut out, *feature);
    }
    out
}

pub fn build_tpi_stream(records: &[(u16, Vec<u8>)], version: u32, begin: u32) -> Vec<u8> {
    let mut record_bytes = Vec::new();
    for (kind, payload) in records {
        let length = 2usize + payload.len();
        assert!(length <= u16::MAX as usize - 2);
        push_u16(&mut record_bytes, length as u16);
        push_u16(&mut record_bytes, *kind);
        record_bytes.extend_from_slice(payload);
    }
    let mut out = Vec::new();
    let count = records.len() as u32;
    push_u32(&mut out, version);
    push_u32(&mut out, 56); // header size
    push_u32(&mut out, begin);
    push_u32(&mut out, begin + count);
    push_u32(&mut out, record_bytes.len() as u32);
    push_u16(&mut out, INVALID_STREAM_INDEX); // hash stream index
    push_u16(&mut out, INVALID_STREAM_INDEX); // hash aux stream index
    push_u32(&mut out, 4); // hash key size
    push_u32(&mut out, 0x1000); // hash buckets
    for _ in 0..3 {
        push_u32(&mut out, 0); // embedded buffer offset
        push_u32(&mut out, 0); // embedded buffer length
    }
    assert_eq!(out.len(), 56);
    out.extend_from_slice(&record_bytes);
    out
}

fn build_names_stream(names: &[String]) -> Vec<u8> {
    let mut strings = vec![0u8];
    let mut offsets = Vec::new();
    for name in names {
        offsets.push(strings.len() as u32);
        strings.extend_from_slice(name.as_bytes());
        strings.push(0);
    }
    let bucket_count = (names.len() * 2 + 1).max(1) as u32;
    let mut buckets = vec![0u32; bucket_count as usize];
    for (name, offset) in names.iter().zip(offsets.iter()) {
        let hash = hash_string_v1(name.as_bytes());
        let mut slot = (hash % bucket_count) as usize;
        for _ in 0..bucket_count {
            if buckets[slot] == 0 {
                buckets[slot] = *offset;
                break;
            }
            slot = (slot + 1) % bucket_count as usize;
        }
    }
    let mut out = Vec::new();
    push_u32(&mut out, NAMES_STRING_TABLE_SIGNATURE);
    push_u32(&mut out, 1);
    push_u32(&mut out, strings.len() as u32);
    out.extend_from_slice(&strings);
    push_u32(&mut out, bucket_count);
    for bucket in buckets {
        push_u32(&mut out, bucket);
    }
    push_u32(&mut out, names.len() as u32);
    out
}

fn build_dbi_stream(spec: &DbiSpec) -> Vec<u8> {
    let mut modi = Vec::new();
    for module in &spec.modules {
        let mut header = vec![0u8; 64];
        write_u16(&mut header, 32, module.flags);
        write_u16(&mut header, 34, module.stream_index);
        write_u32(&mut header, 36, module.sym_bytes);
        write_u32(&mut header, 40, module.c11_bytes);
        write_u32(&mut header, 44, module.c13_bytes);
        write_u16(&mut header, 48, module.source_files.len() as u16);
        modi.extend_from_slice(&header);
        modi.extend_from_slice(module.module_name.as_bytes());
        modi.push(0);
        modi.extend_from_slice(module.object_file.as_bytes());
        modi.push(0);
        while modi.len() % 4 != 0 {
            modi.push(0);
        }
    }

    let mut sec_contrib = Vec::new();
    if !spec.section_contribs.is_empty() {
        push_u32(&mut sec_contrib, DBI_SEC_CONTRIB_VER60);
        for contrib in &spec.section_contribs {
            let mut entry = vec![0u8; 28];
            write_u16(&mut entry, 0, contrib.section);
            write_u32(&mut entry, 4, contrib.offset as u32);
            write_u32(&mut entry, 8, contrib.size as u32);
            sec_contrib.extend_from_slice(&entry);
        }
    }

    let mut file_info = Vec::new();
    let total_source_files: usize = spec
        .modules
        .iter()
        .map(|module| module.source_files.len())
        .sum();
    push_u16(&mut file_info, spec.modules.len() as u16);
    push_u16(&mut file_info, total_source_files as u16);
    for index in 0..spec.modules.len() {
        push_u16(&mut file_info, index as u16);
    }
    for module in &spec.modules {
        push_u16(&mut file_info, module.source_files.len() as u16);
    }
    let mut unique_names: Vec<&str> = Vec::new();
    for module in &spec.modules {
        for file in &module.source_files {
            if !unique_names.contains(&file.as_str()) {
                unique_names.push(file);
            }
        }
    }
    let mut offsets = BTreeMap::new();
    let mut names_buffer = Vec::new();
    for name in &unique_names {
        offsets.insert(*name, names_buffer.len() as u32);
        names_buffer.extend_from_slice(name.as_bytes());
        names_buffer.push(0);
    }
    for module in &spec.modules {
        for file in &module.source_files {
            push_u32(&mut file_info, offsets[file.as_str()]);
        }
    }
    file_info.extend_from_slice(&names_buffer);
    while file_info.len() % 4 != 0 {
        file_info.push(0);
    }

    let mut debug_header = spec.debug_header.clone();
    while debug_header.len() < 11 {
        debug_header.push(INVALID_STREAM_INDEX);
    }
    let mut dbg_bytes = Vec::new();
    for entry in &debug_header {
        push_u16(&mut dbg_bytes, *entry);
    }

    let mut header = vec![0u8; 64];
    write_u32(&mut header, 0, u32::MAX); // VersionSignature = -1
    write_u32(&mut header, 4, spec.version);
    write_u32(&mut header, 8, spec.age);
    write_u16(&mut header, 12, spec.global_stream);
    write_u16(&mut header, 14, spec.build_number);
    write_u16(&mut header, 16, spec.public_stream);
    write_u16(&mut header, 18, 0); // PdbDllVersion
    write_u16(&mut header, 20, spec.symbol_record_stream);
    write_u16(&mut header, 22, 0); // PdbDllRbld
    write_u32(&mut header, 24, modi.len() as u32);
    write_u32(&mut header, 28, sec_contrib.len() as u32);
    write_u32(&mut header, 32, 0); // SectionMapSize
    write_u32(&mut header, 36, file_info.len() as u32);
    write_u32(&mut header, 40, 0); // TypeServerSize
    write_u32(&mut header, 44, 0); // MFCTypeServerIndex
    write_u32(&mut header, 48, dbg_bytes.len() as u32);
    write_u32(&mut header, 52, spec.ec.len() as u32);
    write_u16(&mut header, 56, spec.flags);
    write_u16(&mut header, 58, spec.machine_type);
    write_u32(&mut header, 60, 0);

    let mut out = header;
    out.extend_from_slice(&modi);
    out.extend_from_slice(&sec_contrib);
    out.extend_from_slice(&file_info);
    out.extend_from_slice(&spec.ec);
    out.extend_from_slice(&dbg_bytes);
    out
}

pub fn sample_pdb(variant: u32) -> Vec<u8> {
    let module_name = if variant == 0 {
        "main.obj"
    } else {
        "main_new.obj"
    };
    let object_file = if variant == 0 {
        "C:\\build\\main.obj"
    } else {
        "C:\\build\\main_new.obj"
    };
    let source_file = if variant == 0 {
        "C:\\src\\main.c"
    } else {
        "C:\\src\\main_new.c"
    };
    let (type_records, ipi_records) = if variant == 2 {
        (
            vec![
                (0x000a, b"primitive".to_vec()),
                (0x1505, b"struct-two".to_vec()),
                (0x1504, b"field-list".to_vec()),
            ],
            vec![(0x0001, b"id-two".to_vec())],
        )
    } else {
        (
            vec![
                (0x000a, b"primitive".to_vec()),
                (0x1505, format!("struct-{variant}").into_bytes()),
            ],
            vec![(0x0001, format!("id-{variant}").into_bytes())],
        )
    };

    let guid = [
        0x04,
        0x03,
        0x02,
        0x01,
        0x06,
        0x05,
        0x08,
        0x07,
        0x09,
        0x0a,
        0x0b,
        0x0c,
        0x0d,
        0x0e,
        0x0f,
        (0x10 + variant) as u8,
    ];
    let info = build_info_stream(
        PDB_INFO_VC140,
        1_700_000_000 + variant * 10,
        1 + variant,
        guid,
        &[("/names", 5), ("/LinkInfo", 6)],
        &[PDB_INFO_VC140],
    );
    let tpi = build_tpi_stream(&type_records, PDB_TPI_V80, 0x1000);
    let ipi = build_tpi_stream(&ipi_records, PDB_TPI_V80, 0x1000);
    let dbi = build_dbi_stream(&DbiSpec {
        version: PDB_DBI_V110,
        age: 1 + variant,
        build_number: 0x8000 | (14 << 8) | variant as u16,
        machine_type: 0x8664,
        flags: if variant == 1 { 0x0004 } else { 0 },
        global_stream: 8,
        public_stream: 9,
        symbol_record_stream: 10,
        modules: vec![ModuleSpec {
            module_name: module_name.to_string(),
            object_file: object_file.to_string(),
            stream_index: 7,
            flags: if variant == 1 { 0x0102 } else { 0 },
            sym_bytes: 4,
            c11_bytes: 0,
            c13_bytes: 0,
            source_files: vec![source_file.to_string(), "shared.h".to_string()],
        }],
        section_contribs: vec![
            SectionContribSpec {
                section: 1,
                offset: 0,
                size: if variant == 0 { 16 } else { 32 },
            },
            SectionContribSpec {
                section: 1,
                offset: 16,
                size: 8,
            },
        ],
        debug_header: {
            let mut header = vec![INVALID_STREAM_INDEX; 11];
            header[0] = 11;
            header
        },
        ec: if variant == 0 {
            Vec::new()
        } else {
            b"ec-data".to_vec()
        },
    });
    let names = build_names_stream(&[format!("main-{variant}.c"), "shared.h".to_string()]);
    let link_info = if variant == 0 {
        Vec::new()
    } else {
        b"link-v2".to_vec()
    };

    let streams = vec![
        b"prior-msf-directory".to_vec(), // 0: old MSF directory
        info,                            // 1: PDB info
        tpi,                             // 2: TPI
        dbi,                             // 3: DBI
        ipi,                             // 4: IPI
        names,                           // 5: /names
        link_info,                       // 6: /LinkInfo
        b"module-symbols".to_vec(),      // 7: module stream
        b"globals".to_vec(),             // 8: global symbols
        b"publics".to_vec(),             // 9: public symbols
        b"symbols".to_vec(),             // 10: symbol records
        b"fpo".to_vec(),                 // 11: debug FPO stream
    ];
    build_msf7(&streams)
}

pub fn build_msf7(streams: &[Vec<u8>]) -> Vec<u8> {
    let block_size = MSF7_BLOCK_SIZE;
    let mut stream_blocks: Vec<Vec<u32>> = Vec::new();
    let mut next_block = 4u32; // 0 header, 1/2 FPM, 3 block map
    for stream in streams {
        let block_count = stream.len().div_ceil(block_size);
        let mut blocks = Vec::new();
        for _ in 0..block_count {
            blocks.push(next_block);
            next_block += 1;
        }
        stream_blocks.push(blocks);
    }

    let mut directory = Vec::new();
    push_u32(&mut directory, streams.len() as u32);
    for stream in streams {
        push_u32(&mut directory, stream.len() as u32);
    }
    for blocks in &stream_blocks {
        for block in blocks {
            push_u32(&mut directory, *block);
        }
    }
    let directory_blocks_count = directory.len().div_ceil(block_size).max(1);
    let mut directory_blocks = Vec::new();
    for _ in 0..directory_blocks_count {
        directory_blocks.push(next_block);
        next_block += 1;
    }
    let num_blocks = next_block;
    let mut file = vec![0u8; num_blocks as usize * block_size];

    let header = &mut file[..56];
    header[..MSF7_MAGIC.len()].copy_from_slice(MSF7_MAGIC);
    write_u32(header, 32, block_size as u32);
    write_u32(header, 36, 2); // active FPM block
    write_u32(header, 40, num_blocks);
    write_u32(header, 44, directory.len() as u32);
    write_u32(header, 48, 0);
    write_u32(header, 52, 3); // block map address

    let block_map_offset = 3 * block_size;
    for (index, block) in directory_blocks.iter().enumerate() {
        write_u32(&mut file, block_map_offset + index * 4, *block);
    }
    let mut directory_offset = 0usize;
    for block in &directory_blocks {
        let start = *block as usize * block_size;
        let take = (directory.len() - directory_offset).min(block_size);
        file[start..start + take]
            .copy_from_slice(&directory[directory_offset..directory_offset + take]);
        directory_offset += take;
    }
    for (stream, blocks) in streams.iter().zip(stream_blocks.iter()) {
        let mut stream_offset = 0usize;
        for block in blocks {
            let start = *block as usize * block_size;
            let take = (stream.len() - stream_offset).min(block_size);
            file[start..start + take].copy_from_slice(&stream[stream_offset..stream_offset + take]);
            stream_offset += take;
        }
    }
    file
}

pub fn sample_msf2(variant: u32) -> Vec<u8> {
    build_msf2(&[
        b"old-msf2-directory".to_vec(),
        format!("pdb-stream-{variant}").into_bytes(),
        b"stream-two".to_vec(),
        b"stream-three".to_vec(),
    ])
}

pub fn build_msf2(streams: &[Vec<u8>]) -> Vec<u8> {
    let page_size = 4096usize;
    let mut next_page = 2u16; // page 0 header, page 1 active FPM
    let mut stream_pages: Vec<Vec<u16>> = Vec::new();
    for stream in streams {
        let page_count = stream.len().div_ceil(page_size);
        let mut pages = Vec::new();
        for _ in 0..page_count {
            pages.push(next_page);
            next_page += 1;
        }
        stream_pages.push(pages);
    }
    let mut directory = Vec::new();
    push_u16(&mut directory, streams.len() as u16);
    push_u16(&mut directory, 0);
    for stream in streams {
        push_u32(&mut directory, stream.len() as u32);
        push_u32(&mut directory, 0);
    }
    for pages in &stream_pages {
        for page in pages {
            push_u16(&mut directory, *page);
        }
    }
    let root_pages_count = directory.len().div_ceil(page_size).max(1);
    let mut root_pages = Vec::new();
    for _ in 0..root_pages_count {
        root_pages.push(next_page);
        next_page += 1;
    }
    let num_pages = next_page;
    let mut file = vec![0u8; num_pages as usize * page_size];

    let header = &mut file[..60];
    header[..MSF2_MAGIC.len()].copy_from_slice(MSF2_MAGIC);
    write_u32(header, 44, page_size as u32);
    write_u16(header, 48, 1); // active FPM page
    write_u16(header, 50, num_pages);
    write_u32(header, 52, directory.len() as u32);
    write_u32(header, 56, 0);
    for (index, page) in root_pages.iter().enumerate() {
        write_u16(&mut file, 60 + index * 2, *page);
    }

    let mut directory_offset = 0usize;
    for page in &root_pages {
        let start = *page as usize * page_size;
        let take = (directory.len() - directory_offset).min(page_size);
        file[start..start + take]
            .copy_from_slice(&directory[directory_offset..directory_offset + take]);
        directory_offset += take;
    }
    for (stream, pages) in streams.iter().zip(stream_pages.iter()) {
        let mut stream_offset = 0usize;
        for page in pages {
            let start = *page as usize * page_size;
            let take = (stream.len() - stream_offset).min(page_size);
            file[start..start + take].copy_from_slice(&stream[stream_offset..stream_offset + take]);
            stream_offset += take;
        }
    }
    file
}

/// Locate the first data block of a stream in a symmetric MSF 7.00 fixture
/// produced by this module (all fixture streams are single-block).
#[allow(dead_code)]
pub fn first_stream_block(pdb: &[u8], block_size: usize, stream_index: usize) -> usize {
    let map_block =
        u32::from_le_bytes(pdb[0x34..0x38].try_into().expect("block map address field")) as usize;
    let map_offset = map_block * block_size;
    let dir_block = u32::from_le_bytes(
        pdb[map_offset..map_offset + 4]
            .try_into()
            .expect("directory block index"),
    ) as usize;
    let dir_start = dir_block * block_size;
    let num_streams = u32::from_le_bytes(
        pdb[dir_start..dir_start + 4]
            .try_into()
            .expect("stream count"),
    ) as usize;
    let sizes_start = dir_start + 4;
    let mut block_list_offset = sizes_start + num_streams * 4;
    for index in 0..num_streams {
        let size = u32::from_le_bytes(
            pdb[sizes_start + index * 4..sizes_start + index * 4 + 4]
                .try_into()
                .expect("stream size"),
        );
        let block_count = if size == u32::MAX {
            0
        } else {
            (size as usize).div_ceil(block_size)
        };
        if index == stream_index {
            assert_eq!(block_count, 1, "fixture stream must be single-block");
            return u32::from_le_bytes(
                pdb[block_list_offset..block_list_offset + 4]
                    .try_into()
                    .expect("stream block index"),
            ) as usize;
        }
        block_list_offset += block_count * 4;
    }
    panic!("stream {stream_index} not found");
}
