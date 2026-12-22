//! Unit tests for the RocksDB block-based SSTable parser with synthesized
//! SSTable files (uncompressed, Snappy/zlib/bzip2/LZ4/zstd blocks, prefix
//! compression, properties, range deletions, legacy footer, two-level/index
//! value-delta indexes and corrupt inputs).
#![allow(clippy::field_reassign_with_default)]
use super::*;

#[allow(clippy::duplicate_mod)]
#[path = "../../support/malicious.rs"]
mod malicious;
use std::io::Write as _;

fn put_varint32(output: &mut Vec<u8>, mut value: u32) {
    loop {
        let mut byte = (value & 0x7f) as u8;
        value >>= 7;
        if value != 0 {
            byte |= 0x80;
        }
        output.push(byte);
        if value == 0 {
            break;
        }
    }
}

fn put_varint64(output: &mut Vec<u8>, mut value: u64) {
    loop {
        let mut byte = (value & 0x7f) as u8;
        value >>= 7;
        if value != 0 {
            byte |= 0x80;
        }
        output.push(byte);
        if value == 0 {
            break;
        }
    }
}

fn put_varsigned64(output: &mut Vec<u8>, value: i64) {
    let zigzag = ((value as u64) << 1) ^ ((value >> 63) as u64);
    put_varint64(output, zigzag);
}

fn encode_handle(handle: BlockHandle) -> Vec<u8> {
    let mut output = Vec::new();
    put_varint64(&mut output, handle.offset);
    put_varint64(&mut output, handle.size);
    output
}

fn encode_delta_handle(previous: BlockHandle, current: BlockHandle) -> Vec<u8> {
    assert_eq!(
        current.offset,
        previous.offset + previous.size + BLOCK_TRAILER_SIZE
    );
    let delta = current.size as i64 - previous.size as i64;
    let mut output = Vec::new();
    put_varsigned64(&mut output, delta);
    output
}

fn internal_key(user_key: &[u8], sequence: u64, value_type: u8) -> Vec<u8> {
    let mut key = user_key.to_vec();
    let tag = (sequence << 8) | u64::from(value_type);
    key.extend_from_slice(&tag.to_le_bytes());
    key
}

fn common_prefix(left: &[u8], right: &[u8]) -> usize {
    left.iter()
        .zip(right.iter())
        .take_while(|(left, right)| left == right)
        .count()
}

struct BlockBuilder {
    buffer: Vec<u8>,
    restarts: Vec<u32>,
    counter: usize,
    last_key: Vec<u8>,
    restart_interval: usize,
    use_delta_encoding: bool,
    use_value_delta: bool,
}

impl BlockBuilder {
    fn new(restart_interval: usize, use_delta_encoding: bool) -> Self {
        Self {
            buffer: Vec::new(),
            restarts: vec![0],
            counter: 0,
            last_key: Vec::new(),
            restart_interval: restart_interval.max(1),
            use_delta_encoding,
            use_value_delta: false,
        }
    }

    fn index(restart_interval: usize, use_value_delta: bool) -> Self {
        Self {
            buffer: Vec::new(),
            restarts: vec![0],
            counter: 0,
            last_key: Vec::new(),
            restart_interval: restart_interval.max(1),
            use_delta_encoding: true,
            use_value_delta,
        }
    }

    fn add(&mut self, key: &[u8], value: &[u8], delta_value: Option<&[u8]>) {
        let mut shared = 0usize;
        if self.counter >= self.restart_interval {
            self.restarts.push(self.buffer.len() as u32);
            self.counter = 0;
        } else if self.use_delta_encoding {
            shared = common_prefix(&self.last_key, key);
        }
        let non_shared = key.len() - shared;
        put_varint32(&mut self.buffer, shared as u32);
        put_varint32(&mut self.buffer, non_shared as u32);
        if !self.use_value_delta {
            put_varint32(&mut self.buffer, value.len() as u32);
        }
        self.buffer.extend_from_slice(&key[shared..]);
        if self.use_value_delta && shared != 0 {
            self.buffer.extend_from_slice(delta_value.unwrap_or(value));
        } else {
            self.buffer.extend_from_slice(value);
        }
        self.counter += 1;
        if self.use_delta_encoding {
            self.last_key.clear();
            self.last_key.extend_from_slice(key);
        }
    }

