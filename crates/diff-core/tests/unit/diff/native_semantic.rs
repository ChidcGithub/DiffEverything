//! Unit tests for this module, compiled as its child through `#[path]`.
use super::*;

#[test]
fn summarizes_function_boundaries_calls_and_blocks() {
    let disassembly = "Disassembly of section .text:\n\
<foo>:\n\
401000: push rbp\n\
401001: call 0x402000\n\
401006: ret\n\
<bar>:\n\
401010: nop\n";
    let summary = summarize(disassembly);
    assert!(summary.contains("// fn foo"), "{summary}");
    assert!(summary.contains("insns=3"), "{summary}");
    assert!(summary.contains("blocks=1"), "{summary}");
    assert!(summary.contains("calls=0x402000"), "{summary}");
    assert!(summary.contains("// fn bar"), "{summary}");
    assert!(summary.contains("insns=1"), "{summary}");
}

#[test]
fn resolves_direct_calls_to_function_symbols() {
    let disassembly = "Disassembly of section .text:\n\
<caller>:\n\
401000: call 0x402000\n\
401005: ret\n\
<callee>:\n\
402000: ret\n";
    let summary = summarize(disassembly);
    assert!(summary.contains("calls=callee"), "{summary}");
}

#[test]
fn parses_external_objdump_function_labels() {
    let disassembly = "Disassembly of section .text:\n\
0000000000401000 <demo>:\n\
  401000:\tpush   %rbp\n\
  401001:\tcall   402000 <helper>\n\
  401006:\tret\n\
0000000000402000 <helper>:\n\
  402000:\tret\n";
    let summary = summarize(disassembly);
    assert!(summary.contains("// fn demo"), "{summary}");
    assert!(summary.contains("// fn helper"), "{summary}");
    assert!(summary.contains("calls=helper"), "{summary}");
}

#[test]
fn normalizes_absolute_addresses() {
    assert_eq!(normalize_instruction("call 0x00401000"), "call 0xADDR");
    assert_eq!(
        normalize_instruction("call 401000 <helper>"),
        "call 0xADDR <helper>"
    );
    assert_eq!(normalize_instruction("jmp 0x401000"), "jmp 0xADDR");
    assert_eq!(normalize_instruction("mov rax, 0x10"), "mov rax, 0x10");
}

#[test]
fn keeps_integer_immediates_and_memory_offsets_distinct() {
    assert_eq!(
        normalize_instruction("mov eax, 0x12345678"),
        "mov eax, 0x12345678"
    );
    assert_eq!(
        normalize_instruction("mov eax, 0x87654321"),
        "mov eax, 0x87654321"
    );
    assert_eq!(
        normalize_instruction("mov eax, dword ptr [rax + 0x1234]"),
        "mov eax, dword ptr [rax + 0x1234]"
    );
    assert_eq!(normalize_instruction("add rsp, 0x20"), "add rsp, 0x20");
    assert_eq!(
        normalize_instruction("mov w0, #0x12345678"),
        "mov w0, #0x12345678"
    );
}

#[test]
fn normalizes_pc_relative_and_absolute_memory_references() {
    assert_eq!(
        normalize_instruction("mov rax, [rip + 0x1234]"),
        "mov rax, [rip + 0xREL]"
    );
    assert_eq!(
        normalize_instruction("lea rax, 0x1234(%rip)"),
        "lea rax, 0xREL(%rip)"
    );
    assert_eq!(
        normalize_instruction("ldr x0, [pc, #0x10]"),
        "ldr x0, [pc, #0xREL]"
    );
    assert_eq!(
        normalize_instruction("mov eax, [0x401000]"),
        "mov eax, [0xADDR]"
    );
    assert_eq!(
        normalize_instruction("mov eax, ds:0x401000"),
        "mov eax, ds:0xADDR"
    );
}

#[test]
fn branch_immediates_are_normalized_without_touching_arm_operands() {
    assert_eq!(normalize_instruction("b 0x1234"), "b 0xADDR");
    assert_eq!(normalize_instruction("b.eq 0x1234"), "b.eq 0xADDR");
    assert_eq!(normalize_instruction("cbz x0, 0x1234"), "cbz x0, 0xADDR");
    assert_eq!(
        normalize_instruction("tbz w0, #1, 0x1234"),
        "tbz w0, #1, 0xADDR"
    );
    assert_eq!(normalize_instruction("adr x0, 0x1234"), "adr x0, 0xADDR");
    assert_eq!(normalize_instruction("call *%rax"), "call *%rax");
}

