use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

const ARM_CONDITION_CODES: [&str; 14] = [
    "eq", "ne", "hs", "lo", "mi", "pl", "vs", "vc", "hi", "ls", "ge", "lt", "gt", "le",
];

/// Build a function-level semantic summary from raw disassembly.
///
/// The embedded/external disassembler emits symbol boundaries as `<name>:`
/// labels. This pass groups instructions per function and records the symbol,
/// instruction count, basic-block count, outgoing calls and hashes of each
/// block. Addresses are stripped from block hashes so layout shifts do not
/// change them; direct calls are resolved to symbol names when the target
/// matches a function boundary. Embedded ARM/AArch64 branches print
/// PC-relative offsets (`$+0x...`/`$-0x...`), which are resolved using the
/// instruction address before symbol lookup; embedded RISC-V and PowerPC
/// branches print absolute targets, which are normalized to `0xADDR` before
/// block hashing and resolved directly against function starts.
pub fn summarize(disassembly: &str) -> String {
    let starts = function_starts(disassembly);
    let mut functions: Vec<FunctionSummary> = Vec::new();
    let mut current = FunctionSummary::new("section:unknown".to_string());
    let mut section = "unknown".to_string();

    for raw_line in disassembly.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix("Disassembly of section ") {
            if !current.instructions.is_empty() {
                functions.push(current);
                current = FunctionSummary::new("section:unknown".to_string());
            }
            section = rest.trim_end_matches(':').to_string();
            continue;
        }
        if let Some(name) = label_name(line) {
            // External objdump prints `<foo+0x12>:` labels for local targets
            // inside a function. They resolve calls to offset symbols, but
            // must not start a new function.
            if is_offset_label(&name) {
                continue;
            }
            if !current.instructions.is_empty() {
                functions.push(current);
            }
            current = FunctionSummary::new(name);
            continue;
        }
        let Some((address, instruction)) = split_instruction(line) else {
            continue;
        };
        if current.name.starts_with("section:unknown") {
            current.name = format!("section:{section}");
        }
        current.start.get_or_insert(address);
        current.push(address, instruction, &starts);
    }
    if !current.instructions.is_empty() {
        functions.push(current);
    }

    functions.sort_by(|left, right| left.name.cmp(&right.name));
    let mut output = String::new();
    for function in functions.iter_mut().take(5_000) {
        let calls = function.calls.iter().cloned().collect::<Vec<_>>().join(",");
        let insns = function.instructions.len();
        let hash = function.hash();
        let blocks = function.blocks.len();
        let _ = writeln!(
            output,
            "// fn {} insns={} blocks={} calls={} hash={}",
            function.name, insns, blocks, calls, hash
        );
    }
    if functions.len() > 5_000 {
        let _ = writeln!(
            output,
            "// ... {} more functions omitted",
            functions.len() - 5_000
        );
    }
    output
}

struct FunctionSummary {
    name: String,
    start: Option<u64>,
    instructions: Vec<String>,
    blocks: Vec<String>,
    calls: BTreeSet<String>,
    current_block: String,
}

impl FunctionSummary {
    fn new(name: String) -> Self {
        Self {
            name,
            start: None,
            instructions: Vec::new(),
            blocks: Vec::new(),
            calls: BTreeSet::new(),
            current_block: String::new(),
        }
    }

    fn push(&mut self, address: u64, raw_instruction: &str, starts: &BTreeMap<u64, String>) {
        let instruction = normalize_instruction(raw_instruction);
        self.instructions.push(instruction.clone());
        self.current_block.push_str(&instruction);
        self.current_block.push('\n');
        if let Some(target) = call_target(raw_instruction) {
            self.calls.insert(target.resolve(address, starts));
        }
        let mnemonic = raw_instruction
            .split_whitespace()
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        if is_block_end_instruction(raw_instruction, &mnemonic) {
            self.finish_block();
        }
    }

    fn finish_block(&mut self) {
        if self.current_block.is_empty() {
            return;
        }
        self.blocks
            .push(hex_digest(&Sha256::digest(self.current_block.as_bytes())));
        self.current_block.clear();
    }

    fn hash(&mut self) -> String {
        self.finish_block();
        let mut hasher = Sha256::new();
        for block in &self.blocks {
            hasher.update(block.as_bytes());
            hasher.update(b"\n");
        }
        hex_digest(&hasher.finalize())
    }
}

