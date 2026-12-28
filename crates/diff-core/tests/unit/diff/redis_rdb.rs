//! Unit tests for the Redis RDB parser with synthesized RDB snapshots.
use super::*;

fn write_len(len: u64) -> Vec<u8> {
    if len < 64 {
        vec![len as u8]
    } else if len < (1 << 14) {
        vec![0x40 | ((len >> 8) as u8), (len & 0xFF) as u8]
    } else if len <= u64::from(u32::MAX) {
        let mut out = vec![0x80];
        out.extend_from_slice(&(len as u32).to_be_bytes());
        out
    } else {
        let mut out = vec![0x81];
        out.extend_from_slice(&len.to_be_bytes());
        out
    }
}

fn write_string(value: &[u8]) -> Vec<u8> {
    let mut out = write_len(value.len() as u64);
    out.extend_from_slice(value);
    out
}

fn write_int16(value: i16) -> Vec<u8> {
    let mut out = vec![0xC1];
    out.extend_from_slice(&value.to_le_bytes());
    out
}

fn write_int32(value: i32) -> Vec<u8> {
    let mut out = vec![0xC2];
    out.extend_from_slice(&value.to_le_bytes());
    out
}

fn write_lzf_encoded(compressed: &[u8], original_len: usize) -> Vec<u8> {
    let mut out = vec![0xC3];
    out.extend_from_slice(&write_len(compressed.len() as u64));
    out.extend_from_slice(&write_len(original_len as u64));
    out.extend_from_slice(compressed);
    out
}

fn old_score(score: &str) -> Vec<u8> {
    let mut out = vec![score.len() as u8];
    out.extend_from_slice(score.as_bytes());
    out
}

fn key_header(rdb_type: u8, key: &str) -> Vec<u8> {
    let mut out = vec![rdb_type];
    out.extend_from_slice(&write_string(key.as_bytes()));
    out
}

fn append_checksum(rdb: &mut Vec<u8>) {
    let checksum = redis_crc64(rdb);
    rdb.extend_from_slice(&checksum.to_le_bytes());
}

// --- listpack test helpers -------------------------------------------------

fn lp_backlen(len: usize) -> Vec<u8> {
    if len <= 127 {
        vec![len as u8]
    } else if len < 16_383 {
        vec![(len >> 7) as u8, ((len & 127) | 128) as u8]
    } else if len < 2_097_151 {
        vec![
            (len >> 14) as u8,
            (((len >> 7) & 127) | 128) as u8,
            ((len & 127) | 128) as u8,
        ]
    } else if len < 268_435_455 {
        vec![
            (len >> 21) as u8,
            (((len >> 14) & 127) | 128) as u8,
            (((len >> 7) & 127) | 128) as u8,
            ((len & 127) | 128) as u8,
        ]
    } else {
        vec![
            (len >> 28) as u8,
            (((len >> 21) & 127) | 128) as u8,
            (((len >> 14) & 127) | 128) as u8,
            (((len >> 7) & 127) | 128) as u8,
            ((len & 127) | 128) as u8,
        ]
    }
}

fn lp_entry(encoded: &[u8]) -> Vec<u8> {
    let mut out = encoded.to_vec();
    out.extend_from_slice(&lp_backlen(encoded.len()));
    out
}

fn lp_pack(entries: &[Vec<u8>]) -> Vec<u8> {
    let mut body = Vec::new();
    for entry in entries {
        body.extend_from_slice(&lp_entry(entry));
    }
    let total = 6 + body.len() + 1;
    let count = if entries.len() >= usize::from(u16::MAX) {
        u16::MAX
    } else {
        entries.len() as u16
    };
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(&(total as u32).to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&body);
    out.push(0xFF);
    out
}

fn lp_str(value: &[u8]) -> Vec<u8> {
    let len = value.len();
    let mut out = Vec::new();
    if len < 64 {
        out.push(0x80 | len as u8);
    } else if len < 4096 {
        out.push(0xE0 | ((len >> 8) as u8 & 0x0F));
        out.push((len & 0xFF) as u8);
    } else {
        out.push(0xF0);
        out.extend_from_slice(&(len as u32).to_le_bytes());
    }
    out.extend_from_slice(value);
    out
}

fn lp_u7(value: u8) -> Vec<u8> {
    assert!(value <= 127);
    vec![value]
}

fn lp_i13(value: i64) -> Vec<u8> {
    assert!((-4096..=4095).contains(&value));
    let encoded = if value < 0 {
        (value + 8192) as u16
    } else {
        value as u16
    };
    vec![0xC0 | ((encoded >> 8) as u8 & 0x1F), (encoded & 0xFF) as u8]
}

fn lp_i16(value: i16) -> Vec<u8> {
    let mut out = vec![0xF1];
    out.extend_from_slice(&value.to_le_bytes());
    out
}

fn lp_i24(value: i32) -> Vec<u8> {
    let raw = (value as u32) & 0xFF_FFFF;
    vec![
        0xF2,
        (raw & 0xFF) as u8,
        ((raw >> 8) & 0xFF) as u8,
        ((raw >> 16) & 0xFF) as u8,
    ]
}

fn lp_i32(value: i32) -> Vec<u8> {
    let mut out = vec![0xF3];
    out.extend_from_slice(&value.to_le_bytes());
    out
}

fn lp_i64(value: i64) -> Vec<u8> {
    let mut out = vec![0xF4];
    out.extend_from_slice(&value.to_le_bytes());
    out
}

// --- ziplist test helpers --------------------------------------------------

fn zl_prevlen(len: usize) -> Vec<u8> {
    if len < 254 {
        vec![len as u8]
    } else {
        let mut out = vec![254];
        out.extend_from_slice(&(len as u32).to_le_bytes());
        out
    }
}

fn ziplist(entries: &[Vec<u8>]) -> Vec<u8> {
    let mut body = Vec::new();
    let mut prev_size = 0usize;
    let mut last_offset = 10usize;
    for entry in entries {
        last_offset = 10 + body.len();
        body.extend_from_slice(&zl_prevlen(prev_size));
        body.extend_from_slice(entry);
        prev_size = zl_prevlen(prev_size).len() + entry.len();
    }
    let total = 10 + body.len() + 1;
    let count = if entries.len() >= usize::from(u16::MAX) {
        u16::MAX
    } else {
        entries.len() as u16
    };
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(&(total as u32).to_le_bytes());
    out.extend_from_slice(&(last_offset as u32).to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&body);
    out.push(0xFF);
    out
}

fn zl_str(value: &[u8]) -> Vec<u8> {
    let len = value.len();
    let mut out = Vec::new();
    if len <= 63 {
        out.push(len as u8);
    } else if len <= 16_383 {
        out.push(0x40 | ((len >> 8) as u8 & 0x3F));
        out.push((len & 0xFF) as u8);
    } else {
        out.push(0x80);
        out.extend_from_slice(&(len as u32).to_be_bytes());
    }
    out.extend_from_slice(value);
    out
}

fn zl_i8(value: i8) -> Vec<u8> {
    vec![0xFE, value as u8]
}

fn zl_i16(value: i16) -> Vec<u8> {
    let mut out = vec![0xC0];
    out.extend_from_slice(&value.to_le_bytes());
    out
}

fn zl_i24(value: i32) -> Vec<u8> {
    let raw = (value as u32) & 0xFF_FFFF;
    vec![
        0xF0,
        (raw & 0xFF) as u8,
        ((raw >> 8) & 0xFF) as u8,
        ((raw >> 16) & 0xFF) as u8,
    ]
}

fn zl_i32(value: i32) -> Vec<u8> {
    let mut out = vec![0xD0];
    out.extend_from_slice(&value.to_le_bytes());
    out
}

fn zl_i64(value: i64) -> Vec<u8> {
    let mut out = vec![0xE0];
    out.extend_from_slice(&value.to_le_bytes());
    out
}

