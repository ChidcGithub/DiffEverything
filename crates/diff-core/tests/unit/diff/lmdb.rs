//! Unit tests for the LMDB parser with synthesized meta/leaf/branch pages.
use super::*;

fn put_uint(buf: &mut [u8], pos: usize, width: usize, endian: Endian, value: u64) {
    match endian {
        Endian::Little => {
            let bytes = value.to_le_bytes();
            buf[pos..pos + width].copy_from_slice(&bytes[..width]);
        }
        Endian::Big => {
            let bytes = value.to_be_bytes();
            buf[pos..pos + width].copy_from_slice(&bytes[8 - width..]);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn encode_db(
    flags: u16,
    depth: u16,
    branch_pages: u64,
    leaf_pages: u64,
    overflow_pages: u64,
    entries: u64,
    root: u64,
    ptr_size: usize,
    endian: Endian,
) -> Vec<u8> {
    let mut buf = vec![0u8; 8 + ptr_size * 5];
    put_uint(&mut buf, 0, 4, endian, 0);
    put_uint(&mut buf, 4, 2, endian, u64::from(flags));
    put_uint(&mut buf, 6, 2, endian, u64::from(depth));
    put_uint(&mut buf, 8, ptr_size, endian, branch_pages);
    put_uint(&mut buf, 8 + ptr_size, ptr_size, endian, leaf_pages);
    put_uint(&mut buf, 8 + ptr_size * 2, ptr_size, endian, overflow_pages);
    put_uint(&mut buf, 8 + ptr_size * 3, ptr_size, endian, entries);
    put_uint(&mut buf, 8 + ptr_size * 4, ptr_size, endian, root);
    buf
}

#[allow(clippy::too_many_arguments)]
fn build_meta_page(
    page_index: u64,
    ptr_size: usize,
    endian: Endian,
    page_size: usize,
    map_size: u64,
    main_root: u64,
    main_flags: u16,
    main_depth: u16,
    branch_pages: u64,
    leaf_pages: u64,
    entries: u64,
    last_pgno: u64,
    txnid: u64,
) -> Vec<u8> {
    let header_size = ptr_size + 8;
    let mut page = vec![0u8; page_size];
    put_uint(&mut page, 0, ptr_size, endian, page_index);
    put_uint(&mut page, ptr_size + 2, 2, endian, u64::from(P_META));
    let meta = header_size;
    put_uint(&mut page, meta, 4, endian, u64::from(MDB_MAGIC));
    put_uint(&mut page, meta + 4, 4, endian, u64::from(MDB_DATA_VERSION));
    put_uint(&mut page, meta + 8, ptr_size, endian, 0);
    put_uint(&mut page, meta + 8 + ptr_size, ptr_size, endian, map_size);
    let free_offset = meta + 8 + ptr_size * 2;
    let free_db = encode_db(0, 0, 0, 0, 0, 0, u64::MAX, ptr_size, endian);
    page[free_offset..free_offset + free_db.len()].copy_from_slice(&free_db);
    put_uint(&mut page, free_offset, 4, endian, page_size as u64);
    let main_offset = free_offset + free_db.len();
    let main_db = encode_db(
        main_flags,
        main_depth,
        branch_pages,
        leaf_pages,
        0,
        entries,
        main_root,
        ptr_size,
        endian,
    );
    page[main_offset..main_offset + main_db.len()].copy_from_slice(&main_db);
    let last_offset = main_offset + main_db.len();
    put_uint(&mut page, last_offset, ptr_size, endian, last_pgno);
    put_uint(&mut page, last_offset + ptr_size, ptr_size, endian, txnid);
    page
}

struct NodeSpec {
    key: Vec<u8>,
    payload: Vec<u8>,
    flags: u16,
    data_size: u32,
}

impl NodeSpec {
    fn value(key: &str, value: &str) -> Self {
        Self {
            key: key.as_bytes().to_vec(),
            payload: value.as_bytes().to_vec(),
            flags: 0,
            data_size: value.len() as u32,
        }
    }

    fn with_flags(key: &str, payload: Vec<u8>, flags: u16, data_size: u32) -> Self {
        Self {
            key: key.as_bytes().to_vec(),
            payload,
            flags,
            data_size,
        }
    }
}

fn build_leaf_page(
    pgno: u64,
    ptr_size: usize,
    endian: Endian,
    page_size: usize,
    nodes: &[NodeSpec],
) -> Vec<u8> {
    let header_size = ptr_size + 8;
    let mut page = vec![0u8; page_size];
    put_uint(&mut page, 0, ptr_size, endian, pgno);
    put_uint(&mut page, ptr_size + 2, 2, endian, u64::from(P_LEAF));
    let mut offsets = Vec::new();
    let mut cursor = page_size;
    for node in nodes {
        let mut bytes = Vec::new();
        let lo = (node.data_size & 0xffff) as u16;
        let hi = (node.data_size >> 16) as u16;
        match endian {
            Endian::Little => {
                bytes.extend_from_slice(&lo.to_le_bytes());
                bytes.extend_from_slice(&hi.to_le_bytes());
            }
            Endian::Big => {
                bytes.extend_from_slice(&hi.to_be_bytes());
                bytes.extend_from_slice(&lo.to_be_bytes());
            }
        }
        match endian {
            Endian::Little => bytes.extend_from_slice(&node.flags.to_le_bytes()),
            Endian::Big => bytes.extend_from_slice(&node.flags.to_be_bytes()),
        }
        match endian {
            Endian::Little => bytes.extend_from_slice(&(node.key.len() as u16).to_le_bytes()),
            Endian::Big => bytes.extend_from_slice(&(node.key.len() as u16).to_be_bytes()),
        }
        bytes.extend_from_slice(&node.key);
        bytes.extend_from_slice(&node.payload);
        cursor = cursor.checked_sub(bytes.len()).expect("leaf page has room");
        offsets.push(cursor);
        page[cursor..cursor + bytes.len()].copy_from_slice(&bytes);
    }
    let lower = header_size + nodes.len() * 2;
    assert!(lower <= cursor, "leaf page overflow");
    put_uint(&mut page, ptr_size + 4, 2, endian, lower as u64);
    put_uint(&mut page, ptr_size + 6, 2, endian, cursor as u64);
    for (index, offset) in offsets.iter().enumerate() {
        put_uint(
            &mut page,
            header_size + index * 2,
            2,
            endian,
            *offset as u64,
        );
    }
    page
}

fn build_branch_page(
    pgno: u64,
    ptr_size: usize,
    endian: Endian,
    page_size: usize,
    children: &[(&str, u64)],
) -> Vec<u8> {
    let header_size = ptr_size + 8;
    let mut page = vec![0u8; page_size];
    put_uint(&mut page, 0, ptr_size, endian, pgno);
    put_uint(&mut page, ptr_size + 2, 2, endian, u64::from(P_BRANCH));
    let mut offsets = Vec::new();
    let mut cursor = page_size;
    for (key, child) in children {
        let mut bytes = Vec::new();
        let lo = (*child & 0xffff) as u16;
        let hi = ((*child >> 16) & 0xffff) as u16;
        let top = ((*child >> 32) & 0xffff) as u16;
        match endian {
            Endian::Little => {
                bytes.extend_from_slice(&lo.to_le_bytes());
                bytes.extend_from_slice(&hi.to_le_bytes());
                bytes.extend_from_slice(&top.to_le_bytes());
            }
            Endian::Big => {
                bytes.extend_from_slice(&hi.to_be_bytes());
                bytes.extend_from_slice(&lo.to_be_bytes());
                bytes.extend_from_slice(&top.to_be_bytes());
            }
        }
        match endian {
            Endian::Little => bytes.extend_from_slice(&(key.len() as u16).to_le_bytes()),
            Endian::Big => bytes.extend_from_slice(&(key.len() as u16).to_be_bytes()),
        }
        bytes.extend_from_slice(key.as_bytes());
        cursor = cursor
            .checked_sub(bytes.len())
            .expect("branch page has room");
        offsets.push(cursor);
        page[cursor..cursor + bytes.len()].copy_from_slice(&bytes);
    }
    let lower = header_size + children.len() * 2;
    assert!(lower <= cursor);
    put_uint(&mut page, ptr_size + 4, 2, endian, lower as u64);
    put_uint(&mut page, ptr_size + 6, 2, endian, cursor as u64);
    for (index, offset) in offsets.iter().enumerate() {
        put_uint(
            &mut page,
            header_size + index * 2,
            2,
            endian,
            *offset as u64,
        );
    }
    page
}

fn build_overflow_page(
    pgno: u64,
    ptr_size: usize,
    endian: Endian,
    page_size: usize,
    data: &[u8],
) -> Vec<u8> {
    let header_size = ptr_size + 8;
    let mut page = vec![0u8; page_size];
    put_uint(&mut page, 0, ptr_size, endian, pgno);
    put_uint(&mut page, ptr_size + 2, 2, endian, u64::from(P_OVERFLOW));
    put_uint(&mut page, ptr_size + 4, 4, endian, 1);
    page[header_size..header_size + data.len()].copy_from_slice(data);
    page
}

fn pgno_bytes(pgno: u64, ptr_size: usize, endian: Endian) -> Vec<u8> {
    let mut bytes = vec![0u8; ptr_size];
    put_uint(&mut bytes, 0, ptr_size, endian, pgno);
    bytes
}

fn build_layout_file(
    ptr_size: usize,
    endian: Endian,
    page_size: usize,
    txnid: u64,
    use_branch: bool,
) -> Vec<u8> {
    let pages_count = 7usize;
    let mut pages = vec![vec![0u8; page_size]; pages_count];
    let overflow_value = b"overflow-value";
    let sub_leaf = build_leaf_page(
        5,
        ptr_size,
        endian,
        page_size,
        &[NodeSpec::value("inside", "nested-value")],
    );
    pages[5] = sub_leaf;
    pages[4] = build_overflow_page(4, ptr_size, endian, page_size, overflow_value);
    let sub_db = encode_db(0, 1, 0, 1, 0, 1, 5, ptr_size, endian);
    let sub_db_len = sub_db.len() as u32;
    let big_node = NodeSpec::with_flags(
        "big",
        pgno_bytes(4, ptr_size, endian),
        F_BIGDATA,
        overflow_value.len() as u32,
    );
    let sub_node = NodeSpec::with_flags("subdb", sub_db, F_SUBDATA, sub_db_len);
    if use_branch {
        pages[2] = build_leaf_page(
            2,
            ptr_size,
            endian,
            page_size,
            &[NodeSpec::value("alpha", "one"), big_node, sub_node],
        );
        pages[6] = build_leaf_page(
            6,
            ptr_size,
            endian,
            page_size,
            &[NodeSpec::value("omega", "three")],
        );
        pages[3] = build_branch_page(3, ptr_size, endian, page_size, &[("", 2), ("m", 6)]);
        pages[0] = build_meta_page(
            0,
            ptr_size,
            endian,
            page_size,
            1 << 20,
            3,
            0,
            2,
            1,
            2,
            4,
            6,
            txnid,
        );
        pages[1] = build_meta_page(
            1,
            ptr_size,
            endian,
            page_size,
            1 << 20,
            3,
            0,
            2,
            1,
            2,
            4,
            6,
            txnid.saturating_sub(1),
        );
    } else {
        // Single leaf root with the same logical entries (different layout).
        pages[2] = build_leaf_page(
            2,
            ptr_size,
            endian,
            page_size,
            &[
                NodeSpec::value("alpha", "one"),
                big_node,
                NodeSpec::value("omega", "three"),
                sub_node,
            ],
        );
        pages[0] = build_meta_page(
            0,
            ptr_size,
            endian,
            page_size,
            2 << 20,
            2,
            0,
            1,
            0,
            1,
            4,
            2,
            txnid + 10,
        );
        pages[1] = build_meta_page(
            1,
            ptr_size,
            endian,
            page_size,
            2 << 20,
            2,
            0,
            1,
            0,
            1,
            4,
            2,
            txnid,
        );
    }
    let mut file = Vec::new();
    for page in pages {
        file.extend_from_slice(&page);
    }
    file
}

#[test]
fn parses_meta_pages_branch_leaf_overflow_and_subdatabase() {
    let bytes = build_layout_file(8, Endian::Little, 4096, 42, true);
    let value = parse_lmdb(&bytes).expect("valid lmdb");
    assert_eq!(value["format"], "lmdb");
    let physical = &value["physical"];
    assert_eq!(physical["page_size"], 4096);
    assert_eq!(physical["pointer_size"], 8);
    assert_eq!(physical["endian"], "little");
    assert_eq!(physical["map_size"], 1 << 20);
    assert_eq!(physical["txnid"], 42);
    assert_eq!(physical["last_pgno"], 6);
    assert_eq!(physical["active_meta_page"], 0);
    assert_eq!(physical["meta_pages"].as_array().unwrap().len(), 2);
    assert_eq!(physical["meta_pages"][0]["txnid"], 42);
    assert_eq!(physical["meta_pages"][1]["txnid"], 41);
    assert_eq!(physical["main_db"]["root"], 3);
    assert_eq!(physical["main_db"]["depth"], 2);
    assert_eq!(physical["main_db"]["entries"], 4);
    assert_eq!(physical["free_db"]["flags"], 0);
    assert_eq!(physical["summary"]["pages_visited"], 4);
    assert_eq!(physical["summary"]["branch_pages_visited"], 1);
    assert_eq!(physical["summary"]["leaf_pages_visited"], 3);

    let entries = value["logical"]["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 4);
    let names: Vec<&str> = entries
        .iter()
        .map(|entry| entry["key"]["preview"].as_str().unwrap())
        .collect();
    assert_eq!(names, vec!["alpha", "big", "omega", "subdb"]);
    assert_eq!(entries[0]["value"]["preview"], "one");
    assert_eq!(entries[1]["value"]["preview"], "overflow-value");
    assert_eq!(entries[2]["value"]["preview"], "three");
    assert_eq!(entries[3]["kind"], "named_database");
    assert_eq!(entries[3]["entries"][0]["key"]["preview"], "inside");
    assert_eq!(entries[3]["entries"][0]["value"]["preview"], "nested-value");
}

#[test]
fn logical_entries_match_across_physical_layouts() {
    let left = parse_lmdb(&build_layout_file(8, Endian::Little, 4096, 42, true)).unwrap();
    let right = parse_lmdb(&build_layout_file(8, Endian::Little, 4096, 7, false)).unwrap();
    assert_eq!(left["logical"], right["logical"]);
    assert_ne!(left["physical"], right["physical"]);
    assert_eq!(left["logical"]["entries"].as_array().unwrap().len(), 4);
}

#[test]
fn parses_32bit_and_big_endian_layouts() {
    let leaf = build_leaf_page(
        2,
        4,
        Endian::Little,
        1024,
        &[NodeSpec::value("key", "value-32")],
    );
    let meta0 = build_meta_page(0, 4, Endian::Little, 1024, 1 << 20, 2, 0, 1, 0, 1, 1, 2, 5);
    let meta1 = build_meta_page(1, 4, Endian::Little, 1024, 1 << 20, 2, 0, 1, 0, 1, 1, 2, 4);
    let mut bytes = Vec::new();
    bytes.extend_from_slice(&meta0);
    bytes.extend_from_slice(&meta1);
    bytes.extend_from_slice(&leaf);
    let value = parse_lmdb(&bytes).expect("valid 32-bit lmdb");
    assert_eq!(value["physical"]["pointer_size"], 4);
    assert_eq!(value["physical"]["page_size"], 1024);
    assert_eq!(value["logical"]["entries"][0]["key"]["preview"], "key");
    assert_eq!(
        value["logical"]["entries"][0]["value"]["preview"],
        "value-32"
    );

    let leaf_be = build_leaf_page(
        2,
        8,
        Endian::Big,
        4096,
        &[NodeSpec::value("be", "big-endian-value")],
    );
    let meta0_be = build_meta_page(0, 8, Endian::Big, 4096, 1 << 20, 2, 0, 1, 0, 1, 1, 2, 9);
    let meta1_be = build_meta_page(1, 8, Endian::Big, 4096, 1 << 20, 2, 0, 1, 0, 1, 1, 2, 8);
    let mut bytes_be = Vec::new();
    bytes_be.extend_from_slice(&meta0_be);
    bytes_be.extend_from_slice(&meta1_be);
    bytes_be.extend_from_slice(&leaf_be);
    let value_be = parse_lmdb(&bytes_be).expect("valid big-endian lmdb");
    assert_eq!(value_be["physical"]["endian"], "big");
    assert_eq!(value_be["logical"]["entries"][0]["key"]["preview"], "be");
    assert_eq!(
        value_be["logical"]["entries"][0]["value"]["preview"],
        "big-endian-value"
    );
}

#[test]
fn picks_higher_txnid_meta_page() {
    let leaf = build_leaf_page(2, 8, Endian::Little, 4096, &[NodeSpec::value("a", "b")]);
    let meta0 = build_meta_page(0, 8, Endian::Little, 4096, 1 << 20, 2, 0, 1, 0, 1, 1, 2, 3);
    let meta1 = build_meta_page(1, 8, Endian::Little, 4096, 1 << 20, 2, 0, 1, 0, 1, 1, 2, 8);
    let mut bytes = Vec::new();
    bytes.extend_from_slice(&meta0);
    bytes.extend_from_slice(&meta1);
    bytes.extend_from_slice(&leaf);
    let value = parse_lmdb(&bytes).unwrap();
    assert_eq!(value["physical"]["active_meta_page"], 1);
    assert_eq!(value["physical"]["txnid"], 8);
}

#[test]
fn rejects_malformed_lmdb_inputs_and_cycles() {
    assert!(parse_lmdb(b"not lmdb").is_err());
    let valid = build_layout_file(8, Endian::Little, 4096, 42, true);
    assert!(parse_lmdb(&valid[..valid.len() - 100]).is_err());
    let mut bad_magic = valid.clone();
    bad_magic[16] = 0;
    assert!(parse_lmdb(&bad_magic).is_err());
    assert!(!is_lmdb_header(&bad_magic));

    // Branch page that references itself creates a cycle and must be rejected.
    let page_size = 4096;
    let mut pages = vec![vec![0u8; page_size]; 3];
    pages[2] = build_branch_page(2, 8, Endian::Little, page_size, &[("", 2)]);
    pages[0] = build_meta_page(
        0,
        8,
        Endian::Little,
        page_size,
        1 << 20,
        2,
        0,
        1,
        1,
        0,
        0,
        2,
        1,
    );
    pages[1] = pages[0].clone();
    pages[1][..8].copy_from_slice(&1u64.to_le_bytes());
    let mut cyclic = Vec::new();
    for page in pages {
        cyclic.extend_from_slice(&page);
    }
    assert!(parse_lmdb(&cyclic).is_err());

    // Page size that is not a power of two is rejected.
    let mut bad_page_size = valid;
    bad_page_size[40..44].copy_from_slice(&3000u32.to_le_bytes());
    assert!(parse_lmdb(&bad_page_size).is_err());
}