fn function_starts(disassembly: &str) -> BTreeMap<u64, String> {
    let mut starts = BTreeMap::new();
    let mut pending: Option<String> = None;
    for raw_line in disassembly.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with("Disassembly of section ") {
            pending = None;
            continue;
        }
        if let Some(name) = label_name(line) {
            pending = Some(name);
            continue;
        }
        if let Some((address, _)) = split_instruction(line)
            && let Some(name) = pending.take()
        {
            starts.entry(address).or_insert(name);
        }
    }
    starts
}

/// Match embedded `<name>:` labels and external `401000 <name>:` labels.
fn label_name(line: &str) -> Option<String> {
    if !line.ends_with(">:") {
        return None;
    }
    let start = line.find('<')?;
    let prefix = line[..start].trim();
    if !prefix.is_empty()
        && !prefix
            .chars()
            .all(|character| character.is_ascii_hexdigit())
    {
        return None;
    }
    let name = line[start + 1..line.len() - 2].trim();
    (!name.is_empty()).then(|| name.to_string())
}

fn is_offset_label(name: &str) -> bool {
    for separator in ['+', '-'] {
        if let Some((_, offset)) = name.rsplit_once(separator)
            && let Some(hex) = offset
                .strip_prefix("0x")
                .or_else(|| offset.strip_prefix("0X"))
            && !hex.is_empty()
            && hex.chars().all(|character| character.is_ascii_hexdigit())
        {
            return true;
        }
    }
    false
}

/// Split an instruction line after the address prefix. Embedded output does
/// not print raw bytes; external objdump may print tabs, byte columns and
/// resolved-address comments.
fn split_instruction(line: &str) -> Option<(u64, &str)> {
    let (address, rest) = line.split_once(':')?;
    let address = address.trim();
    let address = address
        .strip_prefix("0x")
        .or_else(|| address.strip_prefix("0X"))
        .unwrap_or(address);
    if address.is_empty()
        || !address
            .chars()
            .all(|character| character.is_ascii_hexdigit())
    {
        return None;
    }
    let address = u64::from_str_radix(address, 16).ok()?;
    let mut rest = rest.trim_start();
    if rest.is_empty() || rest.starts_with('<') {
        return None;
    }
    while !rest.is_empty() {
        let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        let token = &rest[..end];
        if !is_raw_byte_token(token) && token != "..." {
            break;
        }
        rest = rest[end..].trim_start();
    }
    let rest = strip_objdump_comment(rest);
    if rest.is_empty() || rest.starts_with('<') {
        return None;
    }
    Some((address, rest))
}

