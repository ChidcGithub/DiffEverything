//! Unit tests for the Berkeley DB parser with synthesized btree/hash files.
use super::*;

fn put16(buf: &mut [u8], pos: usize, value: u16) {
    buf[pos..pos + 2].copy_from_slice(&value.to_le_bytes());
}

fn put32(buf: &mut [u8], pos: usize, value: u32) {
    buf[pos..pos + 4].copy_from_slice(&value.to_le_bytes());
}

const PAGE_SIZE: usize = 512;
const HDR: usize = 26;

fn btree_item_value(value: &BTreeValue<'_>) -> Vec<u8> {
    match value {
        BTreeValue::Inline(text) => {
            let mut item = Vec::new();
            item.extend_from_slice(&(text.len() as u16).to_le_bytes());
            item.push(B_KEYDATA);
            item.extend_from_slice(text.as_bytes());
            item
        }
        BTreeValue::Overflow(pgno, len) => {
            let mut item = vec![0u8; 12];
            put16(&mut item, 0, 0);
            item[2] = B_OVERFLOW;
            put32(&mut item, 4, *pgno);
            put32(&mut item, 8, *len);
            item
        }
    }
}

fn btree_leaf_item(key: &str) -> Vec<u8> {
    let mut item = Vec::new();
    item.extend_from_slice(&(key.len() as u16).to_le_bytes());
    item.push(B_KEYDATA);
    item.extend_from_slice(key.as_bytes());
    item
}

enum BTreeValue<'a> {
    Inline(&'a str),
    Overflow(u32, u32),
}