fn zl_int(value: i64) -> Vec<u8> {
    if (0..=12).contains(&value) {
        vec![0xF1 + value as u8]
    } else if i8::try_from(value).is_ok() {
        zl_i8(value as i8)
    } else if i16::try_from(value).is_ok() {
        zl_i16(value as i16)
    } else if (-8_388_608..=8_388_607).contains(&value) {
        zl_i24(value as i32)
    } else if i32::try_from(value).is_ok() {
        zl_i32(value as i32)
    } else {
        zl_i64(value)
    }
}

// --- intset / zipmap test helpers -----------------------------------------

fn intset_blob(bits: u32, values: &[i64]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&bits.to_le_bytes());
    out.extend_from_slice(&(values.len() as u32).to_le_bytes());
    for value in values {
        match bits {
            2 => out.extend_from_slice(&(*value as i16).to_le_bytes()),
            4 => out.extend_from_slice(&(*value as i32).to_le_bytes()),
            8 => out.extend_from_slice(&value.to_le_bytes()),
            _ => panic!("unsupported test intset width"),
        }
    }
    out
}

fn zipmap_length_bytes(len: usize) -> Vec<u8> {
    if len < 254 {
        vec![len as u8]
    } else {
        let mut out = vec![254];
        out.extend_from_slice(&(len as u32).to_le_bytes());
        out
    }
}

fn zipmap_blob(entries: &[(&[u8], &[u8])], free: u8) -> Vec<u8> {
    let mut out = vec![if entries.len() < 254 {
        entries.len() as u8
    } else {
        254
    }];
    for (key, value) in entries {
        out.extend_from_slice(&zipmap_length_bytes(key.len()));
        out.extend_from_slice(key);
        out.extend_from_slice(&zipmap_length_bytes(value.len()));
        out.push(free);
        out.extend_from_slice(value);
        out.extend(std::iter::repeat_n(b'~', usize::from(free)));
    }
    out.push(0xFF);
    out
}

fn single_key_rdb(version: &str, rdb_type: u8, key: &str, value: &[u8]) -> Vec<u8> {
    let mut rdb = format!("REDIS{version}").into_bytes();
    rdb.extend_from_slice(&key_header(rdb_type, key));
    rdb.extend_from_slice(value);
    rdb.push(255);
    rdb.extend_from_slice(&[0u8; 8]);
    rdb
}

fn base_rdb(version: &str) -> Vec<u8> {
    let mut rdb = format!("REDIS{version}").into_bytes();
    // AUX redis-ver "7.0.0"
    rdb.push(250);
    rdb.extend_from_slice(&write_string(b"redis-ver"));
    rdb.extend_from_slice(&write_string(b"7.0.0"));
    // AUX redis-bits "64"
    rdb.push(250);
    rdb.extend_from_slice(&write_string(b"redis-bits"));
    rdb.extend_from_slice(&write_string(b"64"));
    // MODULE_AUX with a module id and an empty module opcode stream (EOF=0)
    rdb.push(247);
    rdb.extend_from_slice(&write_len(1234));
    rdb.extend_from_slice(&write_len(2)); // when_opcode = RDB_MODULE_OPCODE_UINT
    rdb.extend_from_slice(&write_len(1)); // when
    rdb.extend_from_slice(&write_len(0)); // module opcode EOF
    // FUNCTION2 payload
    rdb.push(245);
    rdb.extend_from_slice(&write_string(b"#!lua name=lib\n"));
    // HASH_TEMPLATE id=1 fields a, b
    rdb.push(242);
    rdb.extend_from_slice(&write_len(1));
    rdb.extend_from_slice(&write_len(2));
    rdb.extend_from_slice(&write_string(b"a"));
    rdb.extend_from_slice(&write_string(b"b"));
    // SELECTDB 0 + RESIZEDB
    rdb.push(254);
    rdb.extend_from_slice(&write_len(0));
    rdb.push(251);
    rdb.extend_from_slice(&write_len(20));
    rdb.extend_from_slice(&write_len(4));
    // String key with expiry
    rdb.push(252);
    rdb.extend_from_slice(&1_700_000_000_000i64.to_le_bytes());
    rdb.extend_from_slice(&key_header(0, "greeting"));
    rdb.extend_from_slice(&write_string(b"hello"));
    // Integer-encoded string
    rdb.extend_from_slice(&key_header(0, "counter"));
    rdb.extend_from_slice(&write_int16(-1234));
    // LZF-encoded string with a back-reference (10 x 'a')
    rdb.extend_from_slice(&key_header(0, "lzf"));
    rdb.extend_from_slice(&write_lzf_encoded(&[0x00, b'a', 0xE0, 0x00, 0x00], 10));
    // Integer-encoded int32
    rdb.extend_from_slice(&key_header(0, "wide"));
    rdb.extend_from_slice(&write_int32(100_000));
    // List
    rdb.extend_from_slice(&key_header(1, "list"));
    rdb.extend_from_slice(&write_len(2));
    rdb.extend_from_slice(&write_string(b"a"));
    rdb.extend_from_slice(&write_string(b"b"));
    // Set
    rdb.extend_from_slice(&key_header(2, "set"));
    rdb.extend_from_slice(&write_len(2));
    rdb.extend_from_slice(&write_string(b"y"));
    rdb.extend_from_slice(&write_string(b"x"));
    // Zset old double scoring
    rdb.extend_from_slice(&key_header(3, "zset"));
    rdb.extend_from_slice(&write_len(2));
    rdb.extend_from_slice(&write_string(b"m1"));
    rdb.extend_from_slice(&old_score("1.5"));
    rdb.extend_from_slice(&write_string(b"m2"));
    rdb.extend_from_slice(&old_score("-2"));
    // Zset2 binary doubles
    rdb.extend_from_slice(&key_header(5, "zset2"));
    rdb.extend_from_slice(&write_len(1));
    rdb.extend_from_slice(&write_string(b"member"));
    rdb.extend_from_slice(&3.25f64.to_le_bytes());
    // Hash
    rdb.extend_from_slice(&key_header(4, "hash"));
    rdb.extend_from_slice(&write_len(2));
    rdb.extend_from_slice(&write_string(b"f2"));
    rdb.extend_from_slice(&write_string(b"v2"));
    rdb.extend_from_slice(&write_string(b"f1"));
    rdb.extend_from_slice(&write_string(b"v1"));
    // Hash metadata with TTL (type 24): minExpire + len + [ttl, field, value]
    rdb.extend_from_slice(&key_header(24, "hash_meta"));
    rdb.extend_from_slice(&1_700_000_001_000i64.to_le_bytes());
    rdb.extend_from_slice(&write_len(1));
    rdb.extend_from_slice(&write_len(100));
    rdb.extend_from_slice(&write_string(b"field"));
    rdb.extend_from_slice(&write_string(b"value"));
    // Hash listpack (type 16)
    rdb.extend_from_slice(&key_header(16, "hash_lp"));
    rdb.extend_from_slice(&write_string(b"LPBLOB"));
    // Hash listpack with TTL (type 25): minExpire + blob
    rdb.extend_from_slice(&key_header(25, "hash_lp_ex"));
    rdb.extend_from_slice(&1_700_000_002_000i64.to_le_bytes());
    rdb.extend_from_slice(&write_string(b"LPEX"));
    // Zipmap (type 9)
    rdb.extend_from_slice(&key_header(9, "zipmap"));
    rdb.extend_from_slice(&write_string(b"ZIPMAP"));
    // Intset (type 11): encoding=2, len=2, values 1, 2
    rdb.extend_from_slice(&key_header(11, "intset"));
    let mut intset = Vec::new();
    intset.extend_from_slice(&2u32.to_le_bytes());
    intset.extend_from_slice(&2u32.to_le_bytes());
    intset.extend_from_slice(&1i16.to_le_bytes());
    intset.extend_from_slice(&2i16.to_le_bytes());
    rdb.extend_from_slice(&write_string(&intset));
    // Set listpack ex (type 34): minExpire + blob
    rdb.extend_from_slice(&key_header(34, "set_ex"));
    rdb.extend_from_slice(&1_700_000_003_000i64.to_le_bytes());
    rdb.extend_from_slice(&write_string(b"SETLPEX"));
    // Quicklist2 (type 18): count, [container, blob]*
    // Container 1 is a plain element, container 2 is a listpack node.
    rdb.extend_from_slice(&key_header(18, "quicklist"));
    rdb.extend_from_slice(&write_len(2));
    rdb.extend_from_slice(&write_len(1));
    rdb.extend_from_slice(&write_string(b"node1"));
    rdb.extend_from_slice(&write_len(2));
    let quicklist_node = lp_pack(&[lp_str(b"node2"), lp_u7(42)]);
    rdb.extend_from_slice(&write_string(&quicklist_node));
    // Stream listpacks (type 15): listpack count, nodekey(16), blob, len, last ms/seq, cgroups
    rdb.extend_from_slice(&key_header(15, "stream"));
    rdb.extend_from_slice(&write_len(1));
    rdb.extend_from_slice(&write_string(b"0123456789abcdef"));
    rdb.extend_from_slice(&write_string(b"STREAMLP"));
    rdb.extend_from_slice(&write_len(1));
    rdb.extend_from_slice(&write_len(5));
    rdb.extend_from_slice(&write_len(6));
    rdb.extend_from_slice(&write_len(0));
    // Module value (type 7): module id + opcode stream
    rdb.extend_from_slice(&key_header(7, "module"));
    rdb.extend_from_slice(&write_len(5678));
    rdb.extend_from_slice(&write_len(2)); // UINT
    rdb.extend_from_slice(&write_len(42));
    rdb.extend_from_slice(&write_len(5)); // STRING
    rdb.extend_from_slice(&write_string(b"module-string"));
    rdb.extend_from_slice(&write_len(0));
    // Second database with a key
    rdb.push(254);
    rdb.extend_from_slice(&write_len(2));
    rdb.extend_from_slice(&key_header(0, "second"));
    rdb.extend_from_slice(&write_string(b"db2"));
    // EOF + checksum (0 = disabled)
    rdb.push(255);
    rdb.extend_from_slice(&[0u8; 8]);
    rdb
}