fn is_raw_byte_token(token: &str) -> bool {
    token.len() == 2 && token.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn strip_objdump_comment(rest: &str) -> &str {
    let bytes = rest.as_bytes();
    for (index, byte) in bytes.iter().enumerate() {
        if *byte == b'#'
            && index > 0
            && bytes[index - 1].is_ascii_whitespace()
            && bytes
                .get(index + 1)
                .is_some_and(|next| next.is_ascii_whitespace())
        {
            return rest[..index].trim_end();
        }
    }
    rest
}

enum CallTarget {
    Direct {
        token: String,
        symbolic: Option<String>,
    },
    Indirect(String),
}

impl CallTarget {
    fn resolve(self, address: u64, starts: &BTreeMap<u64, String>) -> String {
        match self {
            Self::Indirect(normalized) => normalized,
            Self::Direct { token, symbolic } => {
                if let Some(symbolic) = symbolic {
                    return symbolic;
                }
                if let Some(target) = resolve_target_address(&token, address)
                    && let Some(name) = starts.get(&target)
                {
                    return name.clone();
                }
                token
            }
        }
    }
}

fn call_target(instruction: &str) -> Option<CallTarget> {
    let split = instruction.find(char::is_whitespace)?;
    let mnemonic = instruction[..split].to_ascii_lowercase();
    let operand = instruction[split..].trim();
    if operand.is_empty() {
        return None;
    }
    let parts = split_operands(operand);
    if mnemonic == "jal" {
        let target_operand = if parts.len() >= 2 && is_riscv_link_register(parts[0]) {
            parts[1]
        } else if parts.len() == 1 {
            parts[0]
        } else {
            return None;
        };
        let token = target_operand
            .split_whitespace()
            .next()
            .unwrap_or_default()
            .trim();
        if token.is_empty() {
            return None;
        }
        return Some(CallTarget::Direct {
            token: token.to_string(),
            symbolic: symbolic_target(operand),
        });
    }
    if mnemonic == "jalr" {
        if parts.len() >= 2 && is_riscv_link_register(parts[0]) {
            return Some(CallTarget::Indirect(normalize_operand(parts[1])));
        }
        return None;
    }
    if matches!(mnemonic.as_str(), "bcl" | "bcla") {
        let target_operand = parts.get(2)?;
        let token = target_operand
            .split_whitespace()
            .next()
            .unwrap_or_default()
            .trim();
        if token.is_empty() {
            return None;
        }
        return Some(CallTarget::Direct {
            token: token.to_string(),
            symbolic: symbolic_target(operand),
        });
    }
    if !is_call_mnemonic(&mnemonic) {
        return None;
    }
    let token = operand.split_whitespace().next().unwrap_or_default().trim();
    if token.is_empty() {
        return None;
    }
    // Prefer a symbolic target if the disassembler printed one.
    let symbolic = symbolic_target(operand);
    if symbolic.is_some() {
        return Some(CallTarget::Direct {
            token: token.to_string(),
            symbolic,
        });
    }
    if is_indirect_operand(operand, token) {
        return Some(CallTarget::Indirect(normalize_operand(operand)));
    }
    Some(CallTarget::Direct {
        token: token.to_string(),
        symbolic: None,
    })
}

fn symbolic_target(operand: &str) -> Option<String> {
    operand
        .find('<')
        .and_then(|start| operand[start + 1..].split('>').next())
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
}

fn is_riscv_link_register(register: &str) -> bool {
    matches!(
        register.trim().to_ascii_lowercase().as_str(),
        "ra" | "x1" | "t0" | "x5"
    )
}

fn is_riscv_jal_call(instruction: &str) -> bool {
    let Some(split) = instruction.find(char::is_whitespace) else {
        return false;
    };
    let operand = instruction[split..].trim();
    if operand.is_empty() {
        return false;
    }
    let parts = split_operands(operand);
    if parts.len() == 1 {
        return true;
    }
    parts.len() >= 2 && is_riscv_link_register(parts[0])
}

fn is_riscv_jalr_call(instruction: &str) -> bool {
    let Some(split) = instruction.find(char::is_whitespace) else {
        return false;
    };
    let operand = instruction[split..].trim();
    if operand.is_empty() {
        return false;
    }
    let parts = split_operands(operand);
    parts.len() >= 2 && is_riscv_link_register(parts[0])
}

fn is_indirect_operand(operand: &str, token: &str) -> bool {
    token.starts_with('*')
        || token.starts_with('%')
        || operand.contains('[')
        || operand.contains('(')
        || has_memory_register(token)
}

fn resolve_target_address(token: &str, instruction_address: u64) -> Option<u64> {
    let token = token.trim().trim_end_matches(',');
    if let Some(offset) = parse_relative_offset(token) {
        return Some(instruction_address.wrapping_add(offset as u64));
    }
    parse_hex_address(token)
}

fn parse_relative_offset(token: &str) -> Option<i64> {
    let (negative, rest) = if let Some(rest) = token.strip_prefix("$+") {
        (false, rest)
    } else {
        (true, token.strip_prefix("$-")?)
    };
    let digits = rest
        .strip_prefix("0x")
        .or_else(|| rest.strip_prefix("0X"))
        .unwrap_or(rest);
    if digits.is_empty()
        || !digits
            .chars()
            .all(|character| character.is_ascii_hexdigit())
    {
        return None;
    }
    let magnitude = i64::try_from(u64::from_str_radix(digits, 16).ok()?).ok()?;
    Some(if negative { -magnitude } else { magnitude })
}

fn parse_hex_address(token: &str) -> Option<u64> {
    let token = token.trim();
    let digits = token
        .strip_prefix("0x")
        .or_else(|| token.strip_prefix("0X"))
        .unwrap_or(token);
    if digits.is_empty()
        || !digits
            .chars()
            .all(|character| character.is_ascii_hexdigit())
    {
        return None;
    }
    u64::from_str_radix(digits, 16).ok()
}

fn is_arm_condition(suffix: &str) -> bool {
    ARM_CONDITION_CODES.contains(&suffix)
}

fn is_call_mnemonic(mnemonic: &str) -> bool {
    matches!(
        mnemonic,
        "call"
            | "callq"
            | "calll"
            | "callw"
            | "lcall"
            | "lcallq"
            | "lcalll"
            | "bl"
            | "blx"
            | "blr"
            | "bla"
            | "bcl"
            | "bcla"
            | "blraa"
            | "blrab"
            | "blraaz"
            | "blrabz"
    ) || mnemonic.strip_prefix("blx").is_some_and(is_arm_condition)
        || mnemonic.strip_prefix("bl").is_some_and(is_arm_condition)
}

fn is_conditional_branch(mnemonic: &str) -> bool {
    if matches!(
        mnemonic,
        "b" | "ba"
            | "bx"
            | "bxj"
            | "br"
            | "blr"
            | "bc"
            | "bca"
            | "bclr"
            | "bcctr"
            | "bctr"
            | "beq"
            | "bne"
            | "blt"
            | "bge"
            | "bltu"
            | "bgeu"
            | "beqz"
            | "bnez"
            | "blez"
            | "bgez"
            | "bltz"
            | "bgtz"
            | "bgt"
            | "ble"
            | "bgtu"
            | "bleu"
    ) {
        return true;
    }
    mnemonic.strip_prefix('b').is_some_and(is_arm_condition)
        || mnemonic.strip_prefix("bx").is_some_and(is_arm_condition)
        || mnemonic.strip_prefix("bxj").is_some_and(is_arm_condition)
        || mnemonic.starts_with("b.")
        || mnemonic.starts_with("bc.")
}

fn is_block_end_instruction(raw_instruction: &str, mnemonic: &str) -> bool {
    if mnemonic == "jal" {
        return !is_riscv_jal_call(raw_instruction);
    }
    if mnemonic == "jalr" {
        return !is_riscv_jalr_call(raw_instruction);
    }
    if matches!(
        mnemonic,
        "bcl" | "bcla" | "bctrl" | "bcctrl" | "blrl" | "bclrl"
    ) {
        return false;
    }
    is_block_end(mnemonic)
}

fn is_block_end(mnemonic: &str) -> bool {
    mnemonic.starts_with("ret")
        || mnemonic.starts_with("iret")
        || matches!(
            mnemonic,
            "eret"
                | "eretaa"
                | "eretab"
                | "rfe"
                | "rti"
                | "hlt"
                | "ud2"
                | "int3"
                | "brk"
                | "mret"
                | "sret"
                | "uret"
                | "ecall"
                | "ebreak"
                | "wfi"
                | "rfi"
                | "sc"
                | "trap"
                | "tw"
                | "twi"
        )
        || is_conditional_branch(mnemonic)
        || mnemonic == "jmp"
        || mnemonic.starts_with('j')
        || mnemonic.starts_with("cb")
        || mnemonic.starts_with("tb")
}

/// Normalize layout-dependent addresses without erasing real integer
/// immediates. Only direct control-flow targets, PC-relative references and
/// absolute memory addresses are replaced; `mov eax, 0x12345678` and
/// `[rax + 0x10]` keep their values.
pub(crate) fn normalize_instruction(instruction: &str) -> String {
    let instruction = instruction.trim();
    if instruction.is_empty() {
        return String::new();
    }
    let Some(split) = instruction.find(char::is_whitespace) else {
        return instruction.to_string();
    };
    let (mnemonic, operands) = instruction.split_at(split);
    let operands = operands.trim_start();
    if operands.is_empty() {
        return mnemonic.to_string();
    }
    let lower = mnemonic.to_ascii_lowercase();
    let operands = split_operands(operands);
    let operand_count = operands.len();
    let branch_target = branch_target_index(&lower, operand_count);
    let normalized = operands
        .into_iter()
        .enumerate()
        .map(|(index, operand)| {
            if branch_target == Some(index) {
                normalize_branch_target(operand)
            } else {
                normalize_operand(operand)
            }
        })
        .collect::<Vec<_>>()
        .join(", ");
    format!("{mnemonic} {normalized}")
}

fn branch_target_index(mnemonic: &str, operand_count: usize) -> Option<usize> {
    if mnemonic == "cbz" || mnemonic == "cbnz" {
        return Some(1);
    }
    if mnemonic == "tbz" || mnemonic == "tbnz" {
        return Some(2);
    }
    if matches!(mnemonic, "adr" | "adrp" | "auipc") {
        return Some(1);
    }
    if matches!(mnemonic, "bcl" | "bcla" | "bc" | "bca") {
        return if operand_count >= 3 { Some(2) } else { Some(0) };
    }
    if matches!(mnemonic, "beq" | "bne" | "blt" | "bge" | "bltu" | "bgeu") && operand_count >= 3 {
        return Some(2);
    }
    if matches!(mnemonic, "bgt" | "ble") && operand_count == 2 {
        return Some(1);
    }
    if matches!(
        mnemonic,
        "beqz" | "bnez" | "blez" | "bgez" | "bltz" | "bgtz" | "bgtu" | "bleu"
    ) {
        return Some(1);
    }
    if mnemonic == "jal" {
        return Some(if operand_count >= 2 { 1 } else { 0 });
    }
    if mnemonic == "jalr" {
        return None;
    }
    if matches!(
        mnemonic,
        "bclr" | "bclrl" | "bcctr" | "bcctrl" | "bctr" | "blr" | "blrl" | "bctrl"
    ) {
        return None;
    }
    if mnemonic == "tail" {
        return Some(0);
    }
    (is_call_mnemonic(mnemonic)
        || mnemonic == "jmp"
        || mnemonic == "jmpq"
        || mnemonic.starts_with('j')
        || mnemonic.starts_with("loop")
        || is_conditional_branch(mnemonic))
    .then_some(0)
}

fn split_operands(operands: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut depth = 0usize;
    for (index, character) in operands.char_indices() {
        match character {
            '(' | '[' | '<' => depth += 1,
            ')' | ']' | '>' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                parts.push(operands[start..index].trim());
                start = index + 1;
            }
            _ => {}
        }
    }
    parts.push(operands[start..].trim());
    parts
}

