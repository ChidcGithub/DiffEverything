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

fn rv_i(imm: i32, rs1: u32, funct3: u32, rd: u32, opcode: u32) -> u32 {
    ((imm as u32 & 0xfff) << 20)
        | ((rs1 & 0x1f) << 15)
        | ((funct3 & 0x7) << 12)
        | ((rd & 0x1f) << 7)
        | (opcode & 0x7f)
}

fn rv_r(funct7: u32, rs2: u32, rs1: u32, funct3: u32, rd: u32, opcode: u32) -> u32 {
    ((funct7 & 0x7f) << 25)
        | ((rs2 & 0x1f) << 20)
        | ((rs1 & 0x1f) << 15)
        | ((funct3 & 0x7) << 12)
        | ((rd & 0x1f) << 7)
        | (opcode & 0x7f)
}

fn rv_s(imm: i32, rs2: u32, rs1: u32, funct3: u32, opcode: u32) -> u32 {
    let imm = imm as u32;
    (((imm >> 5) & 0x7f) << 25)
        | ((rs2 & 0x1f) << 20)
        | ((rs1 & 0x1f) << 15)
        | ((funct3 & 0x7) << 12)
        | ((imm & 0x1f) << 7)
        | (opcode & 0x7f)
}

fn rv_b(imm: i32, rs2: u32, rs1: u32, funct3: u32) -> u32 {
    let imm = imm as u32;
    (((imm >> 12) & 1) << 31)
        | (((imm >> 5) & 0x3f) << 25)
        | ((rs2 & 0x1f) << 20)
        | ((rs1 & 0x1f) << 15)
        | ((funct3 & 0x7) << 12)
        | (((imm >> 1) & 0xf) << 8)
        | (((imm >> 11) & 1) << 7)
        | 0x63
}

fn rv_j(imm: i32, rd: u32) -> u32 {
    let imm = imm as u32;
    (((imm >> 20) & 1) << 31)
        | (((imm >> 1) & 0x3ff) << 21)
        | (((imm >> 11) & 1) << 20)
        | (((imm >> 12) & 0xff) << 12)
        | ((rd & 0x1f) << 7)
        | 0x6f
}

fn decode_riscv_text(bytes: &[u8], address: u64, is_64: bool, little_endian: bool) -> String {
    match riscv::decode(bytes, address, is_64, little_endian) {
        DecodeStep::Instruction { text, .. } => text,
        other => panic!("expected riscv instruction, got {other:?}"),
    }
}

fn decode_ppc_text(bytes: &[u8], address: u64, is_64: bool, little_endian: bool) -> String {
    match powerpc::decode(bytes, address, is_64, little_endian) {
        DecodeStep::Instruction { text, .. } => text,
        other => panic!("expected powerpc instruction, got {other:?}"),
    }
}

#[test]
fn decodes_riscv_base_m_and_system_instructions() {
    let addi = rv_i(1, 10, 0, 10, 0x13).to_le_bytes();
    assert_eq!(
        decode_riscv_text(&addi, 0x1000, true, true),
        "addi a0, a0, 1"
    );
    let lw = rv_i(16, 10, 2, 10, 0x03).to_le_bytes();
    assert_eq!(decode_riscv_text(&lw, 0x1000, true, true), "lw a0, 16(a0)");
    assert_eq!(
        decode_riscv_text(
            &rv_i(16, 10, 2, 10, 0x03).to_le_bytes(),
            0x1000,
            false,
            true
        ),
        "lw a0, 16(a0)"
    );
    let sw = rv_s(24, 11, 2, 2, 0x23).to_le_bytes();
    assert_eq!(decode_riscv_text(&sw, 0x1000, true, true), "sw a1, 24(sp)");
    let jal = rv_j(0x10, 1).to_le_bytes();
    assert_eq!(
        decode_riscv_text(&jal, 0x10000, true, true),
        "jal ra, 0x10010"
    );
    let ret = 0x0000_8067u32.to_le_bytes();
    assert_eq!(decode_riscv_text(&ret, 0x10000, true, true), "ret");
    let beq = rv_b(8, 11, 10, 0).to_le_bytes();
    assert_eq!(
        decode_riscv_text(&beq, 0x10000, true, true),
        "beq a0, a1, 0x10008"
    );
    let mul = rv_r(0x01, 12, 11, 0, 10, 0x33).to_le_bytes();
    assert_eq!(
        decode_riscv_text(&mul, 0x10000, true, true),
        "mul a0, a1, a2"
    );
    let amoadd =
        (1u32 << 26 | 1 << 25 | 12 << 20 | 11 << 15 | 2 << 12 | 10 << 7 | 0x2f).to_le_bytes();
    assert_eq!(
        decode_riscv_text(&amoadd, 0x10000, true, true),
        "amoadd.w.aqrl a0, a2, (a1)"
    );
    let fence = 0x0ff0_000fu32.to_le_bytes();
    assert_eq!(
        decode_riscv_text(&fence, 0x10000, true, true),
        "fence iorw, iorw"
    );
    let csrrw = ((0x300u32 << 20) | (11 << 15) | (1 << 12) | (10 << 7) | 0x73).to_le_bytes();
    assert_eq!(
        decode_riscv_text(&csrrw, 0x10000, true, true),
        "csrrw a0, 0x300, a1"
    );
    let unknown = 0xffff_ffffu32.to_le_bytes();
    assert_eq!(
        riscv::decode(&unknown, 0x1000, true, true),
        DecodeStep::Unknown { len: 4 }
    );
}