fn find_key<'a>(value: &'a Value, db: &str, name: &str) -> &'a Value {
    value["databases"][db]["keys"]
        .as_array()
        .expect("keys array")
        .iter()
        .find(|entry| entry["name"]["preview"] == name)
        .unwrap_or_else(|| panic!("missing key {name} in db {db}"))
}

#[test]
fn parses_rdb_header_aux_keys_types_and_digests() {
    let bytes = base_rdb("0011");
    let value = parse_redis_rdb(&bytes).expect("valid RDB");
    assert_eq!(value["format"], "redis-rdb");
    assert_eq!(value["header"]["version"], 11);
    assert_eq!(value["aux_fields"][0]["key"], "redis-ver");
    assert_eq!(value["aux_fields"][0]["value"], "7.0.0");
    assert_eq!(value["aux_fields"][1]["value"], "64");
    assert_eq!(value["module_aux"][0]["module_id"], 1234);
    assert_eq!(value["module_aux"][0]["when"], 1);
    assert_eq!(value["functions"][0]["bytes"], 15);
    assert_eq!(value["hash_templates"][0]["id"], 1);
    assert_eq!(value["hash_templates"][0]["fields_preview"][0], "a");
    assert_eq!(value["summary"]["databases"], 2);
    let db0 = &value["databases"]["0"];
    assert_eq!(db0["resizedb"]["db_size"], 20);
    assert_eq!(db0["resizedb"]["expires_size"], 4);
    assert_eq!(db0["expires"], 1);

    let greeting = find_key(&value, "0", "greeting");
    assert_eq!(greeting["type"], "string");
    assert_eq!(greeting["expiry_ms"], 1_700_000_000_000i64);
    assert_eq!(greeting["value"]["value"]["preview"], "hello");
    assert_eq!(greeting["value"]["encoding"], "raw");

    let counter = find_key(&value, "0", "counter");
    assert_eq!(counter["value"]["value"]["preview"], "-1234");
    assert_eq!(counter["value"]["encoding"], "int16");
    let wide = find_key(&value, "0", "wide");
    assert_eq!(wide["value"]["value"]["preview"], "100000");
    assert_eq!(wide["value"]["encoding"], "int32");

    let lzf = find_key(&value, "0", "lzf");
    assert_eq!(lzf["value"]["encoding"], "lzf");
    assert_eq!(lzf["value"]["value"]["preview"], "aaaaaaaaaa");
    assert_eq!(lzf["value"]["value"]["bytes"], 10);

    let list = find_key(&value, "0", "list");
    assert_eq!(list["type"], "list");
    assert_eq!(list["value"]["count"], 2);
    assert_eq!(list["value"]["items_preview"][0]["preview"], "a");
    assert_eq!(list["value"]["items_preview"][1]["preview"], "b");

    let set = find_key(&value, "0", "set");
    assert_eq!(set["type"], "set");
    assert_eq!(set["value"]["count"], 2);
    assert_eq!(set["value"]["members_preview"][0]["preview"], "x");

    let zset = find_key(&value, "0", "zset");
    assert_eq!(
        zset["value"]["members_preview"][0]["member"]["preview"],
        "m1"
    );
    assert_eq!(zset["value"]["members_preview"][0]["score"], "1.5");
    assert_eq!(zset["value"]["members_preview"][1]["score"], "-2");
    let zset2 = find_key(&value, "0", "zset2");
    assert_eq!(zset2["value"]["members_preview"][0]["score"], "3.25");

    let hash = find_key(&value, "0", "hash");
    assert_eq!(hash["value"]["count"], 2);
    assert_eq!(
        hash["value"]["entries_preview"][0]["field"]["preview"],
        "f1"
    );
    assert_eq!(
        hash["value"]["entries_preview"][1]["field"]["preview"],
        "f2"
    );
    let hash_meta = find_key(&value, "0", "hash_meta");
    assert_eq!(hash_meta["type"], "hash");
    assert_eq!(hash_meta["value"]["min_expire_ms"], 1_700_000_001_000i64);
    assert_eq!(hash_meta["value"]["entries_preview"][0]["ttl"], 100);

    let hash_lp = find_key(&value, "0", "hash_lp");
    assert_eq!(hash_lp["value"]["encoding"], "listpack");
    assert_eq!(hash_lp["value"]["bytes"], 6);
    let hash_lp_ex = find_key(&value, "0", "hash_lp_ex");
    assert_eq!(hash_lp_ex["value"]["encoding"], "listpack_ex");
    assert_eq!(hash_lp_ex["value"]["min_expire_ms"], 1_700_000_002_000i64);

    let zipmap = find_key(&value, "0", "zipmap");
    assert_eq!(zipmap["value"]["encoding"], "zipmap");
    let intset = find_key(&value, "0", "intset");
    assert_eq!(intset["value"]["encoding"], "intset");
    assert_eq!(intset["value"]["intset_valid"], true);
    assert_eq!(intset["value"]["intset_count"], 2);
    assert_eq!(intset["value"]["decoded"], true);
    assert_eq!(intset["value"]["count"], 2);
    assert_eq!(intset["value"]["integers"], serde_json::json!([1, 2]));
    assert_eq!(intset["value"]["members"], serde_json::json!(["1", "2"]));
    let set_ex = find_key(&value, "0", "set_ex");
    assert_eq!(set_ex["type"], "set");
    assert_eq!(set_ex["value"]["encoding"], "listpack_ex");
    assert_eq!(set_ex["value"]["min_expire_ms"], 1_700_000_003_000i64);

    let quicklist = find_key(&value, "0", "quicklist");
    assert_eq!(quicklist["type"], "list");
    assert_eq!(quicklist["value"]["count"], 2);
    assert_eq!(quicklist["value"]["nodes_preview"][0]["container"], "plain");
    assert_eq!(
        quicklist["value"]["nodes_preview"][1]["container"],
        "packed"
    );
    assert_eq!(quicklist["value"]["decoded"], true);
    assert_eq!(quicklist["value"]["element_count"], 3);
    assert_eq!(
        quicklist["value"]["items"],
        serde_json::json!(["node1", "node2", "42"])
    );
    assert!(quicklist["value"]["items_digest"].is_string());

    let stream = find_key(&value, "0", "stream");
    assert_eq!(stream["type"], "stream");
    assert_eq!(stream["value"]["listpack_count"], 1);
    assert_eq!(stream["value"]["length"], 1);
    assert_eq!(
        stream["value"]["last_id"],
        serde_json::json!({"ms": 5, "seq": 6})
    );

    let module = find_key(&value, "0", "module");
    assert_eq!(module["type"], "module");
    assert_eq!(module["value"]["module_id"], 5678);
    assert_eq!(module["value"]["opcodes"], 2);

    let second = find_key(&value, "2", "second");
    assert_eq!(second["value"]["value"]["preview"], "db2");
    assert_eq!(value["summary"]["keys"], 19);
    assert_eq!(value["summary"]["type_counts"]["string"], 5);
    assert_eq!(value["summary"]["checksum"]["present"], true);
    assert_eq!(value["summary"]["checksum"]["disabled"], true);
    assert_eq!(value["summary"]["checksum"]["validated"], false);
    assert_eq!(value["summary"]["checksum"]["stored"], "0000000000000000");
    assert_eq!(value["summary"]["checksum"]["computed"], Value::Null);
    assert_eq!(value["summary"]["checksum"]["matches"], Value::Null);
    assert!(value["summary"]["checksum"].get("note").is_none());

    // Deterministic key ordering.
    let names: Vec<&str> = value["databases"]["0"]["keys"]
        .as_array()
        .unwrap()
        .iter()
        .map(|key| key["name"]["preview"].as_str().unwrap())
        .collect();
    let mut sorted = names.clone();
    sorted.sort();
    assert_eq!(names, sorted);
}

