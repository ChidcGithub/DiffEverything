//! Unit tests for this module, compiled as its child through `#[path]`.
use super::*;
use std::path::PathBuf;

fn fixture(relative: &str) -> PathBuf {
    let mut path = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    path.pop();
    path.pop();
    path.join("fixtures").join(relative)
}

fn push_u32_le(bytes: &mut Vec<u8>, value: u32) {
    bytes.extend_from_slice(&value.to_le_bytes());
}

fn push_u64_le(bytes: &mut Vec<u8>, value: u64) {
    bytes.extend_from_slice(&value.to_le_bytes());
}

fn macho_command(cmd: u32, body: &[u8]) -> Vec<u8> {
    let size = (8 + body.len() + 7) & !7;
    let mut command = Vec::with_capacity(size);
    push_u32_le(&mut command, cmd);
    push_u32_le(&mut command, size as u32);
    command.extend_from_slice(body);
    command.resize(size, 0);
    command
}

fn macho_command_with_string(cmd: u32, value: &str) -> Vec<u8> {
    let mut body = Vec::new();
    push_u32_le(&mut body, 12);
    body.extend_from_slice(value.as_bytes());
    body.push(0);
    macho_command(cmd, &body)
}

fn build_macho64(signature_byte: u8) -> Vec<u8> {
    let mut commands = Vec::new();
    let mut build_version = Vec::new();
    push_u32_le(&mut build_version, 1); // PLATFORM_MACOS
    push_u32_le(&mut build_version, 13 << 16); // 13.0.0
    push_u32_le(&mut build_version, (14 << 16) | (2 << 8)); // 14.2.0
    push_u32_le(&mut build_version, 1);
    push_u32_le(&mut build_version, 3); // TOOL_LD
    push_u32_le(&mut build_version, (1 << 16) | (2 << 8) | 3);
    commands.extend(macho_command(0x32, &build_version));

    let mut uuid = Vec::new();
    for byte in 0..16u8 {
        uuid.push(byte);
    }
    commands.extend(macho_command(0x1b, &uuid));

    commands.extend(macho_command_with_string(
        0x8000_001c,
        "@loader_path/../Frameworks",
    ));

    let mut source_version = Vec::new();
    push_u64_le(
        &mut source_version,
        (1u64 << 40) | (2u64 << 30) | (3u64 << 20) | (4u64 << 10) | 5,
    );
    commands.extend(macho_command(0x2a, &source_version));

    commands.extend(macho_command_with_string(0x39, "x86_64-apple-macos13.0"));

    let mut entry_point = Vec::new();
    push_u64_le(&mut entry_point, 0x1000);
    push_u64_le(&mut entry_point, 0x80_0000);
    commands.extend(macho_command(0x8000_0028, &entry_point));

    let mut dylib = Vec::new();
    push_u32_le(&mut dylib, 24);
    push_u32_le(&mut dylib, 0);
    push_u32_le(&mut dylib, 1 << 16);
    push_u32_le(&mut dylib, 1 << 16);
    dylib.extend_from_slice(b"/usr/lib/libSystem.B.dylib\0");
    commands.extend(macho_command(0x0c, &dylib));

    let mut code_signature = Vec::new();
    push_u32_le(&mut code_signature, 0x400);
    push_u32_le(&mut code_signature, 4);
    commands.extend(macho_command(0x1d, &code_signature));

    let mut bytes = Vec::new();
    push_u32_le(&mut bytes, 0xfeed_facf);
    push_u32_le(&mut bytes, 0x0100_0007);
    push_u32_le(&mut bytes, 3);
    push_u32_le(&mut bytes, 2);
    push_u32_le(&mut bytes, 8);
    push_u32_le(&mut bytes, commands.len() as u32);
    push_u32_le(&mut bytes, 0x0020_0085);
    push_u32_le(&mut bytes, 0);
    bytes.extend_from_slice(&commands);
    bytes.resize(0x400, 0);
    bytes.extend_from_slice(&[signature_byte, b's', b'i', b'g']);
    bytes
}