#[test]
fn decodes_riscv_compressed_instructions_and_unknown_halfwords() {
    let addi = 0x0505u16.to_le_bytes();
    assert_eq!(
        riscv::decode(&addi, 0x20000, true, true),
        DecodeStep::Instruction {
            len: 2,
            text: "addi a0, a0, 1".to_string()
        }
    );
    let nop = 0x0001u16.to_le_bytes();
    assert_eq!(
        riscv::decode(&nop, 0x20000, true, true),
        DecodeStep::Instruction {
            len: 2,
            text: "nop".to_string()
        }
    );
    let lw = 0x4108u16.to_le_bytes();
    assert_eq!(
        riscv::decode(&lw, 0x20000, true, true),
        DecodeStep::Instruction {
            len: 2,
            text: "lw a0, 0(a0)".to_string()
        }
    );
    let invalid = 0x0000u16.to_le_bytes();
    assert_eq!(
        riscv::decode(&invalid, 0x20000, true, true),
        DecodeStep::Unknown { len: 2 }
    );
}

#[test]
fn disassembles_riscv_elf_with_symbols_and_address_independence() {
    let mut text = Vec::new();
    for word in [
        rv_i(1, 10, 0, 10, 0x13),
        rv_i(16, 10, 2, 10, 0x03),
        rv_s(24, 11, 2, 2, 0x23),
        rv_b(8, 11, 10, 0),
        rv_j(8, 1),
        rv_r(0x01, 12, 11, 0, 10, 0x33),
        0x0000_8067,
    ] {
        text.extend_from_slice(&word.to_le_bytes());
    }
    let first = build_elf64_endian(
        243,
        &text,
        0x1_0000,
        &[("func", 0x1_0000, 2), ("callee", 0x1_0018, 2)],
        true,
    );
    let output = disassemble_bytes(&first).unwrap();
    assert!(output.contains("<func>:"), "{output}");
    assert!(output.contains("addi a0, a0, 1"), "{output}");
    assert!(output.contains("lw a0, 16(a0)"), "{output}");
    assert!(output.contains("sw a1, 24(sp)"), "{output}");
    assert!(output.contains("beq a0, a1, 0x10014"), "{output}");
    assert!(output.contains("jal ra, 0x10018"), "{output}");
    assert!(output.contains("mul a0, a1, a2"), "{output}");
    assert!(output.contains("ret"), "{output}");
    let summary = crate::diff::native_semantic::summarize(&output);
    assert!(summary.contains("calls=callee"), "{summary}");

    let shifted = build_elf64_endian(
        243,
        &text,
        0x2_0000,
        &[("func", 0x2_0000, 2), ("callee", 0x2_0018, 2)],
        true,
    );
    let output_shifted = disassemble_bytes(&shifted).unwrap();
    assert!(
        output_shifted.contains("jal ra, 0x20018"),
        "{output_shifted}"
    );
    let shifted_summary = crate::diff::native_semantic::summarize(&output_shifted);
    assert_eq!(summary, shifted_summary);

    let parsed = crate::diff::executable::parse_executable(&first).unwrap();
    assert_eq!(parsed["architecture"], "Riscv64");
    assert!(
        parsed["symbols"]
            .as_array()
            .unwrap()
            .iter()
            .any(|symbol| { symbol["name"] == "func" && symbol["architecture"] == "Riscv64" })
    );

    let rv32_text = [
        rv_i(1, 10, 0, 10, 0x13).to_le_bytes(),
        0x0000_8067u32.to_le_bytes(),
    ]
    .concat();
    let rv32 = build_elf32_endian(243, &rv32_text, 0x1_0000, &[("rv32_fn", 0x1_0000, 2)], true);
    let rv32_output = disassemble_bytes(&rv32).unwrap();
    assert!(rv32_output.contains("addi a0, a0, 1"), "{rv32_output}");
    assert!(rv32_output.contains("ret"), "{rv32_output}");
    let rv32_parsed = crate::diff::executable::parse_executable(&rv32).unwrap();
    assert_eq!(rv32_parsed["architecture"], "Riscv32");
    assert!(
        rv32_parsed["symbols"]
            .as_array()
            .unwrap()
            .iter()
            .any(|symbol| { symbol["name"] == "rv32_fn" && symbol["architecture"] == "Riscv32" })
    );

    let changed_text = [
        rv_i(2, 10, 0, 10, 0x13).to_le_bytes(),
        0x0000_8067u32.to_le_bytes(),
    ]
    .concat();
    let changed = build_elf32_endian(243, &changed_text, 0x1_0000, &[], true);
    let changed_output = disassemble_bytes(&changed).unwrap();
    assert!(
        crate::diff::native_semantic::summarize(&rv32_output)
            != crate::diff::native_semantic::summarize(&changed_output)
    );
    let options = DisassemblyOptions::new(None, 3, 100);
    let diff = compare_bytes(&rv32, &changed, &options).unwrap();
    assert!(!diff.text.hunks.is_empty(), "{:?}", diff.text);
}