#[test]
fn handles_rdb_metadata_and_lzf_literals() {
    let mut rdb = b"REDIS0009".to_vec();
    // Old expiretime seconds opcode (253) + IDLE/FREQ/KEY_NOEVICT attributes.
    rdb.push(253);
    rdb.extend_from_slice(&10i32.to_le_bytes());
    rdb.push(248);
    rdb.extend_from_slice(&write_len(77));
    rdb.push(249);
    rdb.push(9);
    rdb.push(241);
    rdb.extend_from_slice(&key_header(0, "k"));
    // Literal-only LZF: one literal run of 5 bytes.
    rdb.extend_from_slice(&write_lzf_encoded(&[4, b'h', b'e', b'l', b'l', b'o'], 5));
    rdb.push(255);
    // Version 9 still has an 8-byte little-endian CRC64 footer.
    append_checksum(&mut rdb);
    let value = parse_redis_rdb(&rdb).expect("valid old RDB");
    let key = find_key(&value, "0", "k");
    assert_eq!(key["expiry_ms"], 10_000);
    assert_eq!(key["idle"], 77);
    assert_eq!(key["freq"], 9);
    assert_eq!(key["no_evict"], true);
    assert_eq!(key["value"]["value"]["preview"], "hello");
    assert_eq!(value["databases"]["0"]["resizedb"], Value::Null);
    assert_eq!(value["summary"]["checksum"]["validated"], true);
    assert_eq!(value["summary"]["checksum"]["matches"], true);
    assert_eq!(value["summary"]["checksum"]["disabled"], false);
    assert_eq!(
        value["summary"]["checksum"]["computed"],
        value["summary"]["checksum"]["stored"]
    );
}

#[test]
fn rejects_malformed_and_unsupported_rdb_inputs() {
    assert!(parse_redis_rdb(b"REDIS").is_err());
    assert!(parse_redis_rdb(b"NOPE0011").is_err());
    assert!(parse_redis_rdb(b"REDISabcd").is_err());

    let truncated = base_rdb("0011");
    assert!(parse_redis_rdb(&truncated[..truncated.len() - 12]).is_err());

    let mut no_eof = b"REDIS0011".to_vec();
    no_eof.extend_from_slice(&key_header(0, "k"));
    no_eof.extend_from_slice(&write_string(b"v"));
    assert!(parse_redis_rdb(&no_eof).is_err());

    let mut bad_lzf = b"REDIS0011".to_vec();
    bad_lzf.extend_from_slice(&key_header(0, "k"));
    // Back-reference to a negative offset.
    bad_lzf.extend_from_slice(&write_lzf_encoded(&[0xE0, 0x00, 0xFF], 10));
    bad_lzf.push(255);
    bad_lzf.extend_from_slice(&[0u8; 8]);
    assert!(parse_redis_rdb(&bad_lzf).is_err());

    let mut unknown_type = b"REDIS0011".to_vec();
    unknown_type.push(8);
    unknown_type.extend_from_slice(&write_string(b"k"));
    unknown_type.push(255);
    unknown_type.extend_from_slice(&[0u8; 8]);
    assert!(parse_redis_rdb(&unknown_type).is_err());

    let mut unsupported_type = b"REDIS0011".to_vec();
    unsupported_type.extend_from_slice(&key_header(28, "array"));
    unsupported_type.push(255);
    unsupported_type.extend_from_slice(&[0u8; 8]);
    assert!(parse_redis_rdb(&unsupported_type).is_err());

    let mut key_meta = b"REDIS0011".to_vec();
    key_meta.push(243);
    key_meta.extend_from_slice(&write_len(0));
    key_meta.push(255);
    key_meta.extend_from_slice(&[0u8; 8]);
    assert!(parse_redis_rdb(&key_meta).is_err());

    let mut truncated_checksum = b"REDIS0011".to_vec();
    truncated_checksum.push(255);
    truncated_checksum.extend_from_slice(&[0u8; 4]);
    assert!(parse_redis_rdb(&truncated_checksum).is_err());
}

#[test]
fn lzf_decompression_checks_limits_and_lengths() {
    let out = lzf_decompress(&[0, b'a', 0xE0, 0, 0], 10).unwrap();
    assert_eq!(out, b"aaaaaaaaaa");
    assert!(lzf_decompress(&[0, b'a'], 2).is_err());
    assert!(lzf_decompress(&[0, b'a'], 0).is_err());
    assert!(lzf_decompress(&[0xE0, 0, 0], 5).is_err());
}

fn only_value(rdb: &[u8]) -> Value {
    let parsed = parse_redis_rdb(rdb).expect("valid RDB");
    find_key(&parsed, "0", "k")["value"].clone()
}

