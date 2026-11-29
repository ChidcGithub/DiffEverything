use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

/// Build a function-level semantic summary from raw disassembly.
///
/// The embedded/external disassembler emits symbol boundaries as `<name>:`
/// labels. This pass groups instructions per function and records the symbol,
/// instruction count, basic-block count, outgoing calls and hashes of each
/// block. Addresses are stripped from block hashes so layout shifts do not
/// change them; direct calls are resolved to symbol names when the target
/// matches a function boundary.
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
        current.push(instruction, &starts);
    }
    if !current.instructions.is_empty() {
        functions.push(current);
    }

    functions.sort_by(|left, right| left.name.cmp(&right.name));
    let mut output = String::new();
    for function in functions.iter_mut().take(5_000) {
        let calls = function.calls.iter().cloned().collect::<Vec<_>>().join(",");
        let insns = function.instructions.len();
        let blocks = function.blocks.len();
        let hash = function.hash();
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

    fn push(&mut self, raw_instruction: &str, starts: &BTreeMap<u64, String>) {
        let instruction = normalize_instruction(raw_instruction);
        self.instructions.push(instruction.clone());
        self.current_block.push_str(&instruction);
        self.current_block.push('\n');
        if let Some(target) = call_target(raw_instruction) {
            let target = target
                .parse_target()
                .and_then(|address| starts.get(&address).cloned())
                .unwrap_or(target.0);
            self.calls.insert(target);
        }
        let mnemonic = raw_instruction
            .split_whitespace()
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        if is_block_end(&mnemonic) {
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

/// Split an instruction line after the address prefix. Embedded output does
/// not print raw bytes; external objdump may print tabs and byte columns.
fn split_instruction(line: &str) -> Option<(u64, &str)> {
    let (address, rest) = line.split_once(':')?;
    let address = u64::from_str_radix(address.trim(), 16).ok()?;
    let rest = rest.trim();
    if rest.is_empty() || rest.starts_with('<') {
        return None;
    }
    Some((address, rest))
}

fn call_target(instruction: &str) -> Option<RawTarget> {
    let (mnemonic, operand) = instruction.split_once(' ')?;
    let mnemonic = mnemonic.to_ascii_lowercase();
    if mnemonic != "call" && mnemonic != "callq" && !mnemonic.starts_with("bl") && mnemonic != "blr"
    {
        return None;
    }
    let operand = operand.trim();
    let token = operand
        .split([' ', ',', '\t'])
        .next()
        .unwrap_or_default()
        .trim();
    if token.is_empty() {
        return None;
    }
    // Prefer a symbolic target if the disassembler printed one.
    let symbolic = operand
        .find('<')
        .and_then(|start| operand[start + 1..].split('>').next())
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string);
    Some(RawTarget(symbolic.unwrap_or_else(|| token.to_string())))
}

struct RawTarget(String);

impl RawTarget {
    fn parse_target(&self) -> Option<u64> {
        let value = self.0.trim();
        let value = value.strip_prefix("0x").unwrap_or(value);
        u64::from_str_radix(value, 16).ok()
    }
}

fn is_block_end(mnemonic: &str) -> bool {
    mnemonic.starts_with("ret")
        || mnemonic == "iret"
        || mnemonic == "iretd"
        || mnemonic == "iretq"
        || mnemonic == "br"
        || mnemonic == "bx"
        || mnemonic == "blr"
        || mnemonic == "rti"
        || mnemonic == "jmp"
        || mnemonic == "b"
        || mnemonic.starts_with('j')
        || mnemonic.starts_with("b.")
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
    let branch_target = branch_target_index(&lower);
    let normalized = split_operands(operands)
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

fn branch_target_index(mnemonic: &str) -> Option<usize> {
    if mnemonic == "cbz" || mnemonic == "cbnz" {
        return Some(1);
    }
    if mnemonic == "tbz" || mnemonic == "tbnz" {
        return Some(2);
    }
    if mnemonic == "adr" || mnemonic == "adrp" {
        return Some(1);
    }
    (mnemonic == "call"
        || mnemonic == "callq"
        || mnemonic == "jmp"
        || mnemonic == "jmpq"
        || mnemonic.starts_with('j')
        || mnemonic.starts_with("loop")
        || mnemonic == "b"
        || mnemonic == "bl"
        || mnemonic == "blx"
        || mnemonic.starts_with("b."))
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
    if is_address_token(token) {
        return format!("0xADDR{}", &operand[token_end..]);
    }
    normalize_operand(operand)
}

fn normalize_operand(operand: &str) -> String {
    let operand = operand.trim();
    if operand.is_empty() {
        return String::new();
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
        })
}

fn is_address_token(token: &str) -> bool {
    let token = token.trim();
    if let Some(hex) = token.strip_prefix("0x") {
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
            && bytes.get(index + 1) == Some(&b'x')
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
