//! Unit tests for this module, compiled as its child through `#[path]`.
use super::*;
use sha2::{Digest, Sha256};
use std::path::PathBuf;

fn fixture(relative: &str) -> PathBuf {
    let mut path = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    path.pop();
    path.pop();
    path.join("fixtures").join(relative)
}

struct TestEntry {
    path: Vec<u8>,
    mode: u32,
    stage: u16,
    assume_valid: bool,
    extended: Option<u16>,
    raw_flag_bits: u16,
    sha_byte: u8,
    size: u32,
}

impl TestEntry {
    fn new(path: &str) -> Self {
        Self {
            path: path.as_bytes().to_vec(),
            mode: 0o100644,
            stage: 0,
            assume_valid: false,
            extended: None,
            raw_flag_bits: 0,
            sha_byte: 0x11,
            size: 0,
        }
    }
}

fn encode_varint(mut value: usize, output: &mut Vec<u8>) {
    let mut encoded = [0u8; 16];
    let mut position = encoded.len() - 1;
    encoded[position] = (value & 0x7f) as u8;
    loop {
        value >>= 7;
        if value == 0 {
            break;
        }
        value -= 1;
        position -= 1;
        encoded[position] = 0x80 | (value & 0x7f) as u8;
    }
    output.extend_from_slice(&encoded[position..]);
}

fn build_index(version: u32, hash_len: usize, entries: &[TestEntry], extensions: &[u8]) -> Vec<u8> {
    let mut output = Vec::new();
    output.extend_from_slice(MAGIC);
    output.extend_from_slice(&version.to_be_bytes());
    output.extend_from_slice(&(entries.len() as u32).to_be_bytes());
    let mut previous_path = Vec::new();
    for entry in entries {
        let start = output.len();
        output.extend_from_slice(&0u32.to_be_bytes()); // ctime
        output.extend_from_slice(&0u32.to_be_bytes()); // ctime_nano
        output.extend_from_slice(&0u32.to_be_bytes()); // mtime
        output.extend_from_slice(&0u32.to_be_bytes()); // mtime_nano
        output.extend_from_slice(&0u32.to_be_bytes()); // dev
        output.extend_from_slice(&0u32.to_be_bytes()); // inode
        output.extend_from_slice(&entry.mode.to_be_bytes());
        output.extend_from_slice(&0u32.to_be_bytes()); // uid
        output.extend_from_slice(&0u32.to_be_bytes()); // gid
        output.extend_from_slice(&entry.size.to_be_bytes());
        output.resize(output.len() + hash_len, entry.sha_byte);
        let name_length = if entry.path.len() >= FLAG_NAME_MASK as usize {
            FLAG_NAME_MASK
        } else {
            entry.path.len() as u16
        };
        let mut flags = ((entry.stage & 3) << FLAG_STAGE_SHIFT) | name_length | entry.raw_flag_bits;
        if entry.assume_valid {
            flags |= FLAG_ASSUME_VALID;
        }
        if entry.extended.is_some() && version >= 3 {
            flags |= FLAG_EXTENDED;
        }
        output.extend_from_slice(&flags.to_be_bytes());
        if version >= 3
            && flags & FLAG_EXTENDED != 0
            && let Some(extended) = entry.extended
        {
            output.extend_from_slice(&extended.to_be_bytes());
        }
        if version == 4 {
            let common = previous_path
                .iter()
                .zip(&entry.path)
                .take_while(|(left, right)| left == right)
                .count();
            encode_varint(previous_path.len() - common, &mut output);
            output.extend_from_slice(&entry.path[common..]);
            output.push(0);
            previous_path = entry.path.clone();
        } else {
            output.extend_from_slice(&entry.path);
            output.push(0);
            while (output.len() - start) % 8 != 0 {
                output.push(0);
            }
        }
    }
    output.extend_from_slice(extensions);
    if hash_len == SHA1_LEN {
        let digest = sha1_digest(&output);
        output.extend_from_slice(&digest);
    } else {
        let digest = Sha256::digest(&output);
        output.extend_from_slice(&digest);
    }
    output
}