#[test]
fn crc64_matches_redis_vectors_and_validates_footer() {
    // Redis src/crc64.c crc64Test vectors. The second vector hashes the
    // literal including its trailing NUL because Redis uses sizeof(li).
    assert_eq!(redis_crc64(b""), 0);
    assert_eq!(redis_crc64(b"123456789"), 0xe9c6_d914_c4b8_d9ca);
    let lorem = b"Lorem ipsum dolor sit amet, consectetur adipiscing elit, sed \
do eiusmod tempor incididunt ut labore et dolore magna \
aliqua. Ut enim ad minim veniam, quis nostrud exercitation \
ullamco laboris nisi ut aliquip ex ea commodo consequat. Duis \
aute irure dolor in reprehenderit in voluptate velit esse \
cillum dolore eu fugiat nulla pariatur. Excepteur sint \
occaecat cupidatat non proident, sunt in culpa qui officia \
deserunt mollit anim id est laborum.\0";
    assert_eq!(redis_crc64(lorem), 0xc779_4709_e696_83b3);

    // Golden minimal RDB ("REDIS0005" + EOF) and little-endian CRC64 footer.
    let body = b"REDIS0005\xff";
    let expected = 0xe791_5a0e_3c12_410c;
    assert_eq!(redis_crc64(body), expected);
    let mut rdb = body.to_vec();
    rdb.extend_from_slice(&expected.to_le_bytes());
    let value = parse_redis_rdb(&rdb).expect("valid CRC64 footer");
    assert_eq!(value["summary"]["checksum"]["present"], true);
    assert_eq!(value["summary"]["checksum"]["stored"], "e7915a0e3c12410c");
    assert_eq!(value["summary"]["checksum"]["computed"], "e7915a0e3c12410c");
    assert_eq!(value["summary"]["checksum"]["matches"], true);
    assert_eq!(value["summary"]["checksum"]["validated"], true);
    assert_eq!(value["summary"]["checksum"]["disabled"], false);
    assert!(value["summary"]["checksum"].get("note").is_none());
    assert_eq!(value["summary"]["trailing_bytes"], 0);

    // Trailing bytes after the footer are counted, not checksummed.
    let mut with_trailing = rdb.clone();
    with_trailing.extend_from_slice(b"tail");
    let value = parse_redis_rdb(&with_trailing).expect("valid footer with trailing bytes");
    assert_eq!(value["summary"]["trailing_bytes"], 4);
    assert_eq!(value["summary"]["checksum"]["validated"], true);

    // Corrupted footer or body must fail so the engine can fall back safely.
    let mut bad_footer = rdb.clone();
    *bad_footer.last_mut().unwrap() ^= 0x01;
    let error = parse_redis_rdb(&bad_footer).expect_err("corrupted checksum");
    assert!(
        error.contains("checksum mismatch"),
        "unexpected error: {error}"
    );

    let mut bad_body = rdb.clone();
    bad_body[5] = b'1';
    assert!(parse_redis_rdb(&bad_body).is_err());

    // Zero footer stays disabled and unvalidated.
    let mut disabled = body.to_vec();
    disabled.extend_from_slice(&[0u8; 8]);
    let value = parse_redis_rdb(&disabled).expect("disabled checksum");
    assert_eq!(value["summary"]["checksum"]["disabled"], true);
    assert_eq!(value["summary"]["checksum"]["validated"], false);
    assert_eq!(value["summary"]["checksum"]["computed"], Value::Null);
    assert_eq!(value["summary"]["checksum"]["matches"], Value::Null);
}

#[test]
fn decodes_listpack_encodings_and_rejects_malformed_blobs() {
    let long_12 = vec![b'a'; 200];
    let long_32 = vec![b'b'; 20_000];
    let entries = vec![
        lp_str(b"hello"),
        lp_str(&long_12),
        lp_str(&long_32),
        lp_u7(0),
        lp_u7(127),
        lp_i13(-4096),
        lp_i13(4095),
        lp_i16(i16::MIN),
        lp_i24(-8_388_608),
        lp_i24(8_388_607),
        lp_i32(i32::MAX),
        lp_i64(i64::MIN),
        lp_i64(i64::MAX),
    ];
    let blob = lp_pack(&entries);
    let decoded = decode_listpack(&blob).expect("valid listpack");
    let expected = vec![
        b"hello".to_vec(),
        long_12.clone(),
        long_32.clone(),
        b"0".to_vec(),
        b"127".to_vec(),
        b"-4096".to_vec(),
        b"4095".to_vec(),
        i16::MIN.to_string().into_bytes(),
        b"-8388608".to_vec(),
        b"8388607".to_vec(),
        i32::MAX.to_string().into_bytes(),
        i64::MIN.to_string().into_bytes(),
        i64::MAX.to_string().into_bytes(),
    ];
    assert_eq!(decoded, expected);

    // Header/terminator/count/backlen/encoding corruption is rejected.
    assert!(decode_listpack(&blob[..blob.len() - 1]).is_err());
    let mut bad_header = blob.clone();
    bad_header[0] ^= 0x01;
    assert!(decode_listpack(&bad_header).is_err());
    let mut bad_count = blob.clone();
    bad_count[4] = 1;
    bad_count[5] = 0;
    assert!(decode_listpack(&bad_count).is_err());
    let mut bad_terminator = blob.clone();
    *bad_terminator.last_mut().unwrap() = 0xFE;
    assert!(decode_listpack(&bad_terminator).is_err());
    let mut bad_backlen = lp_pack(&[lp_str(b"abc")]);
    let len = bad_backlen.len();
    bad_backlen[len - 2] = 0x7F;
    assert!(decode_listpack(&bad_backlen).is_err());
    let invalid_encoding = [8u8, 0, 0, 0, 1, 0, 0xF5, 0xFF];
    assert!(decode_listpack(&invalid_encoding).is_err());

    // End-to-end hash listpack (type 16) sorted semantic fields.
    let blob = lp_pack(&[
        lp_str(b"zeta"),
        lp_str(b"last"),
        lp_str(b"alpha"),
        lp_str(b"first"),
        lp_str(b"num"),
        lp_u7(42),
    ]);
    let value = only_value(&single_key_rdb("0011", 16, "k", &write_string(&blob)));
    assert_eq!(value["encoding"], "listpack");
    assert_eq!(value["bytes"], blob.len() as u64);
    assert!(value["sha256"].is_string());
    assert_eq!(value["decoded"], true);
    assert_eq!(value["count"], 3);
    assert_eq!(value["truncated"], false);
    assert!(value["digest"].is_string());
    assert_eq!(
        value["entries"],
        serde_json::json!([
            {"field": "alpha", "value": "first"},
            {"field": "num", "value": "42"},
            {"field": "zeta", "value": "last"},
        ])
    );
    assert_eq!(value["entries_preview"][0]["field"]["preview"], "alpha");
    assert_eq!(value["entries_preview"][0]["value"]["preview"], "first");
    assert_eq!(value["entries_truncated"], false);
}

#[test]
fn decodes_hash_listpack_ex_triples_with_ttl() {
    let blob = lp_pack(&[
        lp_str(b"f1"),
        lp_str(b"v1"),
        lp_u7(0),
        lp_str(b"f2"),
        lp_str(b"v2"),
        lp_i64(1_700_000_000_000),
    ]);
    let mut payload = 1_699_999_000_000i64.to_le_bytes().to_vec();
    payload.extend_from_slice(&write_string(&blob));
    let value = only_value(&single_key_rdb("0011", 25, "k", &payload));
    assert_eq!(value["encoding"], "listpack_ex");
    assert_eq!(value["min_expire_ms"], 1_699_999_000_000i64);
    assert_eq!(value["decoded"], true);
    assert_eq!(value["count"], 2);
    assert_eq!(
        value["entries"],
        serde_json::json!([
            {"field": "f1", "value": "v1", "ttl": 0},
            {"field": "f2", "value": "v2", "ttl": 1_700_000_000_000u64},
        ])
    );
    assert_eq!(value["entries_preview"][1]["ttl"], 1_700_000_000_000u64);

    // Redis 7.4 stores triples; tolerate a synthetic pair-only listpack_ex too.
    let pair_blob = lp_pack(&[lp_str(b"f1"), lp_str(b"v1")]);
    let mut payload = 123i64.to_le_bytes().to_vec();
    payload.extend_from_slice(&write_string(&pair_blob));
    let value = only_value(&single_key_rdb("0011", 25, "k", &payload));
    assert_eq!(value["decoded"], true);
    assert_eq!(
        value["entries"],
        serde_json::json!([{"field": "f1", "value": "v1"}])
    );
}