fn build_btree_leaf_page(pgno: u32, pairs: &[(&str, BTreeValue<'_>)]) -> Vec<u8> {
    let mut page = vec![0u8; PAGE_SIZE];
    put32(&mut page, 8, pgno);
    page[24] = 1;
    page[25] = P_LBTREE;
    let mut items: Vec<Vec<u8>> = Vec::new();
    for (key, value) in pairs {
        items.push(btree_leaf_item(key));
        items.push(btree_item_value(value));
    }
    let entries = items.len();
    let mut offsets = Vec::new();
    let mut cursor = PAGE_SIZE;
    for item in &items {
        cursor = cursor
            .checked_sub(item.len())
            .expect("page fits btree items");
        offsets.push(cursor);
        page[cursor..cursor + item.len()].copy_from_slice(item);
    }
    assert!(HDR + entries * 2 <= cursor);
    put16(&mut page, 20, entries as u16);
    put16(&mut page, 22, cursor as u16);
    for (index, offset) in offsets.iter().enumerate() {
        put16(&mut page, HDR + index * 2, *offset as u16);
    }
    page
}

fn build_btree_internal_page(pgno: u32, children: &[(&str, u32)]) -> Vec<u8> {
    let mut page = vec![0u8; PAGE_SIZE];
    put32(&mut page, 8, pgno);
    page[24] = 2;
    page[25] = P_IBTREE;
    let mut items = Vec::new();
    for (key, child) in children {
        let mut item = vec![0u8; 12 + key.len()];
        put16(&mut item, 0, key.len() as u16);
        item[2] = B_KEYDATA;
        put32(&mut item, 4, *child);
        put32(&mut item, 8, 1);
        item[12..].copy_from_slice(key.as_bytes());
        items.push(item);
    }
    let entries = items.len();
    let mut offsets = Vec::new();
    let mut cursor = PAGE_SIZE;
    for item in &items {
        cursor = cursor
            .checked_sub(item.len())
            .expect("page fits internal items");
        offsets.push(cursor);
        page[cursor..cursor + item.len()].copy_from_slice(item);
    }
    put16(&mut page, 20, entries as u16);
    put16(&mut page, 22, cursor as u16);
    for (index, offset) in offsets.iter().enumerate() {
        put16(&mut page, HDR + index * 2, *offset as u16);
    }
    page
}

fn build_overflow_page(pgno: u32, data: &[u8]) -> Vec<u8> {
    let mut page = vec![0u8; PAGE_SIZE];
    put32(&mut page, 8, pgno);
    put32(&mut page, 16, 0);
    put16(&mut page, 20, 1);
    page[25] = P_OVERFLOW;
    put16(&mut page, 22, data.len() as u16);
    page[HDR..HDR + data.len()].copy_from_slice(data);
    page
}

fn build_btree_meta(root: u32, last_pgno: u32, key_count: u32, record_count: u32) -> Vec<u8> {
    let mut page = vec![0u8; PAGE_SIZE];
    put32(&mut page, 8, 0);
    put32(&mut page, 12, BTREE_MAGIC);
    put32(&mut page, 16, 9);
    put32(&mut page, 20, PAGE_SIZE as u32);
    page[24] = 0;
    page[25] = P_BTREEMETA;
    page[26] = 0;
    put32(&mut page, 28, 0);
    put32(&mut page, 32, last_pgno);
    put32(&mut page, 36, 0);
    put32(&mut page, 40, key_count);
    put32(&mut page, 44, record_count);
    put32(&mut page, 48, 0);
    page[52..72].fill(0x11);
    put32(&mut page, 76, 2);
    put32(&mut page, 88, root);
    page
}

fn assemble(pages: &[Vec<u8>]) -> Vec<u8> {
    let mut file = Vec::new();
    for page in pages {
        file.extend_from_slice(page);
    }
    file
}

fn btree_file(use_branch: bool, cycle: bool) -> Vec<u8> {
    let overflow = build_overflow_page(4, b"overflow-value");
    if cycle {
        let branch = build_btree_internal_page(1, &[("", 1)]);
        let meta = build_btree_meta(1, 1, 0, 0);
        return assemble(&[meta, branch]);
    }
    if use_branch {
        let leaf_a = build_btree_leaf_page(
            1,
            &[
                ("alpha", BTreeValue::Inline("one")),
                ("big", BTreeValue::Overflow(4, 14)),
            ],
        );
        let leaf_b = build_btree_leaf_page(2, &[("omega", BTreeValue::Inline("three"))]);
        let branch = build_btree_internal_page(3, &[("", 1), ("m", 2)]);
        let meta = build_btree_meta(3, 4, 3, 3);
        assemble(&[meta, leaf_a, leaf_b, branch, overflow])
    } else {
        let leaf = build_btree_leaf_page(
            1,
            &[
                ("alpha", BTreeValue::Inline("one")),
                ("big", BTreeValue::Inline("overflow-value")),
                ("omega", BTreeValue::Inline("three")),
            ],
        );
        let meta = build_btree_meta(1, 1, 3, 3);
        assemble(&[meta, leaf])
    }
}

enum HashValue<'a> {
    Inline(&'a str),
    Overflow(u32, u32),
}

fn hash_item(data: &[u8], is_overflow: Option<(u32, u32)>) -> Vec<u8> {
    match is_overflow {
        Some((pgno, len)) => {
            let mut item = vec![0u8; 12];
            item[0] = H_OFFPAGE;
            put32(&mut item, 4, pgno);
            put32(&mut item, 8, len);
            item
        }
        None => {
            let mut item = vec![H_KEYDATA];
            item.extend_from_slice(data);
            item
        }
    }
}

fn build_hash_page(pgno: u32, pairs: &[(&str, HashValue<'_>)]) -> Vec<u8> {
    let mut page = vec![0u8; PAGE_SIZE];
    put32(&mut page, 8, pgno);
    page[24] = 0;
    page[25] = P_HASH;
    let mut items = Vec::new();
    for (key, value) in pairs {
        items.push(hash_item(key.as_bytes(), None));
        items.push(match value {
            HashValue::Inline(text) => hash_item(text.as_bytes(), None),
            HashValue::Overflow(pgno, len) => hash_item(&[], Some((*pgno, *len))),
        });
    }
    let entries = items.len();
    let mut offsets = Vec::new();
    let mut cursor = PAGE_SIZE;
    for item in &items {
        cursor = cursor.checked_sub(item.len()).expect("hash page fits");
        offsets.push(cursor);
        page[cursor..cursor + item.len()].copy_from_slice(item);
    }
    assert!(HDR + entries * 2 <= cursor);
    put16(&mut page, 20, entries as u16);
    put16(&mut page, 22, cursor as u16);
    for (index, offset) in offsets.iter().enumerate() {
        put16(&mut page, HDR + index * 2, *offset as u16);
    }
    page
}

fn build_hash_meta(last_pgno: u32, max_bucket: u32, nelem: u32) -> Vec<u8> {
    let mut page = vec![0u8; PAGE_SIZE];
    put32(&mut page, 8, 0);
    put32(&mut page, 12, HASH_MAGIC);
    put32(&mut page, 16, 9);
    put32(&mut page, 20, PAGE_SIZE as u32);
    page[24] = 0;
    page[25] = P_HASHMETA;
    put32(&mut page, 28, 0);
    put32(&mut page, 32, last_pgno);
    put32(&mut page, 40, nelem);
    put32(&mut page, 44, nelem);
    page[52..72].fill(0x22);
    put32(&mut page, 72, max_bucket);
    put32(&mut page, 76, max_bucket.max(1));
    put32(&mut page, 80, max_bucket);
    put32(&mut page, 84, 4);
    put32(&mut page, 88, nelem);
    put32(&mut page, 92, 0x1234);
    page
}

fn hash_file() -> Vec<u8> {
    let meta = build_hash_meta(3, 1, 4);
    let bucket0 = build_hash_page(
        1,
        &[("a", HashValue::Inline("1")), ("b", HashValue::Inline("2"))],
    );
    let bucket1 = build_hash_page(
        2,
        &[
            ("c", HashValue::Inline("3")),
            ("d", HashValue::Overflow(3, 13)),
        ],
    );
    let overflow = build_overflow_page(3, b"hash-overflow");
    assemble(&[meta, bucket0, bucket1, overflow])
}

fn logical_names(value: &Value) -> Vec<&str> {
    value["logical"]["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["key"]["preview"].as_str().unwrap())
        .collect()
}

#[test]
fn parses_btree_metadata_branch_leaf_and_overflow_entries() {
    let bytes = btree_file(true, false);
    let value = parse_berkeley_db(&bytes).expect("valid btree");
    assert_eq!(value["format"], "berkeley-db");
    let meta = &value["physical"]["meta"];
    assert_eq!(meta["magic"], "0x00053162");
    assert_eq!(meta["magic_name"], "BTREE");
    assert_eq!(meta["version"], 9);
    assert_eq!(meta["page_size"], 512);
    assert_eq!(meta["page_type"], P_BTREEMETA);
    assert_eq!(meta["last_pgno"], 4);
    assert_eq!(meta["key_count"], 3);
    assert_eq!(meta["record_count"], 3);
    assert_eq!(meta["endian"], "little");
    assert_eq!(meta["am"]["kind"], "btree");
    assert_eq!(meta["am"]["root"], 3);
    assert_eq!(meta["am"]["minkey"], 2);
    assert_eq!(meta["uid"], "1111111111111111111111111111111111111111");
    assert_eq!(logical_names(&value), vec!["alpha", "big", "omega"]);
    let entries = value["logical"]["entries"].as_array().unwrap();
    assert_eq!(entries[0]["value"]["preview"], "one");
    assert_eq!(entries[1]["value"]["preview"], "overflow-value");
    assert_eq!(entries[2]["value"]["preview"], "three");
    assert_eq!(value["physical"]["pages_visited"], 3);
    assert_eq!(value["physical"]["overflow_pages_visited"], 1);
}

#[test]
fn btree_logical_entries_equal_across_branch_and_overflow_layouts() {
    let left = parse_berkeley_db(&btree_file(true, false)).unwrap();
    let right = parse_berkeley_db(&btree_file(false, false)).unwrap();
    assert_eq!(left["logical"], right["logical"]);
    assert_ne!(left["physical"], right["physical"]);
    assert_eq!(left["logical"]["entries"].as_array().unwrap().len(), 3);
}

#[test]
fn parses_hash_metadata_buckets_and_overflow_entries() {
    let bytes = hash_file();
    let value = parse_berkeley_db(&bytes).expect("valid hash");
    let meta = &value["physical"]["meta"];
    assert_eq!(meta["magic"], "0x00061561");
    assert_eq!(meta["magic_name"], "HASH");
    assert_eq!(meta["page_type"], P_HASHMETA);
    assert_eq!(meta["am"]["kind"], "hash");
    assert_eq!(meta["am"]["max_bucket"], 1);
    assert_eq!(meta["am"]["nelem"], 4);
    assert_eq!(meta["am"]["h_charkey"], 0x1234);
    assert_eq!(meta["am"]["spares"].as_array().unwrap().len(), 32);
    assert_eq!(logical_names(&value), vec!["a", "b", "c", "d"]);
    let entries = value["logical"]["entries"].as_array().unwrap();
    assert_eq!(entries[0]["value"]["preview"], "1");
    assert_eq!(entries[1]["value"]["preview"], "2");
    assert_eq!(entries[2]["value"]["preview"], "3");
    assert_eq!(entries[3]["value"]["preview"], "hash-overflow");
    assert_eq!(value["physical"]["hash_pages_visited"], 2);
    assert_eq!(value["physical"]["overflow_pages_visited"], 1);
}

#[test]
fn rejects_malformed_berkeley_db_inputs_and_cycles() {
    assert!(parse_berkeley_db(b"not bdb").is_err());
    assert!(!is_berkeley_db_header(b"not bdb"));
    let valid = btree_file(true, false);
    assert!(is_berkeley_db_header(&valid));
    assert!(parse_berkeley_db(&valid[..valid.len() - 100]).is_err());

    let mut bad_magic = valid.clone();
    put32(&mut bad_magic, 12, 0x1234);
    assert!(parse_berkeley_db(&bad_magic).is_err());

    let mut encrypted = valid.clone();
    encrypted[24] = 1;
    assert!(parse_berkeley_db(&encrypted).is_err());

    let mut wrong_type = valid.clone();
    wrong_type[25] = P_HASHMETA;
    assert!(!is_berkeley_db_header(&wrong_type));
    assert!(parse_berkeley_db(&wrong_type).is_err());

    let cycle = btree_file(false, true);
    assert!(parse_berkeley_db(&cycle).is_err());

    let mut bad_hash = hash_file();
    // Corrupt the first bucket page type to an unexpected value.
    bad_hash[PAGE_SIZE + 25] = P_BTREEMETA;
    assert!(parse_berkeley_db(&bad_hash).is_err());
}
