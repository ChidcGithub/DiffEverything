//! Unit tests for the Windows Shell Link (.lnk) parser with synthesized files.
use super::*;

#[allow(clippy::duplicate_mod)]
#[path = "../../support/malicious.rs"]
mod malicious;
use crate::detect::detect_bytes;
use crate::model::FileKind;

fn put16(buf: &mut [u8], pos: usize, value: u16) {
    buf[pos..pos + 2].copy_from_slice(&value.to_le_bytes());
}

fn put32(buf: &mut [u8], pos: usize, value: u32) {
    buf[pos..pos + 4].copy_from_slice(&value.to_le_bytes());
}

fn put64(buf: &mut [u8], pos: usize, value: u64) {
    buf[pos..pos + 8].copy_from_slice(&value.to_le_bytes());
}

fn utf16le(value: &str) -> Vec<u8> {
    value
        .encode_utf16()
        .flat_map(|unit| unit.to_le_bytes())
        .collect()
}

fn id_item(payload: &[u8]) -> Vec<u8> {
    let mut item = Vec::new();
    item.extend_from_slice(&((payload.len() + 2) as u16).to_le_bytes());
    item.extend_from_slice(payload);
    item
}

fn file_entry_item(name: &str) -> Vec<u8> {
    let mut payload = vec![0u8; 12];
    payload[0] = 0x1F;
    put32(&mut payload, 2, 100);
    put16(&mut payload, 10, 0x20);
    payload.extend_from_slice(name.as_bytes());
    payload.push(0);
    id_item(&payload)
}

fn build_id_list() -> Vec<u8> {
    let mut list = Vec::new();
    list.extend_from_slice(&file_entry_item("C:\\file.txt"));
    list.extend_from_slice(&id_item(&[0x23, b'D', b'a', b't', b'a']));
    list.extend_from_slice(&[0, 0]);
    list
}

fn counted_string_unicode(value: &str) -> Vec<u8> {
    let units: Vec<u16> = value.encode_utf16().collect();
    let mut out = Vec::new();
    out.extend_from_slice(&(units.len() as u16).to_le_bytes());
    for unit in units {
        out.extend_from_slice(&unit.to_le_bytes());
    }
    out
}

fn counted_string_ansi(value: &str) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&(value.len() as u16).to_le_bytes());
    out.extend_from_slice(value.as_bytes());
    out
}

fn add_extra_block(out: &mut Vec<u8>, signature: u32, size: usize, fill: impl FnOnce(&mut [u8])) {
    let start = out.len();
    out.resize(start + size, 0);
    put32(out, start, size as u32);
    put32(out, start + 4, signature);
    fill(&mut out[start..]);
}

fn env_block(signature: u32, target: &str) -> Vec<u8> {
    let mut bytes = Vec::new();
    add_extra_block(&mut bytes, signature, 0x314, |block| {
        let ansi = target.as_bytes();
        block[8..8 + ansi.len()].copy_from_slice(ansi);
        let unicode = utf16le(target);
        block[268..268 + unicode.len()].copy_from_slice(&unicode);
    });
    bytes
}