#[test]
fn decodes_powerpc_instructions_big_and_little_endian() {
    assert_eq!(
        decode_ppc_text(&0x3863_0001u32.to_be_bytes(), 0x1000, false, false),
        "addi r3, r3, 1"
    );
    assert_eq!(
        decode_ppc_text(&0x3863_0001u32.to_le_bytes(), 0x1000, true, true),
        "addi r3, r3, 1"
    );
    assert_eq!(
        decode_ppc_text(&0x4e80_0020u32.to_be_bytes(), 0x1000, false, false),
        "blr"
    );
    assert_eq!(
        decode_ppc_text(&0x4800_0008u32.to_be_bytes(), 0x40_0000, false, false),
        "b 0x400008"
    );
    assert_eq!(
        decode_ppc_text(&0x4800_0009u32.to_be_bytes(), 0x40_0000, false, false),
        "bl 0x400008"
    );
    assert_eq!(
        decode_ppc_text(&0x8063_0000u32.to_be_bytes(), 0x1000, false, false),
        "lwz r3, 0(r3)"
    );
    assert_eq!(
        decode_ppc_text(&0x9064_0004u32.to_be_bytes(), 0x1000, false, false),
        "stw r3, 4(r4)"
    );
    assert_eq!(
        decode_ppc_text(&0x7c63_2214u32.to_be_bytes(), 0x1000, false, false),
        "add r3, r3, r4"
    );
    let rlwinm = (21u32 << 26) | (3 << 21) | (3 << 16) | (1 << 11) | (31 << 1);
    assert_eq!(
        decode_ppc_text(&rlwinm.to_be_bytes(), 0x1000, false, false),
        "rlwinm r3, r3, 1, 0, 31"
    );
    let bc = (16u32 << 26) | (12 << 21) | (2 << 16) | (2 << 2);
    assert_eq!(
        decode_ppc_text(&bc.to_be_bytes(), 0x1000, false, false),
        "bc 12, 2, 0x1008"
    );
    let bcl = bc | 1;
    assert_eq!(
        decode_ppc_text(&bcl.to_be_bytes(), 0x1000, false, false),
        "bcl 12, 2, 0x1008"
    );
    assert_eq!(
        decode_ppc_text(&0x7c08_02a6u32.to_be_bytes(), 0x1000, false, false),
        "mflr r0"
    );
    assert_eq!(
        decode_ppc_text(
            &((11u32 << 26) | (3 << 16) | 10).to_be_bytes(),
            0x1000,
            false,
            false
        ),
        "cmpwi r3, 10"
    );
    assert_eq!(
        decode_ppc_text(&0xe863_0000u32.to_be_bytes(), 0x1000, true, false),
        "ld r3, 0(r3)"
    );
    assert_eq!(
        decode_ppc_text(&0xf864_0008u32.to_be_bytes(), 0x1000, true, false),
        "std r3, 8(r4)"
    );
    assert_eq!(
        powerpc::decode(&0xdead_beefu32.to_be_bytes(), 0x1000, false, false),
        DecodeStep::Unknown { len: 4 }
    );
}

