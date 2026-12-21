//! Unit tests for this module, compiled as its child through `#[path]`.
use super::*;

#[test]
fn strips_instruction_and_label_addresses() {
    assert_eq!(strip_address("      1139: pushq %rbp"), "pushq %rbp");
    assert_eq!(strip_address("0000000000001139 <main>:"), "<main>:");
    assert_eq!(
        strip_address("Disassembly of section .text:"),
        "Disassembly of section .text:"
    );
}

#[test]
fn archive_code_presence_scans_past_entry_2000() {
    use std::io::Write as _;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("late-dex.apk");
    let mut buffer = Vec::new();
    {
        let mut writer = zip::ZipWriter::new(std::io::Cursor::new(&mut buffer));
        let options = zip::write::SimpleFileOptions::default();
        for index in 0..2_100 {
            writer
                .start_file(format!("res/{index:05}.txt"), options)
                .unwrap();
            writer.write_all(b"x").unwrap();
        }
        writer.start_file("classes.dex", options).unwrap();
        writer.write_all(b"dex\n035\0").unwrap();
        writer.finish().unwrap();
    }
    std::fs::write(&path, &buffer).unwrap();
    let presence = archive_code_presence(&path);
    assert!(presence.dex, "{presence:?}");
    assert!(!presence.native);
}

#[test]
fn disassembles_x86_elf_with_embedded_decoder() {
    let bytes = std::fs::read(fixture("executable/hello-old")).unwrap();
    let text = disassemble_bytes(&bytes).unwrap();
    assert!(text.contains("Disassembly of section .text:"), "{text}");
    assert!(text.contains("ret"), "{text}");
}

#[test]
fn disassembles_all_supported_fat_macho_slices() {
    let bytes = std::fs::read(fixture("executable/diffoscope-test1.macho")).unwrap();
    let text = disassemble_bytes(&bytes).unwrap();
    assert!(
        text.contains("Disassembly of Mach-O slice 0 (i386):"),
        "{text}"
    );
    assert!(
        text.contains("Disassembly of Mach-O slice 1 (x86_64):"),
        "{text}"
    );
    assert!(
        text.matches("Disassembly of section ").count() >= 2,
        "{text}"
    );
}

#[test]
fn disassembles_byte_swapped_fat_macho_slices() {
    let thin = std::fs::read(fixture("executable/hello-old")).unwrap();
    let fat = wrap_fat32(&thin, true);
    let text = disassemble_bytes(&fat).unwrap();
    assert!(
        text.contains("Disassembly of Mach-O slice 0 (x86_64):"),
        "{text}"
    );
    assert!(text.contains("Disassembly of section .text:"), "{text}");
}

#[test]
fn disassembles_pe_and_thin_macho_fixtures() {
    for name in [
        "executable/diffoscope-test1.exe",
        "executable/diffoscope-test2.exe",
        "executable/diffoscope-test2.macho",
    ] {
        let bytes = std::fs::read(fixture(name)).unwrap();
        let text = disassemble_bytes(&bytes).unwrap_or_else(|error| format!("{name}: {error}"));
        assert!(text.contains("Disassembly of section "), "{name}: {text}");
    }
}

#[test]
fn recovers_after_undecodable_bytes_in_embedded_disassembly() {
    let mut text = Vec::new();
    text.extend_from_slice(&0xd503_201fu32.to_le_bytes()); // aarch64 nop
    text.extend_from_slice(&0xdead_beefu32.to_le_bytes());
    text.extend_from_slice(&0xd503_201fu32.to_le_bytes());
    let bytes = build_elf64(
        183,
        &text,
        0x400000,
        &[("before", 0x400000, 2), ("after", 0x400008, 2)],
    );
    let output = disassemble_bytes(&bytes).unwrap();
    assert!(output.contains("<before>:"), "{output}");
    assert!(output.contains("<after>:"), "{output}");
    assert!(output.contains(".word 0xdeadbeef"), "{output}");
    assert!(output.matches("nop").count() >= 2, "{output}");
}

#[test]
fn switches_arm_decoder_to_thumb_for_thumb_function_symbols() {
    // Thumb: nop; bx lr. Function symbol has bit 0 set as required by the
    // ARM ELF ABI for Thumb entry points.
    let bytes = build_elf32(
        40,
        &[0x00, 0xbf, 0x70, 0x47],
        0x1_0000,
        &[("thumb_fn", 0x1_0001, 2)],
    );
    let output = disassemble_bytes(&bytes).unwrap();
    assert!(output.contains("<thumb_fn>:"), "{output}");
    assert!(output.contains("bx lr"), "{output}");
    assert!(!output.contains(".hword"), "{output}");
    assert!(!output.contains(".word"), "{output}");
}