fn build_link_info() -> Vec<u8> {
    let mut volume = vec![0u8; 20];
    let label = utf16le("OS\0");
    volume.extend_from_slice(&label);
    let volume_size = volume.len() as u32;
    put32(&mut volume, 0, volume_size);
    put32(&mut volume, 4, 3);
    put32(&mut volume, 8, 0xDEAD_BEEF);
    put32(&mut volume, 12, 0x14);
    put32(&mut volume, 16, 0x14);

    let mut network = vec![0u8; 28];
    let net_ansi = b"\\\\server\\share\0";
    let device_ansi = b"Z:\0";
    let net_ansi_offset = 28usize;
    let device_ansi_offset = net_ansi_offset + net_ansi.len();
    let net_unicode = utf16le("\\\\server\\share\0");
    let device_unicode = utf16le("Z:\0");
    let net_unicode_offset = device_ansi_offset + device_ansi.len();
    let device_unicode_offset = net_unicode_offset + net_unicode.len();
    let network_size = (device_unicode_offset + device_unicode.len()) as u32;
    put32(&mut network, 0, network_size);
    put32(&mut network, 4, 3);
    put32(&mut network, 8, net_ansi_offset as u32);
    put32(&mut network, 12, device_ansi_offset as u32);
    put32(&mut network, 16, 0x0002_0000);
    put32(&mut network, 20, net_unicode_offset as u32);
    put32(&mut network, 24, device_unicode_offset as u32);
    network.extend_from_slice(net_ansi);
    network.extend_from_slice(device_ansi);
    network.extend_from_slice(&net_unicode);
    network.extend_from_slice(&device_unicode);

    let header_size = 0x24usize;
    let mut body = vec![0u8; header_size];
    let volume_offset = body.len();
    body.extend_from_slice(&volume);
    let local_ansi_offset = body.len();
    body.extend_from_slice(b"C:\\data\\file.txt\0");
    let network_offset = body.len();
    body.extend_from_slice(&network);
    let suffix_ansi_offset = body.len();
    body.extend_from_slice(b"sub\\file.txt\0");
    let local_unicode_offset = body.len();
    body.extend_from_slice(&utf16le("C:\\data\\file.txt\0"));
    let suffix_unicode_offset = body.len();
    body.extend_from_slice(&utf16le("sub\\file.txt\0"));
    let total_size = body.len() as u32;
    put32(&mut body, 0, total_size);
    put32(&mut body, 4, header_size as u32);
    put32(&mut body, 8, 3);
    put32(&mut body, 12, volume_offset as u32);
    put32(&mut body, 16, local_ansi_offset as u32);
    put32(&mut body, 20, network_offset as u32);
    put32(&mut body, 24, suffix_ansi_offset as u32);
    put32(&mut body, 28, local_unicode_offset as u32);
    put32(&mut body, 32, suffix_unicode_offset as u32);
    body
}

fn build_sample_lnk() -> Vec<u8> {
    let mut file = vec![0u8; 0x4C];
    put32(&mut file, 0, 0x4C);
    file[4..20].copy_from_slice(&LNK_CLSID);
    let flags = FLAG_HAS_LINK_TARGET_ID_LIST
        | FLAG_HAS_LINK_INFO
        | FLAG_HAS_NAME
        | FLAG_HAS_RELATIVE_PATH
        | FLAG_HAS_WORKING_DIR
        | FLAG_HAS_ARGUMENTS
        | FLAG_HAS_ICON_LOCATION
        | FLAG_IS_UNICODE;
    put32(&mut file, 0x14, flags);
    put32(&mut file, 0x18, 0x0001 | 0x0020);
    put64(&mut file, 0x1C, 116_444_736_000_000_000);
    put64(&mut file, 0x24, 0);
    put64(&mut file, 0x2C, 0);
    put32(&mut file, 0x34, 123_456);
    put32(&mut file, 0x38, (-3i32) as u32);
    put32(&mut file, 0x3C, 3);
    put16(&mut file, 0x40, 0x0341);

    let id_list = build_id_list();
    file.extend_from_slice(&(id_list.len() as u16).to_le_bytes());
    file.extend_from_slice(&id_list);

    let link_info = build_link_info();
    file.extend_from_slice(&link_info);

    for value in [
        "My Shortcut",
        "..\\target.txt",
        "C:\\data",
        "--flag value",
        "C:\\data\\app.ico",
    ] {
        file.extend_from_slice(&counted_string_unicode(value));
    }

    file.extend_from_slice(&env_block(SIG_ENVIRONMENT, "C:\\env"));

    add_extra_block(&mut file, SIG_CONSOLE, 204, |block| {
        put16(block, 8, 7);
        put16(block, 10, 5);
        put16(block, 12, 80);
        put16(block, 14, 25);
        put16(block, 16, 80);
        put16(block, 18, 25);
        put32(block, 32, 16);
        put32(block, 36, 0x36);
        put32(block, 40, 400);
        let face = utf16le("Consolas\0");
        block[44..44 + face.len()].copy_from_slice(&face);
        put32(block, 108, 25);
        put32(block, 112, 0);
        put32(block, 116, 1);
        put32(block, 120, 1);
        put32(block, 124, 0);
        put32(block, 128, 50);
        put32(block, 132, 4);
        put32(block, 136, 1);
        block[140..204].fill(0xAB);
    });

    add_extra_block(&mut file, SIG_TRACKER, 96, |block| {
        put32(block, 8, 0x58);
        put32(block, 12, 0);
        block[16..16 + 11].copy_from_slice(b"WORKSTATION");
        let guid1 = [0x11u8; 16];
        let guid2 = [0x22u8; 16];
        block[32..48].copy_from_slice(&guid1);
        block[48..64].copy_from_slice(&guid2);
    });

    add_extra_block(&mut file, SIG_CONSOLE_FE, 12, |block| {
        put32(block, 8, 65001);
    });
    add_extra_block(&mut file, SIG_SPECIAL_FOLDER, 16, |block| {
        put32(block, 8, 0x26);
        put32(block, 12, 0x1234);
    });
    file.extend_from_slice(&env_block(SIG_DARWIN, "C:\\darwin"));
    file.extend_from_slice(&env_block(SIG_ICON_ENVIRONMENT, "C:\\icon"));

    let layer = utf16le("Win7RTM\0");
    add_extra_block(&mut file, SIG_SHIM, 8 + layer.len(), |block| {
        block[8..8 + layer.len()].copy_from_slice(&layer);
    });

    let property_payload: Vec<u8> = (0u8..16).collect();
    add_extra_block(
        &mut file,
        SIG_PROPERTY_STORE,
        8 + property_payload.len(),
        |block| {
            block[8..8 + property_payload.len()].copy_from_slice(&property_payload);
        },
    );

    add_extra_block(&mut file, SIG_KNOWN_FOLDER, 28, |block| {
        block[8..24].copy_from_slice(&LNK_CLSID);
        put32(block, 24, 0x55);
    });

    let vista_list = build_id_list();
    add_extra_block(
        &mut file,
        SIG_VISTA_AND_ABOVE_ID_LIST,
        8 + vista_list.len(),
        |block| {
            block[8..8 + vista_list.len()].copy_from_slice(&vista_list);
        },
    );

    add_extra_block(&mut file, 0xA000_000A, 16, |block| {
        block[8..16].copy_from_slice(&[9, 10, 11, 12, 13, 14, 15, 16]);
    });
    file.extend_from_slice(&[0, 0, 0, 0]);
    file
}