#[test]
fn disassembles_powerpc_and_powerpc64_elf_with_symbols() {
    let mut text = Vec::new();
    for word in [
        0x3863_0001u32,
        0x8063_0000,
        0x9064_0004,
        0x7c63_2214,
        0x4800_0009,
        0x4800_0008,
        0x4e80_0020,
        0x4e80_0020,
    ] {
        text.extend_from_slice(&word.to_be_bytes());
    }
    let ppc = build_elf32_endian(
        20,
        &text,
        0x1_0000,
        &[("func", 0x1_0000, 2), ("callee", 0x1_0018, 2)],
        false,
    );
    let output = disassemble_bytes(&ppc).unwrap();
    assert!(output.contains("<func>:"), "{output}");
    assert!(output.contains("addi r3, r3, 1"), "{output}");
    assert!(output.contains("lwz r3, 0(r3)"), "{output}");
    assert!(output.contains("stw r3, 4(r4)"), "{output}");
    assert!(output.contains("add r3, r3, r4"), "{output}");
    assert!(output.contains("bl 0x10018"), "{output}");
    assert!(output.contains("b 0x1001c"), "{output}");
    assert!(output.contains("<callee>:"), "{output}");
    assert!(output.contains("blr"), "{output}");
    let summary = crate::diff::native_semantic::summarize(&output);
    assert!(
        summary.contains("// fn func insns=6 blocks=1 calls=callee"),
        "{summary}"
    );
    let parsed = crate::diff::executable::parse_executable(&ppc).unwrap();
    assert_eq!(parsed["architecture"], "PowerPc");
    assert!(
        parsed["symbols"]
            .as_array()
            .unwrap()
            .iter()
            .any(|symbol| { symbol["name"] == "func" && symbol["architecture"] == "PowerPc" })
    );

    let mut ppc64_text = Vec::new();
    for word in [
        0xe863_0000u32,
        0xf864_0008,
        0x3863_0001,
        0x4e80_0020,
        0xdead_beef,
    ] {
        ppc64_text.extend_from_slice(&word.to_be_bytes());
    }
    let ppc64 = build_elf64_endian(
        21,
        &ppc64_text,
        0x2_0000,
        &[("ppc64_fn", 0x2_0000, 2)],
        false,
    );
    let ppc64_output = disassemble_bytes(&ppc64).unwrap();
    assert!(ppc64_output.contains("ld r3, 0(r3)"), "{ppc64_output}");
    assert!(ppc64_output.contains("std r3, 8(r4)"), "{ppc64_output}");
    assert!(ppc64_output.contains("addi r3, r3, 1"), "{ppc64_output}");
    assert!(ppc64_output.contains("blr"), "{ppc64_output}");
    assert!(ppc64_output.contains(".word 0xdeadbeef"), "{ppc64_output}");
    let parsed64 = crate::diff::executable::parse_executable(&ppc64).unwrap();
    assert_eq!(parsed64["architecture"], "PowerPc64");

    let mut ppc64_le_text = Vec::new();
    for word in [0x3863_0001u32, 0x4e80_0020] {
        ppc64_le_text.extend_from_slice(&word.to_le_bytes());
    }
    let ppc64_le = build_elf64_endian(
        21,
        &ppc64_le_text,
        0x3_0000,
        &[("ppc64le_fn", 0x3_0000, 2)],
        true,
    );
    let ppc64_le_output = disassemble_bytes(&ppc64_le).unwrap();
    assert!(
        ppc64_le_output.contains("addi r3, r3, 1"),
        "{ppc64_le_output}"
    );
    assert!(ppc64_le_output.contains("blr"), "{ppc64_le_output}");
    let parsed_le = crate::diff::executable::parse_executable(&ppc64_le).unwrap();
    assert_eq!(parsed_le["architecture"], "PowerPc64");
    assert_eq!(parsed_le["endianness"], "little");
}