#[test]
fn decodes_ziplist_encodings_and_collection_types() {
    let long_14 = vec![b'x'; 100];
    let long_32 = vec![b'y'; 17_000];
    let entries = vec![
        zl_str(b"hello"),
        zl_str(&long_14),
        zl_str(&long_32),
        zl_int(0),
        zl_int(12),
        zl_i8(-5),
        zl_i16(-1234),
        zl_i24(-8_388_608),
        zl_i32(100_000),
        zl_i64(i64::MIN),
        zl_i64(i64::MAX),
    ];
    let blob = ziplist(&entries);
    let decoded = decode_ziplist(&blob).expect("valid ziplist");
    let expected = vec![
        b"hello".to_vec(),
        long_14.clone(),
        long_32.clone(),
        b"0".to_vec(),
        b"12".to_vec(),
        b"-5".to_vec(),
        b"-1234".to_vec(),
        b"-8388608".to_vec(),
        b"100000".to_vec(),
        i64::MIN.to_string().into_bytes(),
        i64::MAX.to_string().into_bytes(),
    ];
    assert_eq!(decoded, expected);

    // Malformed ziplist variants are rejected.
    assert!(decode_ziplist(&blob[..blob.len() - 1]).is_err());
    let mut bad_tail = blob.clone();
    let tail = u32::from_le_bytes([bad_tail[4], bad_tail[5], bad_tail[6], bad_tail[7]]);
    bad_tail[4..8].copy_from_slice(&(tail.saturating_add(1)).to_le_bytes());
    assert!(decode_ziplist(&bad_tail).is_err());
    let mut bad_prevlen = ziplist(&[zl_str(b"a"), zl_str(b"b")]);
    bad_prevlen[10] = 1; // first entry's prevlen must be zero
    assert!(decode_ziplist(&bad_prevlen).is_err());
    let truncated_entry = ziplist(&[zl_str(b"abc")]);
    let mut bad_bytes = truncated_entry.clone();
    bad_bytes[0] = bad_bytes[0].wrapping_add(1);
    assert!(decode_ziplist(&bad_bytes).is_err());

    // List ziplist (type 10).
    let blob = ziplist(&[zl_str(b"b"), zl_int(42), zl_str(b"a")]);
    let value = only_value(&single_key_rdb("0011", 10, "k", &write_string(&blob)));
    assert_eq!(value["encoding"], "ziplist");
    assert_eq!(value["decoded"], true);
    assert_eq!(value["count"], 3);
    assert_eq!(value["items"], serde_json::json!(["b", "42", "a"]));
    assert_eq!(value["items_preview"][1]["preview"], "42");

    // Hash ziplist (type 13).
    let blob = ziplist(&[zl_str(b"f2"), zl_str(b"v2"), zl_str(b"f1"), zl_str(b"v1")]);
    let value = only_value(&single_key_rdb("0011", 13, "k", &write_string(&blob)));
    assert_eq!(value["decoded"], true);
    assert_eq!(value["count"], 2);
    assert_eq!(
        value["entries"],
        serde_json::json!([
            {"field": "f1", "value": "v1"},
            {"field": "f2", "value": "v2"},
        ])
    );

    // Zset ziplist (type 12) canonicalizes scores.
    let blob = ziplist(&[
        zl_str(b"m2"),
        zl_str(b"2.50"),
        zl_str(b"m1"),
        zl_int(2),
        zl_str(b"m3"),
        zl_str(b"-inf"),
    ]);
    let value = only_value(&single_key_rdb("0011", 12, "k", &write_string(&blob)));
    assert_eq!(value["decoded"], true);
    assert_eq!(value["count"], 3);
    assert_eq!(
        value["members"],
        serde_json::json!([
            {"member": "m1", "score": "2"},
            {"member": "m2", "score": "2.5"},
            {"member": "m3", "score": "-inf"},
        ])
    );

    // Invalid score inside a compact blob does not fail the whole RDB.
    let blob = ziplist(&[zl_str(b"m"), zl_str(b"not-a-score")]);
    let parsed = parse_redis_rdb(&single_key_rdb("0011", 12, "k", &write_string(&blob)))
        .expect("malformed compact blob should fall back");
    let value = &find_key(&parsed, "0", "k")["value"];
    assert_eq!(value["decoded"], false);
    assert_eq!(value["truncated"], false);
    assert!(
        value["decode_error"]
            .as_str()
            .unwrap()
            .contains("invalid score")
    );
    assert!(value["sha256"].is_string());
}

#[test]
fn decodes_intset_and_zipmap_semantically() {
    // Intset widths 16/32/64 sorted numerically and lexicographically.
    let values16 = vec![-300i64, -1, 0, 12, 32767];
    assert_eq!(decode_intset(&intset_blob(2, &values16)).unwrap(), values16);
    let values32 = vec![-70_000i64, -5, 65_536];
    assert_eq!(decode_intset(&intset_blob(4, &values32)).unwrap(), values32);
    let values64 = vec![10i64, -5, 2];
    let blob = intset_blob(8, &values64);
    let value = only_value(&single_key_rdb("0011", 11, "k", &write_string(&blob)));
    assert_eq!(value["encoding"], "intset");
    assert_eq!(value["intset_valid"], true);
    assert_eq!(value["intset_encoding_bits"], 8);
    assert_eq!(value["intset_count"], 3);
    assert_eq!(value["decoded"], true);
    assert_eq!(value["count"], 3);
    assert_eq!(value["integers"], serde_json::json!([-5, 2, 10]));
    assert_eq!(value["members"], serde_json::json!(["-5", "10", "2"]));
    assert_eq!(value["members_preview"][0]["preview"], "-5");

    // Invalid intset metadata falls back with markers.
    let bad = intset_blob(4, &[1, 2, 3]);
    let value = only_value(&single_key_rdb(
        "0011",
        11,
        "k",
        &write_string(&bad[..bad.len() - 1]),
    ));
    assert_eq!(value["intset_valid"], false);
    assert_eq!(value["decoded"], false);
    assert!(value["decode_error"].is_string());

    // Zipmap with free bytes and long keys/values (5-byte lengths).
    let long_key = vec![b'z'; 300];
    let long_value = vec![b'v'; 300];
    let blob = zipmap_blob(
        &[
            (b"name", b"alice"),
            (b"role", b"admin"),
            (long_key.as_slice(), long_value.as_slice()),
        ],
        2,
    );
    let value = only_value(&single_key_rdb("0011", 9, "k", &write_string(&blob)));
    assert_eq!(value["encoding"], "zipmap");
    assert_eq!(value["decoded"], true);
    assert_eq!(value["count"], 3);
    assert_eq!(value["entries"][0]["field"], "name");
    assert_eq!(value["entries"][0]["value"], "alice");
    assert_eq!(value["entries"][1]["field"], "role");
    assert_eq!(value["entries"][1]["value"], "admin");
    assert_eq!(
        value["entries"][2]["field"].as_str().unwrap().len(),
        long_key.len()
    );
    assert_eq!(
        value["entries"][2]["value"].as_str().unwrap().len(),
        long_value.len()
    );

    // Zipmap with unknown count header (254) still decodes.
    let mut unknown_count = zipmap_blob(&[(b"a", b"b")], 0);
    unknown_count[0] = 254;
    let value = only_value(&single_key_rdb(
        "0011",
        9,
        "k",
        &write_string(&unknown_count),
    ));
    assert_eq!(value["decoded"], true);
    assert_eq!(
        value["entries"],
        serde_json::json!([{"field": "a", "value": "b"}])
    );

    // Malformed zipmap falls back.
    let mut bad = zipmap_blob(&[(b"a", b"b")], 0);
    *bad.last_mut().unwrap() = 0;
    let value = only_value(&single_key_rdb("0011", 9, "k", &write_string(&bad)));
    assert_eq!(value["decoded"], false);
    assert!(value["decode_error"].is_string());
}