#[test]
fn immediate_values_change_the_function_hash() {
    let function = |immediate: &str| {
        format!(
            "Disassembly of section .text:\n\
             <value>:\n\
             401000: mov eax, {immediate}\n\
             401005: ret\n"
        )
    };
    let first = summarize(&function("0x12345678"));
    let second = summarize(&function("0x87654321"));
    assert_ne!(first, second, "{first}\n{second}");
}

#[test]
fn counts_trailing_basic_block_without_terminator() {
    let summary = summarize(
        "Disassembly of section .text:\n\
         <foo>:\n\
         401000: nop\n\
         401001: add eax, 1\n",
    );
    assert!(summary.contains("// fn foo insns=2 blocks=1"), "{summary}");
}

#[test]
fn arm_conditional_branches_are_not_calls_and_end_blocks() {
    let disassembly = "Disassembly of section .text:\n\
        <foo>:\n\
        1000: ble 0x1020\n\
        1004: blne 0x2000\n\
        1008: ret\n\
        <bar>:\n\
        2000: bx lr\n";
    let summary = summarize(disassembly);
    assert!(
        summary.contains("// fn foo insns=3 blocks=2 calls=bar"),
        "{summary}"
    );
    assert!(!summary.contains("ble,"), "{summary}");
}

#[test]
fn resolves_pc_relative_arm_calls_and_normalizes_relative_targets() {
    let disassembly = "Disassembly of section .text:\n\
        <callsite>:\n\
        1000: bl $+0x10\n\
        1004: blr x8\n\
        1008: ret\n\
        <callee>:\n\
        1010: ret\n";
    let summary = summarize(disassembly);
    assert!(
        summary.contains("// fn callsite insns=3 blocks=2 calls=callee,x8"),
        "{summary}"
    );
    assert_eq!(normalize_instruction("b $+0x10"), "b 0xADDR");
    assert_eq!(normalize_instruction("bl $-0x4"), "bl 0xADDR");
    assert_eq!(normalize_instruction("ldr x0, $+0x20"), "ldr x0, 0xREL");
    assert_eq!(normalize_instruction("adr x0, $+0x20"), "adr x0, 0xADDR");
    assert_eq!(normalize_instruction("ble 0x1234"), "ble 0xADDR");
    assert_eq!(normalize_instruction("bleq $+0x10"), "bleq 0xADDR");
}

#[test]
fn parses_external_objdump_raw_bytes_comments_and_offset_labels() {
    let disassembly = "Disassembly of section .text:\n\
        0000000000401000 <demo>:\n\
        \t401000:\t55                   \tpush   %rbp\n\
        \t401001:\t48 8d 05 e9 0c 00 00 \tlea    0xce9(%rip),%rax        # 402000 <data>\n\
        \t401008:\tc3                   \tret\n\
        0000000000401004 <demo+0x4>:\n\
        \t401004:\tnop\n";
    let summary = summarize(disassembly);
    assert!(summary.contains("// fn demo insns=4 blocks=2"), "{summary}");
    assert!(!summary.contains("// fn demo+0x4"), "{summary}");
}

#[test]
fn normalizes_tabs_uppercase_hex_and_indirect_call_targets() {
    let disassembly = "Disassembly of section .text:\n\
        0000000000401000 <caller>:\n\
        \t401000:\tcall\t0x402000\n\
        \t401005:\tcall qword ptr [rip + 0x10]\n\
        \t40100c:\tret\n\
        <callee>:\n\
        402000: ret\n";
    let summary = summarize(disassembly);
    assert!(
        summary.contains("calls=callee,qword ptr [rip + 0xREL]"),
        "{summary}"
    );
    assert_eq!(
        normalize_instruction("mov eax, [0X401000]"),
        "mov eax, [0xADDR]"
    );
}