#[test]
fn arm_nonconforming_ldrd_becomes_raw_word_without_panicking() {
    // ARM LDRD (immediate) with Rt=15: yaxpeax-arm 0.5.0 allowed this
    // nonconforming encoding and then panicked in Reg::from_u8(16).
    let mut text = Vec::new();
    text.extend_from_slice(&0xe1cf_00d0u32.to_le_bytes());
    text.extend_from_slice(&0xe12f_ff1eu32.to_le_bytes()); // bx lr
    let bytes = build_elf32(40, &text, 0x1_0000, &[("arm_fn", 0x1_0000, 2)]);
    let output = disassemble_bytes(&bytes).unwrap();
    assert!(output.contains("<arm_fn>:"), "{output}");
    assert!(output.contains(".word 0xe1cf00d0"), "{output}");
    assert!(output.contains("bx lr"), "{output}");
}

#[test]
fn decoder_panic_is_contained() {
    assert!(catch_embedded_decode_panic(|| panic!("simulated decoder panic")).is_none());
}

fn fixture(relative: &str) -> PathBuf {
    let mut path = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    path.pop();
    path.pop();
    path.join("fixtures").join(relative)
}

fn wrap_fat32(slice: &[u8], little_endian: bool) -> Vec<u8> {
    let offset = 0x100usize;
    let mut bytes = Vec::new();
    if little_endian {
        bytes.extend_from_slice(&[0xbe, 0xba, 0xfe, 0xca]);
        bytes.extend_from_slice(&1u32.to_le_bytes());
        bytes.extend_from_slice(&0x0100_0007u32.to_le_bytes());
        bytes.extend_from_slice(&3u32.to_le_bytes());
        bytes.extend_from_slice(&(offset as u32).to_le_bytes());
        bytes.extend_from_slice(&(slice.len() as u32).to_le_bytes());
        bytes.extend_from_slice(&12u32.to_le_bytes());
    } else {
        bytes.extend_from_slice(&[0xca, 0xfe, 0xba, 0xbe]);
        bytes.extend_from_slice(&1u32.to_be_bytes());
        bytes.extend_from_slice(&0x0100_0007u32.to_be_bytes());
        bytes.extend_from_slice(&3u32.to_be_bytes());
        bytes.extend_from_slice(&(offset as u32).to_be_bytes());
        bytes.extend_from_slice(&(slice.len() as u32).to_be_bytes());
        bytes.extend_from_slice(&12u32.to_be_bytes());
    }
    bytes.resize(offset, 0);
    bytes.extend_from_slice(slice);
    bytes
}

