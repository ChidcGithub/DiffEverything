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
    assert_eq!(normalize_instruction("mov rax, 0x10"), "mov rax, 0x10");
}