fn normalize_branch_target(operand: &str) -> String {
    let operand = operand.trim();
    if operand.starts_with('*') || operand.starts_with('%') {
        return normalize_operand(operand);
    }
    let token_end = operand.find(char::is_whitespace).unwrap_or(operand.len());
    let token = &operand[..token_end];
    if parse_relative_offset(token).is_some() || is_address_token(token) {
        return format!("0xADDR{}", &operand[token_end..]);
    }
    normalize_operand(operand)
}

fn normalize_operand(operand: &str) -> String {
    let operand = operand.trim();
    if operand.is_empty() {
        return String::new();
    }
    if parse_relative_offset(operand).is_some() {
        return "0xREL".to_string();
    }
    if let Some(normalized) = normalize_bracketed(operand) {
        return normalized;
    }
    if let Some(normalized) = normalize_parenthesized(operand) {
        return normalized;
    }
    if let Some(rest) = operand.strip_prefix('*') {
        let rest = rest.trim();
        if is_address_token(rest) {
            return "*0xADDR".to_string();
        }
    }
    if let Some((prefix, rest)) = operand.split_once(':')
        && prefix
            .chars()
            .all(|character| character.is_ascii_alphabetic())
        && is_address_token(rest)
    {
        return format!("{prefix}:0xADDR");
    }
    operand.to_string()
}

