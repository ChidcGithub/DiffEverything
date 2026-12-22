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
    rdb.extend_from_slice(&key_header(18, "quicklist"));
    rdb.extend_from_slice(&write_len(2));
    rdb.extend_from_slice(&write_len(1));
    rdb.extend_from_slice(&write_string(b"node1"));
    rdb.extend_from_slice(&write_len(2));
    rdb.extend_from_slice(&write_string(b"plain-node"));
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
    let set_ex = find_key(&value, "0", "set_ex");
    assert_eq!(set_ex["type"], "set");
    assert_eq!(set_ex["value"]["encoding"], "listpack_ex");
    assert_eq!(set_ex["value"]["min_expire_ms"], 1_700_000_003_000i64);

    let quicklist = find_key(&value, "0", "quicklist");
    assert_eq!(quicklist["type"], "list");
    assert_eq!(quicklist["value"]["count"], 2);
    assert_eq!(
        quicklist["value"]["nodes_preview"][0]["container"],
        "packed"
    );
    assert_eq!(quicklist["value"]["nodes_preview"][1]["container"], "plain");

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
    // Version 9 still has an 8-byte checksum footer.
    rdb.extend_from_slice(&[1u8, 2, 3, 4, 5, 6, 7, 8]);
    let value = parse_redis_rdb(&rdb).expect("valid old RDB");
    let key = find_key(&value, "0", "k");
    assert_eq!(key["expiry_ms"], 10_000);
    assert_eq!(key["idle"], 77);
    assert_eq!(key["freq"], 9);
    assert_eq!(key["no_evict"], true);
    assert_eq!(key["value"]["value"]["preview"], "hello");
    assert_eq!(value["databases"]["0"]["resizedb"], Value::Null);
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