fn build_elf64(
    machine: u16,
    text: &[u8],
    text_address: u64,
    symbols: &[(&str, u64, u8)],
) -> Vec<u8> {
    let shstrtab = b"\0.text\0.symtab\0.strtab\0.shstrtab\0";
    let mut strtab = vec![0u8];
    let mut symtab = vec![0u8; 24];
    for (name, value, kind) in symbols {
        let name_offset = strtab.len() as u32;
        strtab.extend_from_slice(name.as_bytes());
        strtab.push(0);
        symtab.extend_from_slice(&name_offset.to_le_bytes());
        symtab.push(0x10 | *kind);
        symtab.push(0);
        symtab.extend_from_slice(&1u16.to_le_bytes());
        symtab.extend_from_slice(&value.to_le_bytes());
        symtab.extend_from_slice(&0u64.to_le_bytes());
    }

    let mut bytes = vec![0u8; 64];
    let text_offset = bytes.len();
    bytes.extend_from_slice(text);
    while !bytes.len().is_multiple_of(8) {
        bytes.push(0);
    }
    let sym_offset = bytes.len();
    bytes.extend_from_slice(&symtab);
    let str_offset = bytes.len();
    bytes.extend_from_slice(&strtab);
    let shstr_offset = bytes.len();
    bytes.extend_from_slice(shstrtab);
    while !bytes.len().is_multiple_of(8) {
        bytes.push(0);
    }
    let shoff = bytes.len();
    let mut sections = Vec::new();
    for (name, kind, flags, address, offset, size, link, info, align, entsize) in [
        (0u32, 0u32, 0u64, 0u64, 0u64, 0u64, 0u32, 0u32, 0u64, 0u64),
        (
            1,
            1,
            0x6,
            text_address,
            text_offset as u64,
            text.len() as u64,
            0,
            0,
            4,
            0,
        ),
        (
            7,
            2,
            0,
            0,
            sym_offset as u64,
            symtab.len() as u64,
            3,
            1,
            8,
            24,
        ),
        (
            15,
            3,
            0,
            0,
            str_offset as u64,
            strtab.len() as u64,
            0,
            0,
            1,
            0,
        ),
        (
            23,
            3,
            0,
            0,
            shstr_offset as u64,
            shstrtab.len() as u64,
            0,
            0,
            1,
            0,
        ),
    ] {
        sections.extend_from_slice(&name.to_le_bytes());
        sections.extend_from_slice(&kind.to_le_bytes());
        sections.extend_from_slice(&flags.to_le_bytes());
        sections.extend_from_slice(&address.to_le_bytes());
        sections.extend_from_slice(&offset.to_le_bytes());
        sections.extend_from_slice(&size.to_le_bytes());
        sections.extend_from_slice(&link.to_le_bytes());
        sections.extend_from_slice(&info.to_le_bytes());
        sections.extend_from_slice(&align.to_le_bytes());
        sections.extend_from_slice(&entsize.to_le_bytes());
    }
    bytes.extend_from_slice(&sections);

    let mut header = Vec::with_capacity(64);
    header.extend_from_slice(b"\x7fELF");
    header.extend_from_slice(&[2, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    header.extend_from_slice(&2u16.to_le_bytes());
    header.extend_from_slice(&machine.to_le_bytes());
    header.extend_from_slice(&1u32.to_le_bytes());
    header.extend_from_slice(&text_address.to_le_bytes());
    header.extend_from_slice(&0u64.to_le_bytes());
    header.extend_from_slice(&(shoff as u64).to_le_bytes());
    header.extend_from_slice(&0u32.to_le_bytes());
    header.extend_from_slice(&64u16.to_le_bytes());
    header.extend_from_slice(&0u16.to_le_bytes());
    header.extend_from_slice(&0u16.to_le_bytes());
    header.extend_from_slice(&64u16.to_le_bytes());
    header.extend_from_slice(&5u16.to_le_bytes());
    header.extend_from_slice(&4u16.to_le_bytes());
    bytes[..64].copy_from_slice(&header);
    bytes
}

fn build_elf32(
    machine: u16,
    text: &[u8],
    text_address: u32,
    symbols: &[(&str, u32, u8)],
) -> Vec<u8> {
    let shstrtab = b"\0.text\0.symtab\0.strtab\0.shstrtab\0";
    let mut strtab = vec![0u8];
    let mut symtab = vec![0u8; 16];
    for (name, value, kind) in symbols {
        let name_offset = strtab.len() as u32;
        strtab.extend_from_slice(name.as_bytes());
        strtab.push(0);
        symtab.extend_from_slice(&name_offset.to_le_bytes());
        symtab.extend_from_slice(&value.to_le_bytes());
        symtab.extend_from_slice(&0u32.to_le_bytes());
        symtab.push(0x10 | *kind);
        symtab.push(0);
        symtab.extend_from_slice(&1u16.to_le_bytes());
    }

    let mut bytes = vec![0u8; 52];
    let text_offset = bytes.len();
    bytes.extend_from_slice(text);
    while !bytes.len().is_multiple_of(4) {
        bytes.push(0);
    }
    let sym_offset = bytes.len();
    bytes.extend_from_slice(&symtab);
    let str_offset = bytes.len();
    bytes.extend_from_slice(&strtab);
    let shstr_offset = bytes.len();
    bytes.extend_from_slice(shstrtab);
    while !bytes.len().is_multiple_of(4) {
        bytes.push(0);
    }
    let shoff = bytes.len();
    let mut sections = Vec::new();
    for (name, kind, flags, address, offset, size, link, info, align, entsize) in [
        (0u32, 0u32, 0u32, 0u32, 0u32, 0u32, 0u32, 0u32, 0u32, 0u32),
        (
            1,
            1,
            0x6,
            text_address,
            text_offset as u32,
            text.len() as u32,
            0,
            0,
            4,
            0,
        ),
        (
            7,
            2,
            0,
            0,
            sym_offset as u32,
            symtab.len() as u32,
            3,
            1,
            4,
            16,
        ),
        (
            15,
            3,
            0,
            0,
            str_offset as u32,
            strtab.len() as u32,
            0,
            0,
            1,
            0,
        ),
        (
            23,
            3,
            0,
            0,
            shstr_offset as u32,
            shstrtab.len() as u32,
            0,
            0,
            1,
            0,
        ),
    ] {
        sections.extend_from_slice(&name.to_le_bytes());
        sections.extend_from_slice(&kind.to_le_bytes());
        sections.extend_from_slice(&flags.to_le_bytes());
        sections.extend_from_slice(&address.to_le_bytes());
        sections.extend_from_slice(&offset.to_le_bytes());
        sections.extend_from_slice(&size.to_le_bytes());
        sections.extend_from_slice(&link.to_le_bytes());
        sections.extend_from_slice(&info.to_le_bytes());
        sections.extend_from_slice(&align.to_le_bytes());
        sections.extend_from_slice(&entsize.to_le_bytes());
    }
    bytes.extend_from_slice(&sections);

    let mut header = Vec::with_capacity(52);
    header.extend_from_slice(b"\x7fELF");
    header.extend_from_slice(&[1, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    header.extend_from_slice(&2u16.to_le_bytes());
    header.extend_from_slice(&machine.to_le_bytes());
    header.extend_from_slice(&1u32.to_le_bytes());
    header.extend_from_slice(&text_address.to_le_bytes());
    header.extend_from_slice(&0u32.to_le_bytes());
    header.extend_from_slice(&(shoff as u32).to_le_bytes());
    header.extend_from_slice(&0u32.to_le_bytes());
    header.extend_from_slice(&52u16.to_le_bytes());
    header.extend_from_slice(&0u16.to_le_bytes());
    header.extend_from_slice(&0u16.to_le_bytes());
    header.extend_from_slice(&40u16.to_le_bytes());
    header.extend_from_slice(&5u16.to_le_bytes());
    header.extend_from_slice(&4u16.to_le_bytes());
    bytes[..52].copy_from_slice(&header);
    bytes
}