fn normalize_bracketed(operand: &str) -> Option<String> {
    if !operand.contains('[') {
        return None;
    }
    let mut output = String::with_capacity(operand.len());
    let mut rest = operand;
    while let Some(start) = rest.find('[') {
        let (before, after) = rest.split_at(start);
        output.push_str(before);
        let end = after.find(']')?;
        output.push('[');
        output.push_str(&normalize_memory_text(&after[1..end]));
        output.push(']');
        rest = &after[end + 1..];
    }
    output.push_str(rest);
    Some(output)
}

fn normalize_parenthesized(operand: &str) -> Option<String> {
    if !operand.contains('(') || !operand.contains(')') {
        return None;
    }
    let mut inner = String::new();
    let mut rest = operand;
    let mut saw_group = false;
    while let Some(start) = rest.find('(') {
        let after = &rest[start + 1..];
        let end = after.find(')')?;
        inner.push_str(&after[..end]);
        inner.push(' ');
        rest = &after[end + 1..];
        saw_group = true;
    }
    if !saw_group {
        return None;
    }
    let lower = inner.to_ascii_lowercase();
    if is_pc_relative(&lower) {
        Some(replace_hex_numbers(operand, "0xREL"))
    } else if !has_memory_register(&lower) {
        Some(replace_hex_numbers(operand, "0xADDR"))
    } else {
        Some(operand.to_string())
    }
}

