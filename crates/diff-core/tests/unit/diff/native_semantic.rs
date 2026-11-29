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