fn wrap_swapped_fat32(slice: &[u8]) -> Vec<u8> {
    let offset = 0x100usize;
    let mut bytes = Vec::new();
    bytes.extend_from_slice(&[0xbe, 0xba, 0xfe, 0xca]);
    push_u32_le(&mut bytes, 1);
    push_u32_le(&mut bytes, 0x0100_0007);
    push_u32_le(&mut bytes, 3);
    push_u32_le(&mut bytes, offset as u32);
    push_u32_le(&mut bytes, slice.len() as u32);
    push_u32_le(&mut bytes, 12);
    bytes.resize(offset, 0);
    bytes.extend_from_slice(slice);
    bytes
}

fn build_minimal_coff(timestamp: u32, symbol: &str) -> Vec<u8> {
    let text = [0x90u8, 0x90, 0xc3, 0x00];
    let data_offset = 20 + 40;
    let symbol_offset = data_offset + text.len();
    let mut bytes = Vec::new();
    bytes.extend_from_slice(&0x8664u16.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    push_u32_le(&mut bytes, timestamp);
    push_u32_le(&mut bytes, symbol_offset as u32);
    push_u32_le(&mut bytes, 1);
    bytes.extend_from_slice(&0u16.to_le_bytes());
    bytes.extend_from_slice(&0u16.to_le_bytes());
    assert_eq!(bytes.len(), 20);

    bytes.extend_from_slice(b".text\0\0\0");
    push_u32_le(&mut bytes, text.len() as u32);
    push_u32_le(&mut bytes, 0);
    push_u32_le(&mut bytes, text.len() as u32);
    push_u32_le(&mut bytes, data_offset as u32);
    push_u32_le(&mut bytes, 0);
    push_u32_le(&mut bytes, 0);
    bytes.extend_from_slice(&0u16.to_le_bytes());
    bytes.extend_from_slice(&0u16.to_le_bytes());
    push_u32_le(&mut bytes, 0x6000_0020);
    assert_eq!(bytes.len(), data_offset);
    bytes.extend_from_slice(&text);

    let mut name = [0u8; 8];
    let symbol_bytes = symbol.as_bytes();
    let copy_len = symbol_bytes.len().min(name.len());
    name[..copy_len].copy_from_slice(&symbol_bytes[..copy_len]);
    bytes.extend_from_slice(&name);
    push_u32_le(&mut bytes, 0);
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&0x20u16.to_le_bytes());
    bytes.push(2);
    bytes.push(0);
    push_u32_le(&mut bytes, 4);
    bytes
}