fn extension(signature: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut output = signature.to_vec();
    output.extend_from_slice(&(data.len() as u32).to_be_bytes());
    output.extend_from_slice(data);
    output
}

fn refresh_checksum(bytes: &mut [u8], hash_len: usize) {
    let content_len = bytes.len() - hash_len;
    let digest: Vec<u8> = if hash_len == SHA1_LEN {
        sha1_digest(&bytes[..content_len]).to_vec()
    } else {
        Sha256::digest(&bytes[..content_len]).to_vec()
    };
    bytes[content_len..].copy_from_slice(&digest);
}

#[test]
fn parses_entries_and_modes() {
    let bytes = std::fs::read(fixture("git/test1.git-index")).unwrap();
    let value = parse_git_index(&bytes).unwrap();
    assert_eq!(value["format"], "git-index");
    assert_eq!(value["version"], 2);
    assert_eq!(value["object_format"], "sha1");
    let entries = value["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["path"], "a");
    assert_eq!(entries[0]["mode"], "100644");
    assert_eq!(entries[0]["stage"], 0);
    assert_eq!(entries[0]["assume_valid"], false);
    assert_eq!(entries[0]["skip_worktree"], false);
    assert_eq!(entries[0]["intent_to_add"], false);
    assert_eq!(entries[0]["sha"].as_str().unwrap().len(), 40);
}

#[test]
fn parses_multiple_entries() {
    let bytes = std::fs::read(fixture("git/test2.git-index")).unwrap();
    let value = parse_git_index(&bytes).unwrap();
    let entries = value["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0]["path"], "a");
    assert_eq!(entries[1]["path"], "b");
}

#[test]
fn rejects_truncated_index() {
    let bytes = std::fs::read(fixture("git/test1.git-index")).unwrap();
    assert!(parse_git_index(&bytes[..16]).is_err());
    assert!(parse_git_index(&bytes[..bytes.len() - 1]).is_err());
    assert!(parse_git_index(&[]).is_err());
}

#[test]
fn sha1_digest_matches_known_vectors() {
    assert_eq!(
        hex(&sha1_digest(b"abc")),
        "a9993e364706816aba3e25717850c26c9cd0d89d"
    );
    assert_eq!(
        hex(&sha1_digest(b"")),
        "da39a3ee5e6b4b0d3255bfef95601890afd80709"
    );
}

#[test]
fn parses_v3_flags_stages_modes_and_deterministic_order() {
    let mut conflict_stage2 = TestEntry::new("conflict.txt");
    conflict_stage2.stage = 2;
    conflict_stage2.mode = 0o120000;
    let mut sparse = TestEntry::new("sparse/file.txt");
    sparse.extended = Some(EXT_FLAG_SKIP_WORKTREE);
    sparse.assume_valid = true;
    let mut intent = TestEntry::new("new.txt");
    intent.extended = Some(EXT_FLAG_INTENT_TO_ADD);
    let mut conflict_stage1 = TestEntry::new("conflict.txt");
    conflict_stage1.stage = 1;
    conflict_stage1.mode = 0o160000;

    let bytes = build_index(
        3,
        SHA1_LEN,
        &[conflict_stage2, sparse, intent, conflict_stage1],
        &[],
    );
    let value = parse_git_index(&bytes).unwrap();
    let entries = value["entries"].as_array().unwrap();
    let paths: Vec<&str> = entries
        .iter()
        .map(|entry| entry["path"].as_str().unwrap())
        .collect();
    assert_eq!(
        paths,
        vec!["conflict.txt", "conflict.txt", "new.txt", "sparse/file.txt"]
    );
    assert_eq!(entries[0]["stage"], 1);
    assert_eq!(entries[0]["mode"], "160000");
    assert!(entries[0].get("extended_flags").is_none());
    assert_eq!(entries[1]["stage"], 2);
    assert_eq!(entries[1]["mode"], "120000");
    assert_eq!(entries[2]["intent_to_add"], true);
    assert_eq!(entries[2]["skip_worktree"], false);
    assert_eq!(entries[2]["extended_flags"], EXT_FLAG_INTENT_TO_ADD);
    assert_eq!(entries[3]["assume_valid"], true);
    assert_eq!(entries[3]["skip_worktree"], true);
    assert_eq!(entries[3]["intent_to_add"], false);
    assert_eq!(entries[3]["extended_flags"], EXT_FLAG_SKIP_WORKTREE);
}

#[test]
fn parses_v4_prefix_compressed_paths() {
    let long_path = format!("{}/long.txt", "segment".repeat(20));
    let bytes = build_index(
        4,
        SHA1_LEN,
        &[
            TestEntry::new("deep/one.txt"),
            TestEntry::new("deep/two.txt"),
            TestEntry::new(&long_path),
            TestEntry::new("a"),
        ],
        &[],
    );
    let value = parse_git_index(&bytes).unwrap();
    assert_eq!(value["version"], 4);
    assert_eq!(value["object_format"], "sha1");
    let entries = value["entries"].as_array().unwrap();
    let paths: Vec<&str> = entries
        .iter()
        .map(|entry| entry["path"].as_str().unwrap())
        .collect();
    assert_eq!(
        paths,
        vec!["a", "deep/one.txt", "deep/two.txt", long_path.as_str()]
    );
}

#[test]
fn parses_sha256_indexes() {
    let bytes = build_index(
        2,
        SHA256_LEN,
        &[TestEntry::new("a"), TestEntry::new("b")],
        &[],
    );
    let value = parse_git_index(&bytes).unwrap();
    assert_eq!(value["version"], 2);
    assert_eq!(value["object_format"], "sha256");
    let entries = value["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0]["path"], "a");
    assert_eq!(entries[0]["sha"].as_str().unwrap().len(), 64);
    assert_eq!(entries[1]["path"], "b");

    let v4_bytes = build_index(4, SHA256_LEN, &[TestEntry::new("dir/file.txt")], &[]);
    let v4_value = parse_git_index(&v4_bytes).unwrap();
    assert_eq!(v4_value["version"], 4);
    assert_eq!(v4_value["object_format"], "sha256");
    assert_eq!(v4_value["entries"][0]["path"], "dir/file.txt");
}

#[test]
fn handles_long_path_flag_and_entry_padding() {
    let long_path = "x".repeat(4097);
    let bytes = build_index(
        2,
        SHA1_LEN,
        &[TestEntry::new(&long_path), TestEntry::new("z")],
        &[],
    );
    let value = parse_git_index(&bytes).unwrap();
    let entries = value["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0]["path"].as_str().unwrap().len(), 4097);
    assert_eq!(entries[1]["path"], "z");
}

#[test]
fn rejects_invalid_versions_flags_and_paths() {
    let mut extended_v2 = TestEntry::new("a");
    extended_v2.raw_flag_bits = FLAG_EXTENDED;
    assert!(parse_git_index(&build_index(2, SHA1_LEN, &[extended_v2], &[])).is_err());

    let mut reserved_extended = TestEntry::new("a");
    reserved_extended.extended = Some(0x8000);
    assert!(parse_git_index(&build_index(3, SHA1_LEN, &[reserved_extended], &[])).is_err());

    let mut reserved_low = TestEntry::new("a");
    reserved_low.extended = Some(0x0001);
    assert!(parse_git_index(&build_index(3, SHA1_LEN, &[reserved_low], &[])).is_err());

    let invalid_paths = [
        "",
        "/absolute",
        "../evil",
        "a/./b",
        "a/../b",
        ".git/config",
        "dir//file",
        "regular/",
    ];
    for version in [2, 4] {
        for path in invalid_paths {
            let bytes = build_index(version, SHA1_LEN, &[TestEntry::new(path)], &[]);
            assert!(
                parse_git_index(&bytes).is_err(),
                "version {version} path {path:?}"
            );
        }
    }

    let unsupported_version = build_index(5, SHA1_LEN, &[TestEntry::new("a")], &[]);
    assert!(parse_git_index(&unsupported_version).is_err());
    let old_version = build_index(1, SHA1_LEN, &[TestEntry::new("a")], &[]);
    assert!(parse_git_index(&old_version).is_err());
}

#[test]
fn validates_checksum_padding_and_extensions() {
    let tree = extension(b"TREE", b"\x00 0\ndata");
    let bytes = build_index(2, SHA1_LEN, &[TestEntry::new("a")], &tree);
    assert!(parse_git_index(&bytes).is_ok());

    let mut tampered = bytes.clone();
    let last = tampered.len() - 1;
    tampered[last] ^= 0xff;
    assert!(parse_git_index(&tampered).is_err());

    let content_len = bytes.len() - SHA1_LEN;
    let mut skipped = bytes[..content_len].to_vec();
    skipped.extend_from_slice(&[0u8; SHA1_LEN]);
    assert!(parse_git_index(&skipped).is_ok());

    let mut bad_ext = b"TREE".to_vec();
    bad_ext.extend_from_slice(&100u32.to_be_bytes());
    bad_ext.extend_from_slice(b"short");
    let bytes = build_index(2, SHA1_LEN, &[TestEntry::new("a")], &bad_ext);
    assert!(parse_git_index(&bytes).is_err());

    let bad_signature = extension(b"1234", b"");
    let bytes = build_index(2, SHA1_LEN, &[TestEntry::new("a")], &bad_signature);
    assert!(parse_git_index(&bytes).is_err());

    let mandatory_unknown = extension(b"abcd", b"");
    let bytes = build_index(2, SHA1_LEN, &[TestEntry::new("a")], &mandatory_unknown);
    assert!(parse_git_index(&bytes).is_err());

    let split_link = extension(b"link", &[0u8; 40]);
    let bytes = build_index(2, SHA1_LEN, &[TestEntry::new("a")], &split_link);
    assert!(parse_git_index(&bytes).is_err());

    let mut sparse_entry = TestEntry::new("dir/");
    sparse_entry.mode = 0o040000;
    sparse_entry.extended = Some(EXT_FLAG_SKIP_WORKTREE);
    let sdir = extension(b"sdir", b"");
    let value = parse_git_index(&build_index(3, SHA1_LEN, &[sparse_entry], &sdir)).unwrap();
    assert_eq!(value["entries"][0]["path"], "dir/");
    assert_eq!(value["entries"][0]["mode"], "040000");
    assert_eq!(value["entries"][0]["skip_worktree"], true);

    let mut non_zero_padding = build_index(2, SHA1_LEN, &[TestEntry::new("ab")], &[]);
    // Header (12) + fixed fields (62) + path "ab" (2) + NUL (1) => padding starts here.
    non_zero_padding[12 + 62 + 2 + 1] = 1;
    refresh_checksum(&mut non_zero_padding, SHA1_LEN);
    assert!(parse_git_index(&non_zero_padding).is_err());

    let mut bad_terminator = build_index(2, SHA1_LEN, &[TestEntry::new("ab")], &[]);
    // Header (12) + fixed fields (62) + path "ab" (2) => terminator byte.
    bad_terminator[12 + 62 + 2] = b'x';
    refresh_checksum(&mut bad_terminator, SHA1_LEN);
    assert!(parse_git_index(&bad_terminator).is_err());
}

#[test]
fn rejects_count_bounds_and_truncated_entries() {
    let mut huge = Vec::new();
    huge.extend_from_slice(MAGIC);
    huge.extend_from_slice(&2u32.to_be_bytes());
    huge.extend_from_slice(&((MAX_ENTRIES as u32) + 1).to_be_bytes());
    huge.extend_from_slice(&[0u8; SHA1_LEN]);
    assert!(parse_git_index(&huge).is_err());

    let mut lying = Vec::new();
    lying.extend_from_slice(MAGIC);
    lying.extend_from_slice(&2u32.to_be_bytes());
    lying.extend_from_slice(&1000u32.to_be_bytes());
    lying.extend_from_slice(&[0u8; SHA1_LEN]);
    assert!(parse_git_index(&lying).is_err());
}