    fn finish(mut self) -> Vec<u8> {
        for restart in &self.restarts {
            self.buffer.extend_from_slice(&restart.to_le_bytes());
        }
        let num_restarts = self.restarts.len() as u32;
        self.buffer.extend_from_slice(&num_restarts.to_le_bytes());
        self.buffer
    }
}

#[derive(Clone)]
struct SstSpec {
    legacy: bool,
    format_version: u32,
    checksum_type: u8,
    index_type: u32,
    index_delta: bool,
    data_compression: u8,
    data_restart_interval: usize,
    include_properties: bool,
    blocks: Vec<Vec<(Vec<u8>, Vec<u8>)>>,
    extra_properties: Vec<(Vec<u8>, Vec<u8>)>,
    range_deletions: Vec<(Vec<u8>, Vec<u8>)>,
}

impl Default for SstSpec {
    fn default() -> Self {
        Self {
            legacy: false,
            format_version: 5,
            checksum_type: 1,
            index_type: 0,
            index_delta: false,
            data_compression: 0,
            data_restart_interval: 2,
            include_properties: true,
            blocks: Vec::new(),
            extra_properties: Vec::new(),
            range_deletions: Vec::new(),
        }
    }
}

fn compress_payload(compression_id: u8, payload: &[u8], format_version: u32) -> Vec<u8> {
    let compress_format = if format_version >= 2 { 2 } else { 1 };
    match compression_id {
        0 => payload.to_vec(),
        1 => snap::raw::Encoder::new()
            .compress_vec(payload)
            .expect("snappy compress"),
        2 => {
            let mut output = Vec::new();
            if compress_format == 2 {
                put_varint32(&mut output, payload.len() as u32);
            }
            let mut encoder =
                flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
            encoder.write_all(payload).expect("deflate write");
            output.extend_from_slice(&encoder.finish().expect("deflate finish"));
            output
        }
        3 => {
            let mut output = Vec::new();
            if compress_format == 2 {
                put_varint32(&mut output, payload.len() as u32);
            }
            let mut encoder = bzip2::write::BzEncoder::new(Vec::new(), bzip2::Compression::new(1));
            encoder.write_all(payload).expect("bzip2 write");
            output.extend_from_slice(&encoder.finish().expect("bzip2 finish"));
            output
        }
        4 | 5 => {
            let mut output = Vec::new();
            if compress_format == 2 {
                put_varint32(&mut output, payload.len() as u32);
            } else {
                output.extend_from_slice(&(payload.len() as u64).to_le_bytes());
            }
            output.extend_from_slice(&lz4_flex::block::compress(payload));
            output
        }
        7 => {
            let mut output = Vec::new();
            put_varint32(&mut output, payload.len() as u32);
            output.extend_from_slice(&zstd::bulk::compress(payload, 3).expect("zstd compress"));
            output
        }
        _ => payload.to_vec(),
    }
}

const TEST_BASE_CONTEXT_CHECKSUM: u32 = 0x1234_5678;

fn write_block_compressed(
    file: &mut Vec<u8>,
    raw_payload: &[u8],
    compression_id: u8,
    specification: &SstSpec,
) -> BlockHandle {
    let effective_version = if specification.legacy {
        0
    } else {
        specification.format_version
    };
    let stored = compress_payload(compression_id, raw_payload, effective_version);
    let offset = file.len() as u64;
    file.extend_from_slice(&stored);
    file.push(compression_id);
    let mut checksum = 0u32;
    if specification.checksum_type == 1 {
        checksum = masked_crc32c_with_last_byte(&stored, compression_id);
        if specification.format_version >= 6 && !specification.legacy {
            checksum = checksum.wrapping_add(checksum_modifier(TEST_BASE_CONTEXT_CHECKSUM, offset));
        }
    }
    file.extend_from_slice(&checksum.to_le_bytes());
    BlockHandle {
        offset,
        size: stored.len() as u64,
    }
}

fn build_index_block(
    entries: &[(Vec<u8>, BlockHandle)],
    delta: bool,
    have_first_key: bool,
    restart_interval: usize,
) -> Vec<u8> {
    let mut builder = BlockBuilder::index(restart_interval, delta);
    let mut previous: Option<BlockHandle> = None;
    for (index, (key, handle)) in entries.iter().enumerate() {
        let mut full_value = encode_handle(*handle);
        let mut delta_value = Vec::new();
        if delta && let Some(previous) = previous {
            delta_value = encode_delta_handle(previous, *handle);
        }
        if have_first_key {
            let first_key = internal_key(format!("first-{index}").as_bytes(), 1, 1);
            put_varint32(&mut full_value, first_key.len() as u32);
            full_value.extend_from_slice(&first_key);
            if delta && previous.is_some() {
                put_varint32(&mut delta_value, first_key.len() as u32);
                delta_value.extend_from_slice(&first_key);
            }
        }
        builder.add(
            key,
            &full_value,
            if delta { Some(&delta_value) } else { None },
        );
        previous = Some(*handle);
    }
    builder.finish()
}