#[test]
fn extracts_elf_sections_symbols_and_libraries() {
    let bytes = std::fs::read(fixture("executable/hello-old")).unwrap();
    let value = parse_executable(&bytes).unwrap();
    assert_eq!(value["format"], "elf");
    assert_eq!(value["architecture"], "X86_64");
    assert!(
        matches!(value["kind"].as_str(), Some("Executable" | "Dynamic")),
        "{}",
        value["kind"]
    );
    assert!(
        value["sections"]
            .as_array()
            .unwrap()
            .iter()
            .any(|section| section["name"] == ".text" && section["size"].as_u64().unwrap() > 0)
    );
    assert!(value["symbols"].is_array());
    assert!(value["imports"].as_array().unwrap().iter().any(|import| {
        import["library"]
            .as_str()
            .is_some_and(|name| name.contains("libc"))
    }));
    assert!(
        value["libraries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|library| library.as_str().is_some_and(|name| name.contains("libc")))
    );
}

#[test]
fn rejects_non_executable_bytes() {
    assert!(parse_executable(b"not an executable").is_err());
}

#[test]
fn extracts_elf_program_headers_segments_and_metadata() {
    let bytes = std::fs::read(fixture("executable/hello-old")).unwrap();
    let value = parse_executable(&bytes).unwrap();
    assert_eq!(value["format"], "elf");
    assert_eq!(value["elf"]["interpreter"], "/lib64/ld-linux-x86-64.so.2");
    assert_eq!(value["elf"]["os_abi"], 0);
    let build_id = value["build_id"].as_str().unwrap();
    assert!(!build_id.is_empty());
    assert!(
        build_id
            .chars()
            .all(|character| character.is_ascii_hexdigit())
    );

    let program_headers = value["elf"]["program_headers"].as_array().unwrap();
    assert!(
        program_headers
            .iter()
            .any(|header| { header["type"] == "interp" && header["permissions"] == "R--" })
    );
    assert!(
        program_headers
            .iter()
            .any(|header| { header["type"] == "gnu_stack" && header["permissions"] == "RW-" })
    );
    assert!(
        program_headers
            .iter()
            .any(|header| header["type"] == "load")
    );

    let segments = value["segments"].as_array().unwrap();
    assert!(!segments.is_empty());
    assert!(segments.iter().all(|segment| {
        segment["permissions"].is_string()
            && segment["flags"].is_object()
            && segment["digest"].is_string()
    }));

    let text = value["sections"]
        .as_array()
        .unwrap()
        .iter()
        .find(|section| section["name"] == ".text")
        .unwrap();
    assert_eq!(text["flags"]["type"], 1);
    assert_eq!(text["flags"]["flags"].as_u64().unwrap() & 0x4, 0x4);
    assert!(value["exports"].is_array());
}

#[test]
fn detects_elf_program_header_change_without_section_change() {
    let original = std::fs::read(fixture("executable/hello-old")).unwrap();
    let mut modified = original.clone();
    let phoff = u64::from_le_bytes(modified[32..40].try_into().unwrap()) as usize;
    let phentsize = u16::from_le_bytes(modified[54..56].try_into().unwrap()) as usize;
    let phnum = u16::from_le_bytes(modified[56..58].try_into().unwrap()) as usize;
    let mut patched = false;
    for index in 0..phnum {
        let offset = phoff + index * phentsize;
        let program_type = u32::from_le_bytes(modified[offset..offset + 4].try_into().unwrap());
        if program_type == 0x6474_e551 {
            modified[offset + 4] |= 1;
            patched = true;
            break;
        }
    }
    assert!(patched);

    let before = parse_executable(&original).unwrap();
    let after = parse_executable(&modified).unwrap();
    assert_eq!(before["sections"], after["sections"]);
    assert_ne!(
        before["elf"]["program_headers"],
        after["elf"]["program_headers"]
    );
    let diff = crate::diff::structured::compare_values("elf", &before, &after, 100);
    assert!(
        diff.changes
            .iter()
            .any(|change| change.path.starts_with("$.elf.program_headers")),
        "{:?}",
        diff.changes
    );
}

#[test]
fn extracts_pe_headers_resources_and_version_info() {
    let bytes = std::fs::read(fixture("executable/diffoscope-test1.exe")).unwrap();
    let value = parse_executable(&bytes).unwrap();
    assert_eq!(value["format"], "pe");
    assert_eq!(value["architecture"], "I386");
    assert_eq!(value["pe"]["machine"], 0x14c);
    assert_eq!(value["pe"]["optional_header"]["subsystem"], "windows_cui");
    assert_eq!(value["pe"]["optional_header"]["linker_version"], "8.0");

    let directories = value["pe"]["data_directories"].as_array().unwrap();
    assert_eq!(directories.len(), 16);
    let resource_directory = directories
        .iter()
        .find(|directory| directory["name"] == "resource")
        .unwrap();
    assert_eq!(resource_directory["virtual_address"], 0x4000);
    assert_eq!(resource_directory["size"], 0x2d8);

    let resources = value["pe"]["resources"].as_array().unwrap();
    let version = resources
        .iter()
        .find(|resource| resource["path"][0] == "version")
        .unwrap();
    assert_eq!(version["path"][1], "#1");
    assert_eq!(version["path"][2], "#0");
    assert_eq!(
        version["version_info"]["fixed_file_info"]["file_version"],
        "0.0.0.0"
    );
    assert_eq!(
        version["version_info"]["string_tables"]["007f04b0"]["OriginalFilename"],
        "test1.exe"
    );
    assert_eq!(
        version["version_info"]["translations"][0]["language_id"],
        127
    );
    assert_eq!(
        version["version_info"]["translations"][0]["code_page"],
        1200
    );

    let right_bytes = std::fs::read(fixture("executable/diffoscope-test2.exe")).unwrap();
    let right = parse_executable(&right_bytes).unwrap();
    let diff = crate::diff::structured::compare_values("pe", &value, &right, 100);
    assert!(
        diff.changes
            .iter()
            .any(|change| change.path.starts_with("$.pe.resources")
                && change.path.contains("OriginalFilename")),
        "{:?}",
        diff.changes
    );
    assert!(
        diff.changes
            .iter()
            .any(|change| change.path == "$.pe.time_date_stamp"),
        "{:?}",
        diff.changes
    );
}

#[test]
fn tolerates_malformed_version_info_and_truncated_input() {
    let malformed = b"\x80\x024\x00\x00\x00V\0S\0_\0V\0E\0R\0S\0I\0O\0N\0_\0I\0N\0F\0O\0\0\0";
    assert!(parse_version_info(malformed).is_none());

    let mut pe = std::fs::read(fixture("executable/diffoscope-test1.exe")).unwrap();
    pe[0x658] = 0;
    pe[0x659] = 0;
    let value = parse_executable(&pe).unwrap();
    assert_eq!(value["format"], "pe");
    let resources = value["pe"]["resources"].as_array().unwrap();
    assert!(!resources.is_empty());
    assert!(resources[0].get("version_info").is_none());

    let elf = std::fs::read(fixture("executable/hello-old")).unwrap();
    assert!(parse_executable(&elf[..32]).is_err());
    assert!(parse_executable(&[0xca, 0xfe, 0xba, 0xbe, 0, 0, 0, 0]).is_err());
}

#[test]
fn extracts_macho_fat_slices_segments_and_load_commands() {
    let bytes = std::fs::read(fixture("executable/diffoscope-test1.macho")).unwrap();
    let value = parse_executable(&bytes).unwrap();
    assert_eq!(value["format"], "mach-o-fat");
    let architectures = value["architectures"].as_array().unwrap();
    assert_eq!(architectures.len(), 2);
    for slice in architectures {
        assert!(slice["offset"].as_u64().unwrap() >= 0x1000);
        assert!(slice["size"].as_u64().unwrap() > 0);
        assert_eq!(slice["align_power"], 12);
        assert!(slice["uuid"].is_string());
        assert_eq!(slice["macho"]["platform"], "macos");
        assert!(slice["macho"]["minimum_os"].is_string());
        assert!(slice["macho"]["entry_point"]["offset"].is_u64());
        let dylibs = slice["macho"]["dylibs"].as_array().unwrap();
        assert!(!dylibs.is_empty());
        assert!(dylibs.iter().all(|dylib| {
            dylib["name"].is_string()
                && dylib["kind"].is_string()
                && dylib["current_version"].is_string()
        }));
        assert!(
            slice["segments"]
                .as_array()
                .unwrap()
                .iter()
                .any(|segment| segment["name"] == "__TEXT")
        );
        assert!(
            slice["sections"]
                .as_array()
                .unwrap()
                .iter()
                .any(|section| section["segment"] == "__TEXT")
        );
    }
    assert_eq!(architectures[0]["architecture"], "I386");
    assert_eq!(architectures[0]["offset"], 0x1000u64);
    assert_eq!(architectures[1]["architecture"], "X86_64");
    assert_eq!(architectures[1]["offset"], 0x4000u64);
}

#[test]
fn extracts_modern_macho_load_commands_and_code_signature() {
    let bytes = build_macho64(1);
    let value = parse_executable(&bytes).unwrap();
    assert_eq!(value["format"], "macho");
    assert_eq!(value["architecture"], "X86_64");
    assert_eq!(value["entry"], 0x1000);
    assert_eq!(value["uuid"], "00010203-0405-0607-0809-0a0b0c0d0e0f");
    assert_eq!(value["macho"]["header_flags"], 0x0020_0085u32);
    assert_eq!(value["macho"]["platform"], "macos");
    assert_eq!(value["macho"]["minimum_os"], "13.0.0");
    assert_eq!(value["macho"]["sdk"], "14.2.0");
    assert_eq!(value["macho"]["tools"][0]["tool"], "ld");
    assert_eq!(value["macho"]["tools"][0]["version"], "1.2.3");
    assert_eq!(value["macho"]["rpaths"][0], "@loader_path/../Frameworks");
    assert_eq!(value["macho"]["source_version"], "1.2.3.4.5");
    assert_eq!(value["macho"]["target_triple"], "x86_64-apple-macos13.0");
    assert_eq!(value["macho"]["entry_point"]["offset"], 0x1000);
    assert_eq!(value["macho"]["entry_point"]["stack_size"], 0x80_0000);
    assert_eq!(
        value["macho"]["dylibs"][0]["name"],
        "/usr/lib/libSystem.B.dylib"
    );
    assert_eq!(value["macho"]["dylibs"][0]["kind"], "load");
    assert_eq!(value["macho"]["dylibs"][0]["current_version"], "1.0.0");
    assert_eq!(value["macho"]["code_signature"]["offset"], 0x400);
    assert_eq!(value["macho"]["code_signature"]["size"], 4);

    let changed = parse_executable(&build_macho64(2)).unwrap();
    assert_ne!(
        value["macho"]["code_signature"]["digest"],
        changed["macho"]["code_signature"]["digest"]
    );
    let diff = crate::diff::structured::compare_values("macho", &value, &changed, 100);
    assert_eq!(diff.changes.len(), 1, "{:?}", diff.changes);
    assert_eq!(diff.changes[0].path, "$.macho.code_signature.digest");
}

#[test]
fn supports_byte_swapped_fat_macho_headers() {
    let slice = build_macho64(1);
    let fat = wrap_swapped_fat32(&slice);
    let value = parse_executable(&fat).unwrap();
    assert_eq!(value["format"], "mach-o-fat");
    assert_eq!(value["architecture_count"], 1);
    let architecture = &value["architectures"][0];
    assert_eq!(architecture["format"], "macho");
    assert_eq!(architecture["offset"], 0x100);
    assert_eq!(architecture["size"], slice.len());
    assert_eq!(architecture["align_power"], 12);
    assert_eq!(architecture["cpu_type"], 0x0100_0007);
}

#[test]
fn extracts_coff_sections_symbols_and_header_metadata() {
    let bytes = build_minimal_coff(0x1234_5678, "_main");
    let value = parse_executable(&bytes).unwrap();
    assert_eq!(value["format"], "coff");
    assert_eq!(value["architecture"], "X86_64");
    assert_eq!(value["kind"], "Relocatable");
    assert_eq!(value["coff"]["machine"], 0x8664);
    assert_eq!(value["coff"]["time_date_stamp"], 0x1234_5678u32);
    assert_eq!(value["coff"]["section_count"], 1);
    assert_eq!(value["coff"]["symbol_count"], 1);
    let text = value["sections"]
        .as_array()
        .unwrap()
        .iter()
        .find(|section| section["name"] == ".text")
        .unwrap();
    assert_eq!(text["file_size"], 4);
    assert_eq!(text["flags"]["characteristics"], 0x6000_0020u32);
    assert!(
        value["symbols"]
            .as_array()
            .unwrap()
            .iter()
            .any(|symbol| symbol["name"] == "_main")
    );
}