#[test]
fn recovers_after_unknown_powerpc_word() {
    let mut text = Vec::new();
    text.extend_from_slice(&0x3863_0001u32.to_be_bytes());
    text.extend_from_slice(&0xdead_beefu32.to_be_bytes());
    text.extend_from_slice(&0x3863_0002u32.to_be_bytes());
    let bytes = build_elf32_endian(20, &text, 0x1_0000, &[("ppc_fn", 0x1_0000, 2)], false);
    let output = disassemble_bytes(&bytes).unwrap();
    assert!(output.contains("<ppc_fn>:"), "{output}");
    assert!(output.contains("addi r3, r3, 1"), "{output}");
    assert!(output.contains(".word 0xdeadbeef"), "{output}");
    assert!(output.contains("addi r3, r3, 2"), "{output}");
}

#[test]
fn decodes_riscv_floating_point_vector_and_rotate_instructions() {
    let rori = rv_i((0x18 << 6) | 3, 11, 5, 10, 0x13).to_le_bytes();
    assert_eq!(
        decode_riscv_text(&rori, 0x1000, true, true),
        "rori a0, a1, 3"
    );
    let ror = rv_r(0x30, 12, 11, 5, 10, 0x33).to_le_bytes();
    assert_eq!(
        decode_riscv_text(&ror, 0x1000, true, true),
        "ror a0, a1, a2"
    );
    let rorw = rv_r(0x30, 12, 11, 5, 10, 0x3b).to_le_bytes();
    assert_eq!(
        decode_riscv_text(&rorw, 0x1000, true, true),
        "rorw a0, a1, a2"
    );

    let flw = rv_i(16, 10, 2, 10, 0x07).to_le_bytes();
    assert_eq!(
        decode_riscv_text(&flw, 0x1000, true, true),
        "flw fa0, 16(a0)"
    );
    let fsd = rv_s(24, 11, 2, 3, 0x27).to_le_bytes();
    assert_eq!(
        decode_riscv_text(&fsd, 0x1000, true, true),
        "fsd fa1, 24(sp)"
    );
    let fadd_s = rv_r(0x00, 12, 11, 0, 10, 0x53).to_le_bytes();
    assert_eq!(
        decode_riscv_text(&fadd_s, 0x1000, true, true),
        "fadd.s fa0, fa1, fa2, rne"
    );
    let fadd_d = rv_r(0x01, 12, 11, 0, 10, 0x53).to_le_bytes();
    assert_eq!(
        decode_riscv_text(&fadd_d, 0x1000, true, true),
        "fadd.d fa0, fa1, fa2, rne"
    );
    let fmadd_s = ((13u32 << 27) | (12 << 20) | (11 << 15) | (10 << 7) | 0x43).to_le_bytes();
    assert_eq!(
        decode_riscv_text(&fmadd_s, 0x1000, true, true),
        "fmadd.s fa0, fa1, fa2, fa3, rne"
    );
    let feq_s = rv_r(0x50, 12, 11, 2, 10, 0x53).to_le_bytes();
    assert_eq!(
        decode_riscv_text(&feq_s, 0x1000, true, true),
        "feq.s a0, fa1, fa2"
    );
    let fcvt_ws = rv_r(0x60, 0, 11, 0, 10, 0x53).to_le_bytes();
    assert_eq!(
        decode_riscv_text(&fcvt_ws, 0x1000, true, true),
        "fcvt.w.s a0, fa1, rne"
    );

    let vsetvli = ((11u32 << 15) | (7 << 12) | (10 << 7) | 0x57).to_le_bytes();
    assert_eq!(
        decode_riscv_text(&vsetvli, 0x1000, true, true),
        "vsetvli a0, a1, 0x0"
    );
    let vadd_vv = ((1u32 << 25) | (12 << 20) | (11 << 15) | (10 << 7) | 0x57).to_le_bytes();
    assert_eq!(
        decode_riscv_text(&vadd_vv, 0x1000, true, true),
        "vadd.vv v10, v12, v11"
    );
    let vadd_vx =
        ((1u32 << 25) | (12 << 20) | (11 << 15) | (4 << 12) | (10 << 7) | 0x57).to_le_bytes();
    assert_eq!(
        decode_riscv_text(&vadd_vx, 0x1000, true, true),
        "vadd.vx v10, v12, a1"
    );
    let masked_vadd = (12u32 << 20) | (11 << 15) | (10 << 7) | 0x57;
    assert_eq!(
        decode_riscv_text(&masked_vadd.to_le_bytes(), 0x1000, true, true),
        "vadd.vv v10, v12, v11, v0.t"
    );
}

