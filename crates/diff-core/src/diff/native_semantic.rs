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

fn normalize_instruction(instruction: &str) -> String {
    let mut output = String::with_capacity(instruction.len());
    let bytes = instruction.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'0' && bytes.get(index + 1) == Some(&b'x') && index + 6 <= bytes.len() {
            let digits = bytes[index + 2..]
                .iter()
                .take_while(|byte| byte.is_ascii_hexdigit())
                .count();
            if digits >= 4 {
                output.push_str("0xADDR");
                index += 2 + digits;
                continue;
            }
        }
        let character = instruction[index..].chars().next().unwrap_or('\u{fffd}');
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