fn block_by_name<'a>(value: &'a Value, name: &str) -> &'a Value {
    value["extra_data"]["blocks"]
        .as_array()
        .expect("blocks")
        .iter()
        .find(|block| block["block_name"].as_str() == Some(name))
        .unwrap_or_else(|| panic!("missing block {name}"))
}

#[test]
fn parses_shell_link_header_idlist_linkinfo_strings_and_extra_data() {
    let bytes = build_sample_lnk();
    let value = parse_lnk_file(&bytes).expect("valid lnk");
    assert_eq!(value["format"], "lnk");
    let header = &value["header"];
    assert_eq!(header["header_size"], 0x4C);
    assert_eq!(header["clsid"], "{00021401-0000-0000-C000-000000000046}");
    assert_eq!(header["file_size"], 123_456);
    assert_eq!(header["icon_index"], -3);
    assert_eq!(header["show_command"], 3);
    assert_eq!(header["show_command_label"], "maximized");
    assert_eq!(header["creation_time"], "1970-01-01T00:00:00Z");
    assert!(header["access_time"].is_null());
    assert_eq!(header["hotkey"]["virtual_key"], 0x41);
    assert_eq!(header["hotkey"]["key"], "A");
    assert_eq!(
        header["hotkey"]["modifiers"],
        serde_json::json!(["shift", "control"])
    );
    assert!(
        header["flag_names"]
            .as_array()
            .expect("flags")
            .iter()
            .any(|flag| flag == "is-unicode")
    );
    assert!(
        header["file_attribute_names"]
            .as_array()
            .expect("attrs")
            .iter()
            .any(|attr| attr == "archive")
    );

    let target_id_list = &value["target_id_list"];
    assert_eq!(target_id_list["item_count"], 2);
    assert_eq!(target_id_list["terminal_id"], true);
    assert_eq!(target_id_list["items"][0]["type"], 0x1F);
    assert_eq!(target_id_list["items"][0]["type_label"], "file-entry");
    assert_eq!(target_id_list["items"][0]["name"], "C:\\file.txt");
    assert_eq!(target_id_list["items"][1]["type_label"], "0x23");
    assert_eq!(target_id_list["items"][1]["text_preview"], "Data");
    assert!(!target_id_list["sha256"].as_str().unwrap_or("").is_empty());

    let link_info = &value["link_info"];
    assert_eq!(link_info["local_base_path"], "C:\\data\\file.txt");
    assert_eq!(link_info["common_path_suffix"], "sub\\file.txt");
    assert_eq!(link_info["volume_id"]["drive_type"], 3);
    assert_eq!(link_info["volume_id"]["drive_type_label"], "fixed");
    assert_eq!(link_info["volume_id"]["drive_serial_hex"], "0xdeadbeef");
    assert_eq!(link_info["volume_id"]["label"], "OS");
    let network = &link_info["common_network_relative_link"];
    assert_eq!(network["net_name"], "\\\\server\\share");
    assert_eq!(network["device_name"], "Z:");
    assert_eq!(network["network_provider_type"], 0x0002_0000);

    assert_eq!(value["string_data_encoding"], "unicode");
    assert_eq!(value["strings"]["name"], "My Shortcut");
    assert_eq!(value["strings"]["relative_path"], "..\\target.txt");
    assert_eq!(value["strings"]["working_dir"], "C:\\data");
    assert_eq!(value["strings"]["arguments"], "--flag value");
    assert_eq!(value["strings"]["icon_location"], "C:\\data\\app.ico");

    let extra = &value["extra_data"];
    assert_eq!(extra["block_count"], 12);
    assert_eq!(extra["terminal_block"], true);
    assert_eq!(extra["trailing_bytes"], 0);

    let environment = block_by_name(&value, "EnvironmentVariableDataBlock");
    assert_eq!(environment["target"], "C:\\env");
    assert_eq!(environment["truncated"], false);
    let console = block_by_name(&value, "ConsoleDataBlock");
    assert_eq!(console["face_name"], "Consolas");
    assert_eq!(console["screen_buffer_size"], serde_json::json!([80, 25]));
    assert_eq!(console["quick_edit"], true);
    assert_eq!(console["color_table_sha256"], sha256_hex(&[0xAB; 64]));
    let tracker = block_by_name(&value, "TrackerDataBlock");
    assert_eq!(tracker["machine_id"], "WORKSTATION");
    assert_eq!(tracker["droid1"], "{11111111-1111-1111-1111-111111111111}");
    assert_eq!(tracker["droid2"], "{22222222-2222-2222-2222-222222222222}");
    assert_eq!(
        block_by_name(&value, "ConsoleFEDataBlock")["code_page"],
        65001
    );
    assert_eq!(
        block_by_name(&value, "SpecialFolderDataBlock")["special_folder_id"],
        0x26
    );
    assert_eq!(
        block_by_name(&value, "DarwinDataBlock")["target"],
        "C:\\darwin"
    );
    assert_eq!(
        block_by_name(&value, "IconEnvironmentDataBlock")["target"],
        "C:\\icon"
    );
    assert_eq!(
        block_by_name(&value, "ShimDataBlock")["layer_name"],
        "Win7RTM"
    );
    let property_store = block_by_name(&value, "PropertyStoreDataBlock");
    assert_eq!(property_store["property_store_size"], 16);
    assert_eq!(property_store["decoded"], false);
    assert_eq!(
        block_by_name(&value, "KnownFolderDataBlock")["known_folder_id"],
        "{00021401-0000-0000-C000-000000000046}"
    );
    assert_eq!(
        block_by_name(&value, "VistaAndAboveIDListDataBlock")["id_list"]["item_count"],
        2
    );
    let unknown = block_by_name(&value, "UnknownDataBlock");
    assert_eq!(unknown["signature_hex"], "0xa000000a");
    assert_eq!(unknown["size"], 16);
    assert_eq!(unknown["payload_size"], 8);
    assert_eq!(value["summary"]["extra_block_count"], 12);

    let first = serde_json::to_string(&value).expect("serialize");
    let second =
        serde_json::to_string(&parse_lnk_file(&bytes).expect("valid lnk")).expect("serialize");
    assert_eq!(first, second);
}