#[test]
fn decodes_powerpc_floating_point_and_64bit_rotate_instructions() {
    assert_eq!(
        decode_ppc_text(&0x7800_d182u32.to_be_bytes(), 0x1000, true, false),
        "rldicl r0, r0, 58, 6"
    );
    assert_eq!(
        decode_ppc_text(&0x78a5_0108u32.to_be_bytes(), 0x1000, true, false),
        "rldic r5, r5, 0, 4"
    );
    let rldcl = (30u32 << 26) | (3 << 21) | (4 << 16) | (5 << 11) | (0x14 << 5) | 0x10;
    assert_eq!(
        decode_ppc_text(&rldcl.to_be_bytes(), 0x1000, true, false),
        "rldcl r4, r3, r5, 10"
    );
    let rldcr = rldcl | 0x2;
    assert_eq!(
        decode_ppc_text(&rldcr.to_be_bytes(), 0x1000, true, false),
        "rldcr r4, r3, r5, 10"
    );
    assert_eq!(
        powerpc::decode(&rldcl.to_be_bytes(), 0x1000, false, false),
        DecodeStep::Unknown { len: 4 }
    );
    let lfd = (50u32 << 26) | (3 << 21) | (4 << 16) | 8;
    assert_eq!(
        decode_ppc_text(&lfd.to_be_bytes(), 0x1000, false, false),
        "lfd f3, 8(r4)"
    );
    let stfd = (54u32 << 26) | (1 << 21) | (3 << 16) | 0xfff8;
    assert_eq!(
        decode_ppc_text(&stfd.to_be_bytes(), 0x1000, false, false),
        "stfd f1, -8(r3)"
    );
    let fadd = (63u32 << 26) | (1 << 21) | (2 << 16) | (3 << 11) | (21 << 1);
    assert_eq!(
        decode_ppc_text(&fadd.to_be_bytes(), 0x1000, false, false),
        "fadd f1, f2, f3"
    );
    let fmuls = (59u32 << 26) | (1 << 21) | (2 << 16) | (3 << 6) | (25 << 1);
    assert_eq!(
        decode_ppc_text(&fmuls.to_be_bytes(), 0x1000, false, false),
        "fmuls f1, f2, f3"
    );
    let lfsx = (31u32 << 26) | (3 << 21) | (4 << 16) | (5 << 11) | (535 << 1);
    assert_eq!(
        decode_ppc_text(&lfsx.to_be_bytes(), 0x1000, false, false),
        "lfsx f3, r4, r5"
    );
}