fn build_sst(specification: &SstSpec) -> Vec<u8> {
    let mut file: Vec<u8> = Vec::new();

    // Data blocks are written first so their handles are contiguous, which is
    // required by RocksDB index value delta encoding.
    let mut data_handles: Vec<BlockHandle> = Vec::new();
    let mut index_keys: Vec<Vec<u8>> = Vec::new();
    for block in &specification.blocks {
        let mut builder = BlockBuilder::new(specification.data_restart_interval, true);
        for (key, value) in block {
            builder.add(key, value, None);
        }
        let payload = builder.finish();
        let handle = write_block_compressed(
            &mut file,
            &payload,
            specification.data_compression,
            specification,
        );
        data_handles.push(handle);
        let last_key = block
            .last()
            .map(|(key, _)| key.clone())
            .unwrap_or_else(|| b"z".to_vec());
        index_keys.push(last_key);
    }

    // Properties block.
    let mut properties_handle = None;
    if specification.include_properties {
        let mut properties: BTreeMap<Vec<u8>, Vec<u8>> = BTreeMap::new();
        properties.insert(
            b"rocksdb.block.based.table.index.type".to_vec(),
            specification.index_type.to_le_bytes().to_vec(),
        );
        let mut delta_value = Vec::new();
        put_varint64(&mut delta_value, u64::from(specification.index_delta));
        properties.insert(
            b"rocksdb.index.value.is.delta.encoded".to_vec(),
            delta_value,
        );
        let mut num_blocks = Vec::new();
        put_varint64(&mut num_blocks, specification.blocks.len() as u64);
        properties.insert(b"rocksdb.num.data.blocks".to_vec(), num_blocks);
        let total_entries: u64 = specification
            .blocks
            .iter()
            .map(|block| block.len() as u64)
            .sum();
        let mut num_entries = Vec::new();
        put_varint64(&mut num_entries, total_entries);
        properties.insert(b"rocksdb.num.entries".to_vec(), num_entries);
        let compression_name = match specification.data_compression {
            0 => "NoCompression",
            1 => "Snappy",
            2 => "Zlib",
            3 => "BZip2",
            4 | 5 => "LZ4",
            7 => "ZSTD",
            _ => "Unknown",
        };
        properties.insert(
            b"rocksdb.compression".to_vec(),
            compression_name.as_bytes().to_vec(),
        );
        properties.insert(
            b"rocksdb.comparator".to_vec(),
            b"leveldb.BytewiseComparator".to_vec(),
        );
        for (key, value) in &specification.extra_properties {
            properties.insert(key.clone(), value.clone());
        }
        let mut builder = BlockBuilder::new(1_000_000, true);
        for (key, value) in &properties {
            builder.add(key, value, None);
        }
        let payload = builder.finish();
        let handle = write_block_compressed(&mut file, &payload, 0, specification);
        properties_handle = Some(handle);
    }

    // Range deletion block.
    let mut range_del_handle = None;
    if !specification.range_deletions.is_empty() {
        let mut builder = BlockBuilder::new(1, true);
        for (key, value) in &specification.range_deletions {
            builder.add(key, value, None);
        }
        let payload = builder.finish();
        let handle = write_block_compressed(&mut file, &payload, 0, specification);
        range_del_handle = Some(handle);
    }

    // Index block (single-level or two-level partitions).
    let have_first_key = specification.index_type == 3;
    let index_handle = if specification.index_type == 2 {
        let mut partition_entries: Vec<(Vec<u8>, BlockHandle)> = Vec::new();
        let mut chunk_start = 0usize;
        while chunk_start < data_handles.len() {
            let chunk_end = (chunk_start + 2).min(data_handles.len());
            let mut entries: Vec<(Vec<u8>, BlockHandle)> = Vec::new();
            for index in chunk_start..chunk_end {
                entries.push((index_keys[index].clone(), data_handles[index]));
            }
            let payload = build_index_block(&entries, specification.index_delta, false, 2);
            let handle = write_block_compressed(&mut file, &payload, 0, specification);
            let top_key = entries
                .last()
                .map(|(key, _)| key.clone())
                .unwrap_or_else(|| b"z".to_vec());
            partition_entries.push((top_key, handle));
            chunk_start = chunk_end;
        }
        let top_payload =
            build_index_block(&partition_entries, specification.index_delta, false, 2);
        write_block_compressed(&mut file, &top_payload, 0, specification)
    } else {
        let mut entries: Vec<(Vec<u8>, BlockHandle)> = Vec::new();
        for (index, handle) in data_handles.iter().enumerate() {
            entries.push((index_keys[index].clone(), *handle));
        }
        let payload = build_index_block(&entries, specification.index_delta, have_first_key, 2);
        write_block_compressed(&mut file, &payload, 0, specification)
    };

    // Metaindex block.
    let mut meta_entries: BTreeMap<Vec<u8>, BlockHandle> = BTreeMap::new();
    if let Some(handle) = properties_handle {
        meta_entries.insert(b"rocksdb.properties".to_vec(), handle);
    }
    if let Some(handle) = range_del_handle {
        meta_entries.insert(b"rocksdb.range_del".to_vec(), handle);
    }
    let metaindex_in_metaindex = spec_version(specification) >= 6;
    if metaindex_in_metaindex {
        meta_entries.insert(b"rocksdb.index".to_vec(), index_handle);
    }
    let mut meta_builder = BlockBuilder::new(1, true);
    for (key, handle) in &meta_entries {
        let encoded = encode_handle(*handle);
        meta_builder.add(key, &encoded, None);
    }
    let meta_payload = meta_builder.finish();
    let metaindex_handle = write_block_compressed(&mut file, &meta_payload, 0, specification);

    // Footer.
    if specification.legacy {
        let mut footer = vec![0u8; LEGACY_FOOTER_SIZE];
        let meta_bytes = encode_handle(metaindex_handle);
        let index_bytes = encode_handle(index_handle);
        footer[..meta_bytes.len()].copy_from_slice(&meta_bytes);
        footer[meta_bytes.len()..meta_bytes.len() + index_bytes.len()]
            .copy_from_slice(&index_bytes);
        footer[40..48].copy_from_slice(&LEGACY_BLOCK_BASED_MAGIC.to_le_bytes());
        file.extend_from_slice(&footer);
    } else if specification.format_version >= 6 {
        let footer_offset = file.len() as u64;
        let mut footer = vec![0u8; NEW_FOOTER_SIZE];
        footer[0] = specification.checksum_type;
        footer[1..5].copy_from_slice(&EXTENDED_MAGIC);
        footer[9..13].copy_from_slice(&TEST_BASE_CONTEXT_CHECKSUM.to_le_bytes());
        footer[13..17].copy_from_slice(&(metaindex_handle.size as u32).to_le_bytes());
        footer[41..45].copy_from_slice(&specification.format_version.to_le_bytes());
        footer[45..53].copy_from_slice(&BLOCK_BASED_MAGIC.to_le_bytes());
        if specification.checksum_type == 1 {
            let checksum = masked_crc32c(&footer)
                .wrapping_add(checksum_modifier(TEST_BASE_CONTEXT_CHECKSUM, footer_offset));
            footer[5..9].copy_from_slice(&checksum.to_le_bytes());
        }
        file.extend_from_slice(&footer);
    } else {
        let mut footer = vec![0u8; NEW_FOOTER_SIZE];
        footer[0] = specification.checksum_type;
        let meta_bytes = encode_handle(metaindex_handle);
        let index_bytes = encode_handle(if metaindex_in_metaindex {
            BlockHandle { offset: 0, size: 0 }
        } else {
            index_handle
        });
        footer[1..1 + meta_bytes.len()].copy_from_slice(&meta_bytes);
        footer[1 + meta_bytes.len()..1 + meta_bytes.len() + index_bytes.len()]
            .copy_from_slice(&index_bytes);
        footer[41..45].copy_from_slice(&specification.format_version.to_le_bytes());
        footer[45..53].copy_from_slice(&BLOCK_BASED_MAGIC.to_le_bytes());
        file.extend_from_slice(&footer);
    }
    file
}