fn normalize_memory_text(text: &str) -> String {
    let lower = text.to_ascii_lowercase();
    if is_pc_relative(&lower) {
        replace_hex_numbers(text, "0xREL")
    } else if !has_memory_register(&lower) {
        replace_hex_numbers(text, "0xADDR")
    } else {
        text.to_string()
    }
}

fn is_pc_relative(text: &str) -> bool {
    text.split(|character: char| !character.is_ascii_alphanumeric())
        .any(|token| matches!(token, "rip" | "eip" | "pc"))
}

fn has_memory_register(text: &str) -> bool {
    text.split(|character: char| !character.is_ascii_alphanumeric())
        .filter(|token| !token.is_empty())
        .any(|token| {
            matches!(
                token,
                "rax"
                    | "rbx"
                    | "rcx"
                    | "rdx"
                    | "rsi"
                    | "rdi"
                    | "rbp"
                    | "rsp"
                    | "eax"
                    | "ebx"
                    | "ecx"
                    | "edx"
                    | "esi"
                    | "edi"
                    | "ebp"
                    | "esp"
                    | "ax"
                    | "bx"
                    | "cx"
                    | "dx"
                    | "si"
                    | "di"
                    | "bp"
                    | "sp"
                    | "rip"
                    | "eip"
                    | "ip"
                    | "pc"
                    | "lr"
                    | "fp"
                    | "sl"
                    | "zero"
                    | "ra"
                    | "gp"
                    | "tp"
            ) || token.strip_prefix('r').is_some_and(|rest| {
                let rest = rest
                    .strip_suffix('d')
                    .or_else(|| rest.strip_suffix('w'))
                    .or_else(|| rest.strip_suffix('b'))
                    .unwrap_or(rest);
                !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit())
            }) || token
                .strip_prefix('x')
                .is_some_and(|rest| !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit()))
                || token.strip_prefix('w').is_some_and(|rest| {
                    !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit())
                })
                || token.strip_prefix('v').is_some_and(|rest| {
                    !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit())
                })
                || is_numbered_register(token, 'a', 7)
                || is_numbered_register(token, 's', 11)
                || is_numbered_register(token, 't', 6)
        })
}

fn is_numbered_register(token: &str, prefix: char, max: u32) -> bool {
    token
        .strip_prefix(prefix)
        .filter(|rest| !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit()))
        .and_then(|rest| rest.parse::<u32>().ok())
        .is_some_and(|index| index <= max)
}

fn is_address_token(token: &str) -> bool {
    let token = token.trim();
    if let Some(hex) = token
        .strip_prefix("0x")
        .or_else(|| token.strip_prefix("0X"))
    {
        return !hex.is_empty() && hex.chars().all(|character| character.is_ascii_hexdigit());
    }
    !token.is_empty()
        && token.chars().any(|character| character.is_ascii_digit())
        && token.chars().all(|character| character.is_ascii_hexdigit())
}

fn replace_hex_numbers(text: &str, replacement: &str) -> String {
    let bytes = text.as_bytes();
    let mut output = String::with_capacity(text.len());
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] == b'0'
            && matches!(bytes.get(index + 1), Some(b'x' | b'X'))
            && (index == 0
                || !(bytes[index - 1].is_ascii_alphanumeric() || bytes[index - 1] == b'_'))
        {
            let digits = bytes[index + 2..]
                .iter()
                .take_while(|byte| byte.is_ascii_hexdigit())
                .count();
            if digits > 0 {
                output.push_str(replacement);
                index += 2 + digits;
                continue;
            }
        }
        let character = text[index..].chars().next().unwrap_or('\u{fffd}');
        output.push(character);
        index += character.len_utf8();
    }
    output
}

fn hex_digest(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut output = String::with_capacity(16);
    for byte in &digest[..8] {
        let _ = write!(output, "{byte:02x}");
    }
    output
}

#[cfg(test)]
#[path = "../../tests/unit/diff/native_semantic.rs"]
mod tests;