#[test]
fn normalizes_riscv_targets_and_memory_operands() {
    assert_eq!(normalize_instruction("addi a0, a0, 1"), "addi a0, a0, 1");
    assert_eq!(
        normalize_instruction("addi a0, a0, 0x1"),
        "addi a0, a0, 0x1"
    );
    assert_eq!(normalize_instruction("lw a0, 16(a0)"), "lw a0, 16(a0)");
    assert_eq!(normalize_instruction("sw a1, 0x18(sp)"), "sw a1, 0x18(sp)");
    assert_eq!(normalize_instruction("jal ra, 0x10010"), "jal ra, 0xADDR");
    assert_eq!(
        normalize_instruction("beq a0, a1, 0x10010"),
        "beq a0, a1, 0xADDR"
    );
    assert_eq!(
        normalize_instruction("bne a0, zero, 0x10010"),
        "bne a0, zero, 0xADDR"
    );
    assert_eq!(normalize_instruction("jalr ra, 0(t0)"), "jalr ra, 0(t0)");
    assert_eq!(
        normalize_instruction("auipc a0, 0x12345"),
        "auipc a0, 0xADDR"
    );
}

#[test]
fn normalizes_powerpc_targets_and_memory_operands() {
    assert_eq!(normalize_instruction("addi r3, r3, 1"), "addi r3, r3, 1");
    assert_eq!(
        normalize_instruction("lwz r3, 0x10(r3)"),
        "lwz r3, 0x10(r3)"
    );
    assert_eq!(normalize_instruction("stw r3, -4(r1)"), "stw r3, -4(r1)");
    assert_eq!(normalize_instruction("b 0x10008"), "b 0xADDR");
    assert_eq!(normalize_instruction("bl 0x10008"), "bl 0xADDR");
    assert_eq!(
        normalize_instruction("bc 12, 2, 0x10008"),
        "bc 12, 2, 0xADDR"
    );
    assert_eq!(
        normalize_instruction("bcl 12, 2, 0x10008"),
        "bcl 12, 2, 0xADDR"
    );
    assert_eq!(normalize_instruction("bclr 20, 0"), "bclr 20, 0");
    assert_eq!(normalize_instruction("bcctr 20, 0"), "bcctr 20, 0");
}

#[test]
fn classifies_riscv_and_powerpc_calls_blocks_and_address_independence() {
    let riscv = "Disassembly of section .text:\n\
        <caller>:\n\
        1000: jal ra, 0x1010\n\
        1004: ret\n\
        <callee>:\n\
        1010: ret\n";
    let summary = summarize(riscv);
    assert!(
        summary.contains("// fn caller insns=2 blocks=1 calls=callee"),
        "{summary}"
    );

    let riscv_jump = "Disassembly of section .text:\n\
        <jump>:\n\
        1000: j 0x1010\n\
        1004: ret\n";
    let jump_summary = summarize(riscv_jump);
    assert!(
        jump_summary.contains("// fn jump insns=2 blocks=2"),
        "{jump_summary}"
    );

    let powerpc = "Disassembly of section .text:\n\
        <caller>:\n\
        1000: bl 0x1010\n\
        1004: blr\n\
        <callee>:\n\
        1010: blr\n";
    let summary = summarize(powerpc);
    assert!(
        summary.contains("// fn caller insns=2 blocks=1 calls=callee"),
        "{summary}"
    );

    let powerpc_branch = "Disassembly of section .text:\n\
        <jump>:\n\
        1000: b 0x1010\n\
        1004: blr\n";
    let branch_summary = summarize(powerpc_branch);
    assert!(
        branch_summary.contains("// fn jump insns=2 blocks=2"),
        "{branch_summary}"
    );

    let riscv_shifted = riscv
        .replace("1000:", "4000:")
        .replace("1004:", "4004:")
        .replace("1010:", "4010:")
        .replace("0x1010", "0x4010");
    assert_eq!(summarize(riscv), summarize(&riscv_shifted));

    let powerpc_shifted = powerpc
        .replace("1000:", "5000:")
        .replace("1004:", "5004:")
        .replace("1010:", "5010:")
        .replace("0x1010", "0x5010");
    assert_eq!(summarize(powerpc), summarize(&powerpc_shifted));
}