fn spec_version(specification: &SstSpec) -> u32 {
    if specification.legacy {
        0
    } else {
        specification.format_version
    }
}

fn parse_entries(value: &Value) -> Vec<&Value> {
    value["logical"]["entries"]
        .as_array()
        .expect("entries")
        .iter()
        .collect()
}

fn find_entry<'a>(entries: &'a [&'a Value], key: &str, sequence: Option<u64>) -> &'a Value {
    entries
        .iter()
        .copied()
        .find(|entry| {
            entry["key"]["preview"].as_str() == Some(key)
                && sequence.is_none_or(|seq| entry["sequence"].as_u64() == Some(seq))
        })
        .expect("entry")
}

#[test]
fn parses_uncompressed_sstable_with_prefix_compression_and_properties() {
    let long_value = "x".repeat(200);
    let mut specification = SstSpec::default();
    specification.blocks = vec![vec![
        (internal_key(b"alpha", 5, 1), b"one".to_vec()),
        (internal_key(b"alpha", 2, 0), Vec::new()),
        (internal_key(b"beta", 1, 1), long_value.into_bytes()),
        (internal_key(b"gamma", 1, 1), b"three".to_vec()),
    ]];
    let bytes = build_sst(&specification);
    assert!(is_sstable_tail(&bytes));
    assert!(!is_sstable_tail(b"short"));
    let value = parse_rocksdb_sstable(&bytes).expect("valid uncompressed sstable");
    assert_eq!(value["format"], "rocksdb-sstable");
    assert_eq!(value["magic"], "0x88e241b785f4cff7");
    assert_eq!(value["magic_kind"], "block-based");
    assert_eq!(value["format_version"], 5);
    assert_eq!(value["checksum_type"], "crc32c");
    assert_eq!(value["checksum_type_id"], 1);
    assert_eq!(value["index_type"], "binary-search");
    assert_eq!(value["index_type_id"], 0);
    assert_eq!(value["footer_size"], 53);
    assert_eq!(value["block_counts"]["data"], 1);
    assert_eq!(value["block_counts"]["data_indexed"], 1);
    assert_eq!(value["block_counts"]["index"], 1);
    assert_eq!(value["block_counts"]["metaindex"], 1);
    assert_eq!(value["block_counts"]["properties"], 1);
    assert_eq!(value["compression_histogram"]["none"], 4);
    assert_eq!(value["truncated"], false);
    assert_eq!(value["logical"]["truncated"], false);
    assert_eq!(value["logical"]["entry_count"], 4);

    let entries = parse_entries(&value);
    assert_eq!(entries.len(), 4);
    assert_eq!(entries[0]["key_is_internal"], true);
    let deletion = find_entry(&entries, "alpha", Some(2));
    assert_eq!(deletion["value_type"], "deletion");
    assert_eq!(deletion["value"]["bytes"], 0);
    let alpha = find_entry(&entries, "alpha", Some(5));
    assert_eq!(alpha["value_type"], "value");
    assert_eq!(alpha["value"]["preview"], "one");
    let beta = find_entry(&entries, "beta", Some(1));
    assert_eq!(beta["value"]["bytes"], 200);
    assert_eq!(beta["value"]["truncated"], true);
    assert_eq!(beta["value"]["sha256"].as_str().map(str::len), Some(64));
    let gamma = find_entry(&entries, "gamma", Some(1));
    assert_eq!(gamma["value"]["preview"], "three");
    assert_eq!(gamma["key"]["preview"], "gamma");

    assert_eq!(value["properties"]["found"], true);
    assert_eq!(
        value["properties"]["summary"]["index_type"],
        "binary-search"
    );
    assert_eq!(value["properties"]["summary"]["index_type_id"], 0);
    assert_eq!(
        value["properties"]["summary"]["index_value_delta_encoded"],
        false
    );
    assert_eq!(
        value["properties"]["summary"]["compression"],
        "NoCompression"
    );
    let property_entries = value["properties"]["entries"]
        .as_array()
        .expect("property entries");
    let index_type_property = property_entries
        .iter()
        .find(|entry| entry["key"] == "rocksdb.block.based.table.index.type")
        .expect("index type property");
    assert_eq!(index_type_property["decoded"], "binary-search");
    assert_eq!(index_type_property["value_u32"], 0);
    let num_entries_property = property_entries
        .iter()
        .find(|entry| entry["key"] == "rocksdb.num.entries")
        .expect("num entries property");
    assert_eq!(num_entries_property["value_u64"], 4);

    assert_eq!(value["physical"]["footer"]["checksum_type_in_footer"], true);
    assert_eq!(
        value["physical"]["footer"]["footer_checksum_verified"],
        Value::Null
    );
    assert_eq!(
        value["physical"]["blocks"].as_array().map(Vec::len),
        Some(4)
    );
}

#[test]
fn parses_snappy_and_other_compressed_blocks() {
    let codecs = [
        (1u8, "snappy"),
        (2u8, "zlib"),
        (3u8, "bzip2"),
        (4u8, "lz4"),
        (5u8, "lz4hc"),
        (7u8, "zstd"),
    ];
    for (compression_id, label) in codecs {
        let mut specification = SstSpec::default();
        specification.data_compression = compression_id;
        specification.blocks = vec![vec![
            (internal_key(b"alpha", 3, 1), b"value-alpha".to_vec()),
            (internal_key(b"beta", 1, 1), b"value-beta".to_vec()),
        ]];
        let bytes = build_sst(&specification);
        let value =
            parse_rocksdb_sstable(&bytes).unwrap_or_else(|error| panic!("{label}: {error}"));
        assert_eq!(value["format"], "rocksdb-sstable", "{label}");
        assert_eq!(value["compression_histogram"][label], 1, "{label}");
        let entries = parse_entries(&value);
        let alpha = find_entry(&entries, "alpha", Some(3));
        assert_eq!(alpha["value"]["preview"], "value-alpha", "{label}");
        let beta = find_entry(&entries, "beta", Some(1));
        assert_eq!(beta["value"]["preview"], "value-beta", "{label}");
        assert_eq!(value["truncated"], false, "{label}");
    }
}

#[test]
fn parses_properties_and_range_deletions() {
    let mut specification = SstSpec::default();
    specification.blocks = vec![vec![(internal_key(b"middle", 1, 1), b"value".to_vec())]];
    specification.range_deletions = vec![
        (internal_key(b"a", 10, 0x0f), b"m".to_vec()),
        (internal_key(b"n", 7, 0x0f), b"z".to_vec()),
    ];
    let bytes = build_sst(&specification);
    let value = parse_rocksdb_sstable(&bytes).expect("valid range deletions");
    assert_eq!(value["block_counts"]["range_deletions"], 1);
    assert_eq!(value["logical"]["range_deletion_count"], 2);
    let deletions = value["logical"]["range_deletions"]
        .as_array()
        .expect("range deletions");
    assert_eq!(deletions.len(), 2);
    assert_eq!(deletions[0]["start_key"]["preview"], "a");
    assert_eq!(deletions[0]["sequence"], 10);
    assert_eq!(deletions[0]["value_type"], "range_deletion");
    assert_eq!(deletions[0]["end_key"]["preview"], "m");
    assert_eq!(deletions[1]["start_key"]["preview"], "n");
    assert_eq!(deletions[1]["end_key"]["preview"], "z");
    assert_eq!(value["truncated"], false);
    assert_eq!(value["logical"]["truncated"], false);
}

#[test]
fn parses_legacy_48_byte_footer_and_leveldb_compatible_magic() {
    let mut specification = SstSpec::default();
    specification.legacy = true;
    specification.format_version = 0;
    specification.include_properties = false;
    specification.blocks = vec![vec![(internal_key(b"legacy", 2, 1), b"data".to_vec())]];
    let bytes = build_sst(&specification);
    let value = parse_rocksdb_sstable(&bytes).expect("valid legacy sstable");
    assert_eq!(value["magic"], "0xdb4775248b80fb57");
    assert_eq!(value["magic_kind"], "legacy-block-based");
    assert_eq!(value["format_version"], 0);
    assert_eq!(value["footer_size"], 48);
    assert_eq!(value["checksum_type"], "crc32c");
    assert_eq!(value["checksum_type_id"], 1);
    assert_eq!(value["properties"]["found"], false);
    assert_eq!(value["block_counts"]["properties"], 0);
    assert_eq!(
        value["physical"]["footer"]["checksum_type_in_footer"],
        false
    );
    let entries = parse_entries(&value);
    let legacy = find_entry(&entries, "legacy", Some(2));
    assert_eq!(legacy["value"]["preview"], "data");
}

#[test]
fn parses_format_version_6_footer_with_checksum_and_metaindex_index_handle() {
    let mut specification = SstSpec::default();
    specification.format_version = 6;
    specification.checksum_type = 1;
    specification.index_delta = true;
    specification.blocks = vec![vec![(internal_key(b"future", 1, 1), b"ok".to_vec())]];
    let bytes = build_sst(&specification);
    let value = parse_rocksdb_sstable(&bytes).expect("valid format_version 6 sstable");
    assert_eq!(value["format_version"], 6);
    assert_eq!(value["footer_size"], 53);
    assert_eq!(value["physical"]["footer"]["checksum_type_in_footer"], true);
    assert_eq!(
        value["physical"]["footer"]["footer_checksum_verified"],
        true
    );
    assert_ne!(value["physical"]["footer"]["footer_checksum"], Value::Null);
    assert_eq!(
        value["physical"]["footer"]["base_context_checksum"],
        TEST_BASE_CONTEXT_CHECKSUM
    );
    let entries = parse_entries(&value);
    assert_eq!(
        find_entry(&entries, "future", Some(1))["value"]["preview"],
        "ok"
    );

    let mut bad_footer_checksum = bytes.clone();
    let checksum_pos = bad_footer_checksum.len() - NEW_FOOTER_SIZE + 5;
    bad_footer_checksum[checksum_pos] ^= 0xff;
    assert!(parse_rocksdb_sstable(&bad_footer_checksum).is_err());
}

#[test]
fn parses_two_level_and_delta_encoded_index_values() {
    // Two-level index with four data blocks -> two partitions, both encoded
    // with index value delta encoding and prefix-compressed index keys.
    let mut specification = SstSpec::default();
    specification.index_type = 2;
    specification.index_delta = true;
    specification.blocks = (0..4)
        .map(|index| {
            let key = format!("key-{index:02}");
            vec![(
                internal_key(key.as_bytes(), 1, 1),
                format!("value-{index}").into_bytes(),
            )]
        })
        .collect();
    let bytes = build_sst(&specification);
    let value = parse_rocksdb_sstable(&bytes).expect("valid two-level index");
    assert_eq!(value["index_type"], "two-level-index-search");
    assert_eq!(value["index_type_id"], 2);
    assert_eq!(value["block_counts"]["index"], 3);
    assert_eq!(value["physical"]["index"]["two_level"], true);
    assert_eq!(value["physical"]["index"]["partitions"], 2);
    assert_eq!(value["physical"]["index"]["value_delta_encoded"], true);
    assert_eq!(value["logical"]["entry_count"], 4);
    let entries = parse_entries(&value);
    for index in 0..4 {
        let key = format!("key-{index:02}");
        let value_text = format!("value-{index}");
        let entry = find_entry(&entries, &key, Some(1));
        assert_eq!(entry["value"]["preview"], value_text);
    }

    // Single-level delta-encoded index values with prefix compression.
    let mut specification = SstSpec::default();
    specification.index_delta = true;
    specification.blocks = (0..3)
        .map(|index| {
            let key = format!("delta-{index}");
            vec![(
                internal_key(key.as_bytes(), 1, 1),
                format!("v{index}").into_bytes(),
            )]
        })
        .collect();
    let bytes = build_sst(&specification);
    let value = parse_rocksdb_sstable(&bytes).expect("valid delta index");
    assert_eq!(value["index_type"], "binary-search");
    assert_eq!(value["block_counts"]["data"], 3);
    assert_eq!(value["physical"]["index"]["value_delta_encoded"], true);
    assert_eq!(value["logical"]["entry_count"], 3);
}

#[test]
fn parses_first_key_index_values() {
    let mut specification = SstSpec::default();
    specification.index_type = 3;
    specification.index_delta = true;
    specification.blocks = vec![
        vec![(internal_key(b"alpha", 1, 1), b"one".to_vec())],
        vec![(internal_key(b"beta", 1, 1), b"two".to_vec())],
    ];
    let bytes = build_sst(&specification);
    let value = parse_rocksdb_sstable(&bytes).expect("valid first-key index");
    assert_eq!(value["index_type"], "binary-search-with-first-key");
    assert_eq!(value["logical"]["entry_count"], 2);
    let entries = parse_entries(&value);
    assert_eq!(
        find_entry(&entries, "alpha", Some(1))["value"]["preview"],
        "one"
    );
    assert_eq!(
        find_entry(&entries, "beta", Some(1))["value"]["preview"],
        "two"
    );
}

#[test]
fn logical_entries_are_deterministic_across_block_layouts() {
    let all_entries = vec![
        (internal_key(b"alpha", 3, 1), b"one".to_vec()),
        (internal_key(b"beta", 3, 1), b"two".to_vec()),
        (internal_key(b"gamma", 3, 1), b"three".to_vec()),
        (internal_key(b"omega", 3, 1), b"four".to_vec()),
    ];
    let mut left_spec = SstSpec::default();
    left_spec.blocks = vec![all_entries.clone()];
    let mut right_spec = SstSpec::default();
    right_spec.blocks = vec![all_entries[..2].to_vec(), all_entries[2..].to_vec()];
    let left = parse_rocksdb_sstable(&build_sst(&left_spec)).expect("left");
    let right = parse_rocksdb_sstable(&build_sst(&right_spec)).expect("right");
    assert_eq!(left["logical"]["entries"], right["logical"]["entries"]);
    assert_eq!(
        left["logical"]["range_deletions"],
        right["logical"]["range_deletions"]
    );
    assert_ne!(left["block_counts"], right["block_counts"]);
}

#[test]
fn rejects_corrupt_footer_and_block_data() {
    assert!(parse_rocksdb_sstable(b"not a rocksdb sstable").is_err());
    assert!(!is_sstable_tail(b"not a rocksdb sstable"));

    let mut specification = SstSpec::default();
    specification.blocks = vec![vec![
        (internal_key(b"alpha", 1, 1), b"one".to_vec()),
        (internal_key(b"beta", 1, 1), b"two".to_vec()),
    ]];
    let valid = build_sst(&specification);
    assert!(parse_rocksdb_sstable(&valid).is_ok());

    let mut bad_magic = valid.clone();
    let magic_offset = bad_magic.len() - 8;
    bad_magic[magic_offset] ^= 0xff;
    assert!(parse_rocksdb_sstable(&bad_magic).is_err());

    let truncated = valid[..valid.len() - 10].to_vec();
    assert!(parse_rocksdb_sstable(&truncated).is_err());

    let mut bad_version = valid.clone();
    let version_offset = bad_version.len() - NEW_FOOTER_SIZE + 41;
    bad_version[version_offset..version_offset + 4].copy_from_slice(&99u32.to_le_bytes());
    assert!(parse_rocksdb_sstable(&bad_version).is_err());

    let mut bad_checksum = valid.clone();
    bad_checksum[10] ^= 0xff;
    assert!(parse_rocksdb_sstable(&bad_checksum).is_err());

    // Without checksum verification a corrupted restart footer / compression
    // byte is still rejected structurally.
    let mut no_checksum = specification.clone();
    no_checksum.checksum_type = 0;
    let no_checksum_bytes = build_sst(&no_checksum);
    let parsed = parse_rocksdb_sstable(&no_checksum_bytes).expect("valid no-checksum sstable");
    let data_block = parsed["physical"]["blocks"]
        .as_array()
        .expect("physical blocks")
        .iter()
        .find(|block| block["role"] == "data")
        .expect("data block");
    let data_offset = data_block["offset"].as_u64().expect("offset") as usize;
    let data_size = data_block["size"].as_u64().expect("size") as usize;
    assert_eq!(data_block["role"], "data");

    let mut bad_restarts = no_checksum_bytes.clone();
    let footer_pos = data_offset + data_size - 4;
    bad_restarts[footer_pos..footer_pos + 4].copy_from_slice(&0u32.to_le_bytes());
    assert!(parse_rocksdb_sstable(&bad_restarts).is_err());

    let mut bad_compression = no_checksum_bytes.clone();
    bad_compression[data_offset + data_size] = 0x7e;
    assert!(parse_rocksdb_sstable(&bad_compression).is_err());

    let mut bad_index_type = specification.clone();
    bad_index_type.index_type = 99;
    assert!(parse_rocksdb_sstable(&build_sst(&bad_index_type)).is_err());
}

#[test]
fn rocksdb_survives_generic_malformed_corpus() {
    let mut specification = SstSpec::default();
    specification.blocks = vec![vec![
        (internal_key(b"alpha", 5, 1), b"one".to_vec()),
        (internal_key(b"beta", 1, 1), b"two".to_vec()),
    ]];
    let seed = build_sst(&specification);
    malicious::audit_parser("rocksdb", &seed, &[], parse_rocksdb_sstable);
}