#[test]
fn decodes_quicklist_nodes_and_handles_malformed_nodes() {
    // Old quicklist (type 14): each node is a ziplist.
    let mut payload = write_len(2);
    payload.extend_from_slice(&write_string(&ziplist(&[zl_str(b"a"), zl_str(b"b")])));
    payload.extend_from_slice(&write_string(&ziplist(&[zl_str(b"c"), zl_int(42)])));
    let value = only_value(&single_key_rdb("0011", 14, "k", &payload));
    assert_eq!(value["decoded"], true);
    assert_eq!(value["count"], 2);
    assert_eq!(value["element_count"], 4);
    assert_eq!(value["items"], serde_json::json!(["a", "b", "c", "42"]));
    assert_eq!(value["nodes_preview"][0]["container"], "ziplist");
    assert!(value["items_digest"].is_string());
    assert!(value["digest"].is_string());

    // Quicklist2 (type 18): container 1 plain, container 2 listpack.
    let packed = lp_pack(&[lp_str(b"p1"), lp_i13(-7)]);
    let mut payload = write_len(2);
    payload.extend_from_slice(&write_len(1));
    payload.extend_from_slice(&write_string(b"plain"));
    payload.extend_from_slice(&write_len(2));
    payload.extend_from_slice(&write_string(&packed));
    let value = only_value(&single_key_rdb("0011", 18, "k", &payload));
    assert_eq!(value["decoded"], true);
    assert_eq!(value["nodes_preview"][0]["container"], "plain");
    assert_eq!(value["nodes_preview"][1]["container"], "packed");
    assert_eq!(value["items"], serde_json::json!(["plain", "p1", "-7"]));
    assert_eq!(value["element_count"], 3);

    // A malformed packed node is recorded without failing the whole RDB.
    let valid_packed = lp_pack(&[lp_str(b"later")]);
    let mut payload = write_len(3);
    payload.extend_from_slice(&write_len(1));
    payload.extend_from_slice(&write_string(b"ok"));
    payload.extend_from_slice(&write_len(2));
    payload.extend_from_slice(&write_string(b"broken"));
    payload.extend_from_slice(&write_len(2));
    payload.extend_from_slice(&write_string(&valid_packed));
    let parsed = parse_redis_rdb(&single_key_rdb("0011", 18, "k", &payload))
        .expect("malformed quicklist node should fall back");
    let value = &find_key(&parsed, "0", "k")["value"];
    assert_eq!(value["decoded"], false);
    assert_eq!(value["truncated"], true);
    assert_eq!(value["count"], 3);
    assert_eq!(value["element_count"], 1);
    assert_eq!(value["items"], serde_json::json!(["ok"]));
    assert!(value["decode_error"].as_str().unwrap().contains("node 1"));
    assert!(value["nodes_preview"][1]["decode_error"].is_string());
    assert!(value.get("items_digest").is_none());
    assert!(value["digest"].is_string());

    // Invalid container id is structurally invalid.
    let mut payload = write_len(1);
    payload.extend_from_slice(&write_len(3));
    payload.extend_from_slice(&write_string(b"x"));
    assert!(parse_redis_rdb(&single_key_rdb("0011", 18, "k", &payload)).is_err());
}

#[test]
fn compact_encodings_have_canonical_semantic_digests() {
    // Lists: plain list, ziplist, and quicklist produce the same semantic digest.
    let mut plain_list = write_len(3);
    plain_list.extend_from_slice(&write_string(b"b"));
    plain_list.extend_from_slice(&write_string(b"a"));
    plain_list.extend_from_slice(&write_string(b"42"));
    let plain = only_value(&single_key_rdb("0011", 1, "k", &plain_list));
    let zip = only_value(&single_key_rdb(
        "0011",
        10,
        "k",
        &write_string(&ziplist(&[zl_str(b"b"), zl_str(b"a"), zl_int(42)])),
    ));
    let mut quick_payload = write_len(1);
    quick_payload.extend_from_slice(&write_len(2));
    quick_payload.extend_from_slice(&write_string(&lp_pack(&[
        lp_str(b"b"),
        lp_str(b"a"),
        lp_int_for_test(42),
    ])));
    let quick = only_value(&single_key_rdb("0011", 18, "k", &quick_payload));
    assert_eq!(plain["digest"], zip["digest"]);
    assert_eq!(plain["digest"], quick["items_digest"]);

    // Sets: plain set, listpack, and intset share canonical sorted digests.
    let mut plain_set = write_len(3);
    plain_set.extend_from_slice(&write_string(b"10"));
    plain_set.extend_from_slice(&write_string(b"-5"));
    plain_set.extend_from_slice(&write_string(b"2"));
    let plain = only_value(&single_key_rdb("0011", 2, "k", &plain_set));
    let lp_set = only_value(&single_key_rdb(
        "0011",
        20,
        "k",
        &write_string(&lp_pack(&[lp_i13(2), lp_i13(-5), lp_str(b"10")])),
    ));
    let intset = only_value(&single_key_rdb(
        "0011",
        11,
        "k",
        &write_string(&intset_blob(8, &[10, -5, 2])),
    ));
    assert_eq!(plain["digest"], lp_set["digest"]);
    assert_eq!(plain["digest"], intset["digest"]);
    assert_eq!(lp_set["members"], serde_json::json!(["-5", "10", "2"]));
    assert_eq!(intset["members"], serde_json::json!(["-5", "10", "2"]));
    assert_eq!(intset["integers"], serde_json::json!([-5, 2, 10]));

    // Hashes: plain hash, zipmap, ziplist, and listpack share digests.
    let mut plain_hash = write_len(2);
    plain_hash.extend_from_slice(&write_string(b"f1"));
    plain_hash.extend_from_slice(&write_string(b"v1"));
    plain_hash.extend_from_slice(&write_string(b"f2"));
    plain_hash.extend_from_slice(&write_string(b"v2"));
    let plain = only_value(&single_key_rdb("0011", 4, "k", &plain_hash));
    let zipmap = only_value(&single_key_rdb(
        "0011",
        9,
        "k",
        &write_string(&zipmap_blob(&[(b"f2", b"v2"), (b"f1", b"v1")], 0)),
    ));
    let ziplist_hash = only_value(&single_key_rdb(
        "0011",
        13,
        "k",
        &write_string(&ziplist(&[
            zl_str(b"f2"),
            zl_str(b"v2"),
            zl_str(b"f1"),
            zl_str(b"v1"),
        ])),
    ));
    let listpack_hash = only_value(&single_key_rdb(
        "0011",
        16,
        "k",
        &write_string(&lp_pack(&[
            lp_str(b"f1"),
            lp_str(b"v1"),
            lp_str(b"f2"),
            lp_str(b"v2"),
        ])),
    ));
    assert_eq!(plain["digest"], zipmap["digest"]);
    assert_eq!(plain["digest"], ziplist_hash["digest"]);
    assert_eq!(plain["digest"], listpack_hash["digest"]);
    assert_eq!(plain["entries_preview"], zipmap["entries_preview"]);
    assert_eq!(
        serde_json::json!([
            {"field": "f1", "value": "v1"},
            {"field": "f2", "value": "v2"},
        ]),
        listpack_hash["entries"]
    );

    // Zsets: zset2, listpack, and ziplist canonicalize scores.
    let mut zset2 = write_len(2);
    zset2.extend_from_slice(&write_string(b"m1"));
    zset2.extend_from_slice(&2.0f64.to_le_bytes());
    zset2.extend_from_slice(&write_string(b"m2"));
    zset2.extend_from_slice(&1.5f64.to_le_bytes());
    let plain = only_value(&single_key_rdb("0011", 5, "k", &zset2));
    let lp_zset = only_value(&single_key_rdb(
        "0011",
        17,
        "k",
        &write_string(&lp_pack(&[
            lp_str(b"m2"),
            lp_str(b"1.50"),
            lp_str(b"m1"),
            lp_i13(2),
        ])),
    ));
    let zl_zset = only_value(&single_key_rdb(
        "0011",
        12,
        "k",
        &write_string(&ziplist(&[
            zl_str(b"m1"),
            zl_str(b"2.0"),
            zl_str(b"m2"),
            zl_i16(1),
        ])),
    ));
    assert_eq!(plain["digest"], lp_zset["digest"]);
    assert_eq!(
        lp_zset["members"],
        serde_json::json!([
            {"member": "m1", "score": "2"},
            {"member": "m2", "score": "1.5"},
        ])
    );
    // Note: zl_zset above intentionally differs (m2 score 1), so its digest differs.
    assert_ne!(plain["digest"], zl_zset["digest"]);

    // TTL-bearing compact sets/hashes match metadata-type digests.
    let hash_ex = lp_pack(&[
        lp_str(b"a"),
        lp_str(b"1"),
        lp_u7(0),
        lp_str(b"b"),
        lp_str(b"2"),
        lp_u7(99),
    ]);
    let mut hash_ex_payload = 5i64.to_le_bytes().to_vec();
    hash_ex_payload.extend_from_slice(&write_string(&hash_ex));
    let hash_ex_value = only_value(&single_key_rdb("0011", 25, "k", &hash_ex_payload));
    let mut hash_meta = 5i64.to_le_bytes().to_vec();
    hash_meta.extend_from_slice(&write_len(2));
    hash_meta.extend_from_slice(&write_len(0));
    hash_meta.extend_from_slice(&write_string(b"a"));
    hash_meta.extend_from_slice(&write_string(b"1"));
    hash_meta.extend_from_slice(&write_len(99));
    hash_meta.extend_from_slice(&write_string(b"b"));
    hash_meta.extend_from_slice(&write_string(b"2"));
    let hash_meta_value = only_value(&single_key_rdb("0011", 24, "k", &hash_meta));
    assert_eq!(hash_ex_value["digest"], hash_meta_value["digest"]);

    let set_ex = lp_pack(&[lp_str(b"a"), lp_u7(0), lp_str(b"b"), lp_u7(99)]);
    let mut set_ex_payload = 5i64.to_le_bytes().to_vec();
    set_ex_payload.extend_from_slice(&write_string(&set_ex));
    let set_ex_value = only_value(&single_key_rdb("0011", 34, "k", &set_ex_payload));
    let mut set_meta = 5i64.to_le_bytes().to_vec();
    set_meta.extend_from_slice(&write_len(2));
    set_meta.extend_from_slice(&write_len(0));
    set_meta.extend_from_slice(&write_string(b"a"));
    set_meta.extend_from_slice(&write_len(99));
    set_meta.extend_from_slice(&write_string(b"b"));
    let set_meta_value = only_value(&single_key_rdb("0011", 35, "k", &set_meta));
    assert_eq!(set_ex_value["digest"], set_meta_value["digest"]);
    assert_eq!(set_ex_value["members"], serde_json::json!(["a", "b"]));
    assert_eq!(set_ex_value["entries"][1]["ttl"], 99);
}