#[test]
fn disassembles_big_endian_aarch64_and_arm_with_suffixed_mapping_symbols() {
    let mut aarch64_text = Vec::new();
    aarch64_text.extend_from_slice(&0xd503_201fu32.to_be_bytes()); // nop
    aarch64_text.extend_from_slice(&0xd65f_03c0u32.to_be_bytes()); // ret
    let aarch64 = build_elf64_endian(
        183,
        &aarch64_text,
        0x1_0000,
        &[("be_fn", 0x1_0000, 2)],
        false,
    );
    let output = disassemble_bytes(&aarch64).unwrap();
    assert!(output.contains("nop"), "{output}");
    assert!(output.contains("ret"), "{output}");
    assert!(!output.contains(".word"), "{output}");

    let mut arm_text = Vec::new();
    arm_text.extend_from_slice(&0xe12f_ff1eu32.to_be_bytes()); // bx lr
    let arm = build_elf32_endian(
        40,
        &arm_text,
        0x1_0000,
        &[("$a", 0x1_0000, 0), ("arm_fn", 0x1_0000, 2)],
        false,
    );
    let arm_output = disassemble_bytes(&arm).unwrap();
    assert!(arm_output.contains("bx lr"), "{arm_output}");
    assert!(!arm_output.contains(".word"), "{arm_output}");

    let mut thumb_text = Vec::new();
    thumb_text.extend_from_slice(&0xbf00u16.to_be_bytes()); // thumb nop
    thumb_text.extend_from_slice(&0x4770u16.to_be_bytes()); // thumb bx lr
    let thumb = build_elf32_endian(
        40,
        &thumb_text,
        0x2_0000,
        &[("$t.0", 0x2_0000, 0), ("thumb_fn", 0x2_0001, 2)],
        false,
    );
    let thumb_output = disassemble_bytes(&thumb).unwrap();
    assert!(thumb_output.contains("bx lr"), "{thumb_output}");
    assert!(!thumb_output.contains(".hword"), "{thumb_output}");
    assert!(!thumb_output.contains(".word"), "{thumb_output}");

    let mut mixed_text = Vec::new();
    mixed_text.extend_from_slice(&0xe12f_ff1eu32.to_le_bytes()); // ARM bx lr
    mixed_text.extend_from_slice(&[0x00, 0xbf, 0x70, 0x47]); // Thumb nop; bx lr
    mixed_text.extend_from_slice(&0xdead_beefu32.to_le_bytes()); // data word
    let mixed = build_elf32(
        40,
        &mixed_text,
        0x1_0000,
        &[
            ("$a", 0x1_0000, 0),
            ("arm_fn", 0x1_0000, 2),
            ("$t.0", 0x1_0004, 0),
            ("thumb_fn", 0x1_0004, 2),
            ("$d.0", 0x1_0008, 0),
        ],
    );
    let mixed_output = disassemble_bytes(&mixed).unwrap();
    assert!(mixed_output.contains("bx lr"), "{mixed_output}");
    assert!(mixed_output.contains("nop"), "{mixed_output}");
    assert!(mixed_output.contains(".word 0xdeadbeef"), "{mixed_output}");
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

fn push_elf_u16(bytes: &mut Vec<u8>, value: u16, little_endian: bool) {
    if little_endian {
        bytes.extend_from_slice(&value.to_le_bytes());
    } else {
        bytes.extend_from_slice(&value.to_be_bytes());
    }
}

fn push_elf_u32(bytes: &mut Vec<u8>, value: u32, little_endian: bool) {
    if little_endian {
        bytes.extend_from_slice(&value.to_le_bytes());
    } else {
        bytes.extend_from_slice(&value.to_be_bytes());
    }
}

fn push_elf_u64(bytes: &mut Vec<u8>, value: u64, little_endian: bool) {
    if little_endian {
        bytes.extend_from_slice(&value.to_le_bytes());
    } else {
        bytes.extend_from_slice(&value.to_be_bytes());
    }
}

fn build_elf64_endian(
    machine: u16,
    text: &[u8],
    text_address: u64,
    symbols: &[(&str, u64, u8)],
    little_endian: bool,
) -> Vec<u8> {
    let shstrtab = b"\0.text\0.symtab\0.strtab\0.shstrtab\0";
    let mut strtab = vec![0u8];
    let mut symtab = vec![0u8; 24];
    for (name, value, kind) in symbols {
        let name_offset = strtab.len() as u32;
        strtab.extend_from_slice(name.as_bytes());
        strtab.push(0);
        push_elf_u32(&mut symtab, name_offset, little_endian);
        symtab.push(0x10 | *kind);
        symtab.push(0);
        push_elf_u16(&mut symtab, 1, little_endian);
        push_elf_u64(&mut symtab, *value, little_endian);
        push_elf_u64(&mut symtab, 0, little_endian);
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
        push_elf_u32(&mut sections, name, little_endian);
        push_elf_u32(&mut sections, kind, little_endian);
        push_elf_u64(&mut sections, flags, little_endian);
        push_elf_u64(&mut sections, address, little_endian);
        push_elf_u64(&mut sections, offset, little_endian);
        push_elf_u64(&mut sections, size, little_endian);
        push_elf_u32(&mut sections, link, little_endian);
        push_elf_u32(&mut sections, info, little_endian);
        push_elf_u64(&mut sections, align, little_endian);
        push_elf_u64(&mut sections, entsize, little_endian);
    }
    bytes.extend_from_slice(&sections);

    let mut header = Vec::with_capacity(64);
    header.extend_from_slice(b"\x7fELF");
    header.extend_from_slice(&[
        2,
        if little_endian { 1 } else { 2 },
        1,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
    ]);
    push_elf_u16(&mut header, 2, little_endian);
    push_elf_u16(&mut header, machine, little_endian);
    push_elf_u32(&mut header, 1, little_endian);
    push_elf_u64(&mut header, text_address, little_endian);
    push_elf_u64(&mut header, 0, little_endian);
    push_elf_u64(&mut header, shoff as u64, little_endian);
    push_elf_u32(&mut header, 0, little_endian);
    push_elf_u16(&mut header, 64, little_endian);
    push_elf_u16(&mut header, 0, little_endian);
    push_elf_u16(&mut header, 0, little_endian);
    push_elf_u16(&mut header, 64, little_endian);
    push_elf_u16(&mut header, 5, little_endian);
    push_elf_u16(&mut header, 4, little_endian);
    bytes[..64].copy_from_slice(&header);
    bytes
}

fn build_elf32_endian(
    machine: u16,
    text: &[u8],
    text_address: u32,
    symbols: &[(&str, u32, u8)],
    little_endian: bool,
) -> Vec<u8> {
    let shstrtab = b"\0.text\0.symtab\0.strtab\0.shstrtab\0";
    let mut strtab = vec![0u8];
    let mut symtab = vec![0u8; 16];
    for (name, value, kind) in symbols {
        let name_offset = strtab.len() as u32;
        strtab.extend_from_slice(name.as_bytes());
        strtab.push(0);
        push_elf_u32(&mut symtab, name_offset, little_endian);
        push_elf_u32(&mut symtab, *value, little_endian);
        push_elf_u32(&mut symtab, 0, little_endian);
        symtab.push(0x10 | *kind);
        symtab.push(0);
        push_elf_u16(&mut symtab, 1, little_endian);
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
        push_elf_u32(&mut sections, name, little_endian);
        push_elf_u32(&mut sections, kind, little_endian);
        push_elf_u32(&mut sections, flags, little_endian);
        push_elf_u32(&mut sections, address, little_endian);
        push_elf_u32(&mut sections, offset, little_endian);
        push_elf_u32(&mut sections, size, little_endian);
        push_elf_u32(&mut sections, link, little_endian);
        push_elf_u32(&mut sections, info, little_endian);
        push_elf_u32(&mut sections, align, little_endian);
        push_elf_u32(&mut sections, entsize, little_endian);
    }
    bytes.extend_from_slice(&sections);

    let mut header = Vec::with_capacity(52);
    header.extend_from_slice(b"\x7fELF");
    header.extend_from_slice(&[
        1,
        if little_endian { 1 } else { 2 },
        1,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
    ]);
    push_elf_u16(&mut header, 2, little_endian);
    push_elf_u16(&mut header, machine, little_endian);
    push_elf_u32(&mut header, 1, little_endian);
    push_elf_u32(&mut header, text_address, little_endian);
    push_elf_u32(&mut header, 0, little_endian);
    push_elf_u32(&mut header, shoff as u32, little_endian);
    push_elf_u32(&mut header, 0, little_endian);
    push_elf_u16(&mut header, 52, little_endian);
    push_elf_u16(&mut header, 0, little_endian);
    push_elf_u16(&mut header, 0, little_endian);
    push_elf_u16(&mut header, 40, little_endian);
    push_elf_u16(&mut header, 5, little_endian);
    push_elf_u16(&mut header, 4, little_endian);
    bytes[..52].copy_from_slice(&header);
    bytes
}