#[test]
fn parses_ansi_string_data_without_extra_blocks() {
    let mut file = vec![0u8; 0x4C];
    put32(&mut file, 0, 0x4C);
    file[4..20].copy_from_slice(&LNK_CLSID);
    put32(&mut file, 0x14, FLAG_HAS_NAME);
    file.extend_from_slice(&counted_string_ansi("hello ansi"));
    let value = parse_lnk_file(&file).expect("minimal lnk");
    assert_eq!(value["string_data_encoding"], "ansi");
    assert_eq!(value["strings"]["name"], "hello ansi");
    assert!(value["target_id_list"].is_null());
    assert!(value["link_info"].is_null());
    assert_eq!(value["extra_data"]["block_count"], 0);
    assert_eq!(value["extra_data"]["terminal_block"], false);
}

#[test]
fn rejects_malformed_and_truncated_lnk_inputs() {
    assert!(parse_lnk_file(&[]).is_err());
    let sample = build_sample_lnk();
    assert!(parse_lnk_file(&sample[..40]).is_err());

    let mut bad_clsid = sample.clone();
    bad_clsid[8] ^= 0xFF;
    let error = parse_lnk_file(&bad_clsid).expect_err("bad CLSID");
    assert!(error.contains("CLSID"), "{error}");

    let mut bad_link_info = vec![0u8; 0x4C];
    put32(&mut bad_link_info, 0, 0x4C);
    bad_link_info[4..20].copy_from_slice(&LNK_CLSID);
    put32(&mut bad_link_info, 0x14, FLAG_HAS_LINK_INFO);
    bad_link_info.extend_from_slice(&0x1Cu32.to_le_bytes());
    let error = parse_lnk_file(&bad_link_info).expect_err("truncated LinkInfo");
    assert!(error.contains("LinkInfo"), "{error}");

    let mut bad_string = vec![0u8; 0x4C];
    put32(&mut bad_string, 0, 0x4C);
    bad_string[4..20].copy_from_slice(&LNK_CLSID);
    put32(&mut bad_string, 0x14, FLAG_HAS_NAME);
    bad_string.extend_from_slice(&5u16.to_le_bytes());
    bad_string.extend_from_slice(b"ab");
    let error = parse_lnk_file(&bad_string).expect_err("truncated StringData");
    assert!(error.contains("StringData"), "{error}");

    let mut bad_extra = vec![0u8; 0x4C];
    put32(&mut bad_extra, 0, 0x4C);
    bad_extra[4..20].copy_from_slice(&LNK_CLSID);
    bad_extra.extend_from_slice(&100u32.to_le_bytes());
    bad_extra.extend_from_slice(&SIG_ENVIRONMENT.to_le_bytes());
    let error = parse_lnk_file(&bad_extra).expect_err("truncated extra block");
    assert!(error.contains("extra data block"), "{error}");

    let mut bad_extra_size = vec![0u8; 0x4C];
    put32(&mut bad_extra_size, 0, 0x4C);
    bad_extra_size[4..20].copy_from_slice(&LNK_CLSID);
    bad_extra_size.extend_from_slice(&4u32.to_le_bytes());
    bad_extra_size.extend_from_slice(&SIG_ENVIRONMENT.to_le_bytes());
    let error = parse_lnk_file(&bad_extra_size).expect_err("invalid extra block size");
    assert!(error.contains("extra data block size"), "{error}");
}

#[test]
fn detects_shell_link_by_extension_and_header() {
    let sample = build_sample_lnk();
    assert_eq!(detect_bytes("shortcut.lnk", &sample), FileKind::Lnk);
    // Valid header bytes are enough for detection; the parser then reports truncation.
    assert_eq!(detect_bytes("short.lnk", &sample[..20]), FileKind::Lnk);
    assert_eq!(detect_bytes("renamed.bin", &sample), FileKind::Lnk);
    assert_ne!(
        detect_bytes("broken.lnk", b"not a shell link"),
        FileKind::Lnk
    );
    let error = parse_lnk_file(&sample[..20]).expect_err("truncated header");
    assert!(error.contains("ShellLinkHeader"), "{error}");
}

#[test]
fn lnk_survives_generic_malformed_corpus() {
    let seed = build_sample_lnk();
    malicious::audit_parser("lnk", &seed, &[], parse_lnk_file);
}