fn lp_int_for_test(value: i64) -> Vec<u8> {
    lp_i13(value)
}

#[test]
fn compact_semantics_are_deterministic_and_bounded() {
    // Field ordering inside a listpack hash does not affect semantic output.
    let left_blob = lp_pack(&[lp_str(b"b"), lp_str(b"2"), lp_str(b"a"), lp_str(b"1")]);
    let right_blob = lp_pack(&[lp_str(b"a"), lp_str(b"1"), lp_str(b"b"), lp_str(b"2")]);
    let left_rdb = single_key_rdb("0011", 16, "k", &write_string(&left_blob));
    let right_rdb = single_key_rdb("0011", 16, "k", &write_string(&right_blob));
    let left = parse_redis_rdb(&left_rdb).expect("left RDB");
    let right = parse_redis_rdb(&right_rdb).expect("right RDB");
    assert_eq!(left, parse_redis_rdb(&left_rdb).expect("reparse left RDB"));
    let left_key = find_key(&left, "0", "k");
    let right_key = find_key(&right, "0", "k");
    assert_eq!(left_key["value"]["entries"], right_key["value"]["entries"]);
    assert_eq!(left_key["value"]["digest"], right_key["value"]["digest"]);
    assert_eq!(left_key["value_digest"], right_key["value_digest"]);
    assert_ne!(left_key["value"]["sha256"], right_key["value"]["sha256"]);

    // Different content produces a different semantic digest.
    let other_blob = lp_pack(&[lp_str(b"a"), lp_str(b"2")]);
    let other = only_value(&single_key_rdb("0011", 16, "k", &write_string(&other_blob)));
    assert_ne!(left_key["value"]["digest"], other["digest"]);
    assert_eq!(
        other["entries"],
        serde_json::json!([{"field": "a", "value": "2"}])
    );

    // Output arrays are bounded while the digest/count cover all elements.
    let many_entries: Vec<Vec<u8>> = (0..1100).map(|index| lp_i13(index % 4096)).collect();
    let blob = lp_pack(&many_entries);
    let value = only_value(&single_key_rdb("0011", 20, "k", &write_string(&blob)));
    assert_eq!(value["decoded"], true);
    assert_eq!(value["count"], 1100);
    assert_eq!(value["members_truncated"], true);
    assert_eq!(value["truncated"], true);
    assert_eq!(
        value["members"].as_array().unwrap().len(),
        MAX_DECODED_OUTPUT_ITEMS
    );
    assert_eq!(
        value["members_preview"].as_array().unwrap().len(),
        MAX_PREVIEW_ITEMS
    );
    assert!(value["digest"].is_string());

    // Oversized compact blobs are rejected at the element-count bound.
    let entries = MAX_COMPACT_ELEMENTS + 1;
    let total = 6 + entries * 2 + 1;
    let mut oversized = Vec::with_capacity(total);
    oversized.extend_from_slice(&(total as u32).to_le_bytes());
    oversized.extend_from_slice(&u16::MAX.to_le_bytes());
    for _ in 0..entries {
        oversized.extend_from_slice(&[0x00, 0x01]); // 7-bit int 0 + backlen 1
    }
    oversized.push(0xFF);
    let error = decode_listpack(&oversized).expect_err("oversized listpack");
    assert!(error.truncated);
    assert!(error.message.contains("limit"));

    // A malformed compact blob only marks that key, not the whole RDB.
    let mut rdb = b"REDIS0011".to_vec();
    rdb.extend_from_slice(&key_header(0, "ok"));
    rdb.extend_from_slice(&write_string(b"fine"));
    rdb.extend_from_slice(&key_header(16, "bad_hash"));
    rdb.extend_from_slice(&write_string(b"bad"));
    rdb.extend_from_slice(&key_header(17, "bad_zset"));
    rdb.extend_from_slice(&write_string(&lp_pack(&[lp_str(b"m")])));
    rdb.extend_from_slice(&key_header(11, "bad_intset"));
    rdb.extend_from_slice(&write_string(b"short"));
    rdb.push(255);
    rdb.extend_from_slice(&[0u8; 8]);
    let parsed = parse_redis_rdb(&rdb).expect("malformed compact blobs should be contained");
    assert_eq!(
        find_key(&parsed, "0", "ok")["value"]["value"]["preview"],
        "fine"
    );
    for name in ["bad_hash", "bad_zset", "bad_intset"] {
        let value = &find_key(&parsed, "0", name)["value"];
        assert_eq!(value["decoded"], false);
        assert!(value["decode_error"].is_string());
        assert!(value["sha256"].is_string());
    }
}
