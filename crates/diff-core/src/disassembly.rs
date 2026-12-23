use crate::diff::native_semantic;
use crate::diff::text;
use crate::model::DecompilationDiff;
use crate::panic_guard::catch_silent;
use object::{Object, ObjectSection, ObjectSymbol, SymbolKind};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use yaxpeax_arch::{DecodeError as _, Decoder, ReadError, Reader};
use zip::ZipArchive;

mod powerpc;
mod riscv;

const DEFAULT_MAX_LINES: usize = 20_000;
const MAX_SECTION_INSTRUCTIONS: usize = 250_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum DecodeStep {
    Instruction { len: usize, text: String },
    Unknown { len: usize },
    Truncated,
}

#[derive(Debug, Clone)]
pub struct DisassemblyOptions {
    /// Optional external objdump override. When absent, the embedded pure-Rust
    /// decoders are used.
    pub tool: Option<PathBuf>,
    pub context: usize,
    pub max_hunks: usize,
    pub max_lines: usize,
}

impl DisassemblyOptions {
    pub fn new(tool: impl Into<Option<PathBuf>>, context: usize, max_hunks: usize) -> Self {
        Self {
            tool: tool.into(),
            context,
            max_hunks,
            max_lines: DEFAULT_MAX_LINES,
        }
    }
}

/// Compare decompiled assembly for two files.
pub fn compare_paths(
    left: &Path,
    right: &Path,
    options: &DisassemblyOptions,
) -> Result<DecompilationDiff, String> {
    match catch_silent(|| compare_paths_inner(left, right, options)) {
        Ok(result) => result,
        Err(()) => Err("native disassembly panicked; comparison degraded".to_string()),
    }
}

fn compare_paths_inner(
    left: &Path,
    right: &Path,
    options: &DisassemblyOptions,
) -> Result<DecompilationDiff, String> {
    let left_output = if let Some(tool) = &options.tool {
        disassemble_external(tool, left)?
    } else {
        disassemble_file(left)?
    };
    let right_output = if let Some(tool) = &options.tool {
        disassemble_external(tool, right)?
    } else {
        disassemble_file(right)?
    };
    build_diff(left_output, right_output, options)
}

/// Compare decompiled assembly for two in-memory files (archive entries).
pub fn compare_bytes(
    left: &[u8],
    right: &[u8],
    options: &DisassemblyOptions,
) -> Result<DecompilationDiff, String> {
    match catch_silent(|| compare_bytes_inner(left, right, options)) {
        Ok(result) => result,
        Err(()) => Err("native disassembly panicked; comparison degraded".to_string()),
    }
}

fn compare_bytes_inner(
    left: &[u8],
    right: &[u8],
    options: &DisassemblyOptions,
) -> Result<DecompilationDiff, String> {
    if options.tool.is_some() {
        let directory = tempfile::tempdir().map_err(|error| error.to_string())?;
        let left_path = directory.path().join("left.bin");
        let right_path = directory.path().join("right.bin");
        std::fs::write(&left_path, left).map_err(|error| error.to_string())?;
        std::fs::write(&right_path, right).map_err(|error| error.to_string())?;
        return compare_paths_inner(&left_path, &right_path, options);
    }
    let left_output = disassemble_bytes(left)?;
    let right_output = disassemble_bytes(right)?;
    build_diff(left_output, right_output, options)
}

fn build_diff(
    left_output: String,
    right_output: String,
    options: &DisassemblyOptions,
) -> Result<DecompilationDiff, String> {
    let (mut left_text, left_truncated, left_lines) =
        normalize_output(left_output.as_bytes(), options.max_lines);
    let (mut right_text, right_truncated, right_lines) =
        normalize_output(right_output.as_bytes(), options.max_lines);
    let left_semantics = native_semantic::summarize(&left_output);
    let right_semantics = native_semantic::summarize(&right_output);
    if !left_semantics.is_empty() {
        left_text.push_str("\n// native function semantics (symbol/block/call hash)\n");
        left_text.push_str(&left_semantics);
    }
    if !right_semantics.is_empty() {
        right_text.push_str("\n// native function semantics (symbol/block/call hash)\n");
        right_text.push_str(&right_semantics);
    }
    let mut diff = text::compare_text(&left_text, &right_text, options.context, options.max_hunks);
    diff.format = "disassembly".to_string();
    diff.encoding_left = "utf-8".to_string();
    diff.encoding_right = "utf-8".to_string();
    diff.truncated |= left_truncated || right_truncated;
    Ok(DecompilationDiff {
        tool: options
            .tool
            .as_ref()
            .and_then(|path| path.file_name())
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "embedded".to_string()),
        left_lines,
        right_lines,
        truncated: left_truncated || right_truncated,
        text: diff,
    })
}

fn disassemble_file(path: &Path) -> Result<String, String> {
    let bytes = std::fs::read(path)
        .map_err(|error| format!("failed to read {}: {error}", path.display()))?;
    disassemble_bytes(&bytes)
}

fn disassemble_external(tool: &Path, path: &Path) -> Result<String, String> {
    let output = Command::new(tool)
        .arg("-d")
        .arg("--demangle")
        .arg("--no-show-raw-insn")
        .arg(path)
        .output()
        .map_err(|error| format!("failed to run {}: {error}", tool.display()))?;
    if !output.status.success() {
        let detail = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "{} failed for {}: {}",
            tool.display(),
            path.display(),
            detail.trim()
        ));
    }
    if output.stdout.is_empty() {
        return Err(format!(
            "{} produced no disassembly for {}",
            tool.display(),
            path.display()
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ArmMode {
    Arm,
    Thumb,
    Data,
}

fn arm_mapping_symbol_mode(name: &str) -> Option<ArmMode> {
    let prefix = match name.split_once('.') {
        Some((prefix, _)) => prefix,
        None => name,
    };
    match prefix {
        "$a" => Some(ArmMode::Arm),
        "$t" => Some(ArmMode::Thumb),
        "$d" => Some(ArmMode::Data),
        _ => None,
    }
}

/// Bounded byte reader for embedded decoders. For big-endian ARM/AArch64
/// instruction streams it byte-swaps fixed-size words (or 16-bit Thumb
/// parcels) while feeding yaxpeax decoders, which expect little-endian input.
struct EndianReader<'a> {
    data: &'a [u8],
    pos: usize,
    mark: usize,
    swap: bool,
    unit: usize,
}

impl<'a> EndianReader<'a> {
    fn new(data: &'a [u8], little_endian: bool, unit: usize) -> Self {
        Self {
            data,
            pos: 0,
            mark: 0,
            swap: !little_endian,
            unit: unit.max(1),
        }
    }

    fn read_next(&mut self) -> Result<u8, ReadError> {
        let byte = self
            .data
            .get(self.pos)
            .copied()
            .ok_or(ReadError::ExhaustedInput)?;
        self.pos = self.pos.saturating_add(1);
        Ok(byte)
    }

    fn read_next_n(&mut self, buf: &mut [u8]) -> Result<(), ReadError> {
        let end = self
            .pos
            .checked_add(buf.len())
            .ok_or(ReadError::ExhaustedInput)?;
        let slice = self
            .data
            .get(self.pos..end)
            .ok_or(ReadError::ExhaustedInput)?;
        if self.swap {
            let mut index = 0usize;
            while index < slice.len() {
                let chunk_len = self.unit.min(slice.len().saturating_sub(index));
                if chunk_len == 0 {
                    break;
                }
                let chunk_end = index
                    .checked_add(chunk_len)
                    .ok_or(ReadError::ExhaustedInput)?;
                let chunk = slice
                    .get(index..chunk_end)
                    .ok_or(ReadError::ExhaustedInput)?;
                for (offset, byte) in chunk.iter().rev().enumerate() {
                    let target_index =
                        index.checked_add(offset).ok_or(ReadError::ExhaustedInput)?;
                    let target = buf.get_mut(target_index).ok_or(ReadError::ExhaustedInput)?;
                    *target = *byte;
                }
                index = chunk_end;
            }
        } else {
            buf.copy_from_slice(slice);
        }
        self.pos = end;
        Ok(())
    }

    fn mark_offset(&mut self) {
        self.mark = self.pos;
    }

    fn relative_offset(&mut self) -> u64 {
        self.pos.saturating_sub(self.mark) as u64
    }

    fn absolute_offset(&mut self) -> u64 {
        self.pos as u64
    }
}

macro_rules! impl_endian_reader {
    ($address:ty) => {
        impl Reader<$address, u8> for EndianReader<'_> {
            fn next(&mut self) -> Result<u8, ReadError> {
                self.read_next()
            }

            fn next_n(&mut self, buf: &mut [u8]) -> Result<(), ReadError> {
                self.read_next_n(buf)
            }

            fn mark(&mut self) {
                self.mark_offset();
            }

            fn offset(&mut self) -> $address {
                self.relative_offset() as $address
            }

            fn total_offset(&mut self) -> $address {
                self.absolute_offset() as $address
            }
        }
    };
}

impl_endian_reader!(u32);
impl_endian_reader!(u64);

fn emit_unknown_endian(output: &mut String, address: u64, bytes: &[u8], little_endian: bool) {
    match bytes {
        [low, high] => {
            let value = if little_endian {
                u16::from_le_bytes([*low, *high])
            } else {
                u16::from_be_bytes([*low, *high])
            };
            let _ = writeln!(output, "{address:x}: .hword 0x{value:04x}");
        }
        [a, b, c, d] => {
            let value = if little_endian {
                u32::from_le_bytes([*a, *b, *c, *d])
            } else {
                u32::from_be_bytes([*a, *b, *c, *d])
            };
            let _ = writeln!(output, "{address:x}: .word 0x{value:08x}");
        }
        _ => {
            for (index, byte) in bytes.iter().enumerate() {
                let _ = writeln!(
                    output,
                    "{:x}: .byte 0x{byte:02x}",
                    address.saturating_add(index as u64)
                );
            }
        }
    }
}

/// Emit a section using one of the bounded in-tree decoders. Every decode
/// step is panic-isolated; invalid or truncated encodings become raw data.
fn decode_custom_section(
    data: &[u8],
    address: u64,
    symbols: &BTreeMap<u64, String>,
    output: &mut String,
    little_endian: bool,
    fallback_len: impl Fn(&[u8]) -> usize,
    decode: impl Fn(&[u8], u64) -> DecodeStep,
) {
    let mut offset = 0usize;
    let mut instruction_count = 0usize;
    while offset < data.len() {
        if instruction_count >= MAX_SECTION_INSTRUCTIONS {
            let _ = writeln!(output, "// ... decoded instruction limit reached");
            break;
        }
        let address = address.saturating_add(offset as u64);
        if let Some(name) = symbols.get(&address) {
            let _ = writeln!(output, "<{name}>:");
        }
        let slice = &data[offset..];
        let decoded = catch_embedded_decode_panic(|| decode(slice, address));
        match decoded {
            Some(DecodeStep::Instruction { len, text }) if len > 0 && len <= slice.len() => {
                let _ = writeln!(output, "{address:x}: {text}");
                offset += len;
            }
            Some(DecodeStep::Unknown { len }) if len > 0 => {
                let skip = len.min(slice.len());
                emit_unknown_endian(output, address, &slice[..skip], little_endian);
                offset += skip;
            }
            Some(DecodeStep::Truncated) => break,
            Some(DecodeStep::Instruction { .. }) | Some(DecodeStep::Unknown { .. }) | None => {
                let skip = fallback_len(slice).max(1).min(slice.len());
                emit_unknown_endian(output, address, &slice[..skip], little_endian);
                offset += skip;
            }
        }
        instruction_count = instruction_count.saturating_add(1);
    }
}

/// Run an embedded decoder/display operation without letting a decoder panic
/// abort the whole comparison. Some third-party instruction decoders panic on
/// nonconforming encodings; those bytes are emitted as raw data instead.
fn catch_embedded_decode_panic<T>(decode: impl FnOnce() -> T) -> Option<T> {
    catch_silent(decode).ok()
}

macro_rules! decode_section {
    ($decoder:expr, $data:expr, $address:expr, $symbols:expr, $output:expr, $step:expr, $little_endian:expr, $swap_unit:expr) => {{
        let decoder = $decoder;
        let data: &[u8] = $data;
        let mut offset = 0usize;
        let mut instruction_count = 0usize;
        while offset < data.len() {
            if instruction_count >= MAX_SECTION_INSTRUCTIONS {
                let _ = writeln!($output, "// ... decoded instruction limit reached");
                break;
            }
            let address = $address.saturating_add(offset as u64);
            if let Some(name) = $symbols.get(&address) {
                let _ = writeln!($output, "<{name}>:");
            }
            let decoded = catch_embedded_decode_panic(|| {
                let mut reader = EndianReader::new(&data[offset..], $little_endian, $swap_unit);
                match decoder.decode(&mut reader) {
                    Ok(instruction) => {
                        let consumed =
                            <EndianReader as Reader<u64, u8>>::total_offset(&mut reader) as usize;
                        if consumed == 0 {
                            Ok(None)
                        } else {
                            Ok(Some((consumed, instruction.to_string())))
                        }
                    }
                    Err(error) => Err(error.data_exhausted()),
                }
            });
            match decoded {
                Some(Ok(Some((consumed, instruction)))) => {
                    let _ = writeln!($output, "{address:x}: {instruction}");
                    offset += consumed;
                }
                Some(Ok(None)) | Some(Err(true)) => break,
                Some(Err(false)) | None => {
                    let skip = ($step).min(data.len() - offset);
                    emit_unknown_endian(
                        &mut $output,
                        address,
                        &data[offset..offset + skip],
                        $little_endian,
                    );
                    offset += skip;
                }
            }
            instruction_count = instruction_count.saturating_add(1);
        }
    }};
}

macro_rules! decode_arm_section {
    ($data:expr, $address:expr, $symbols:expr, $modes:expr, $output:expr, $little_endian:expr) => {{
        let mut decoder = <yaxpeax_arm::armv7::ARMv7 as yaxpeax_arch::Arch>::Decoder::default();
        // Default ARMv7 decoding allows nonconforming encodings that can reach
        // invalid register operands inside yaxpeax-arm (e.g. LDRD with Rt=15
        // constructs Rt+1=16 and panics). Require conforming encodings so such
        // words fall back to raw .word/.hword output.
        decoder.set_allow_nonconforming(false);
        let data: &[u8] = $data;
        let mut offset = 0usize;
        let mut instruction_count = 0usize;
        let mut current_mode = ArmMode::Arm;
        while offset < data.len() {
            if instruction_count >= MAX_SECTION_INSTRUCTIONS {
                let _ = writeln!($output, "// ... decoded instruction limit reached");
                break;
            }
            let address = $address.saturating_add(offset as u64);
            if let Some(mode) = $modes.get(&address) {
                current_mode = *mode;
                if current_mode != ArmMode::Data {
                    decoder.set_thumb_mode(current_mode == ArmMode::Thumb);
                }
            }
            if let Some(name) = $symbols.get(&address) {
                let _ = writeln!($output, "<{name}>:");
            }
            if current_mode == ArmMode::Data {
                let skip = 4.min(data.len().saturating_sub(offset));
                if skip == 0 {
                    break;
                }
                emit_unknown_endian(
                    &mut $output,
                    address,
                    &data[offset..offset + skip],
                    $little_endian,
                );
                offset += skip;
                instruction_count = instruction_count.saturating_add(1);
                continue;
            }
            let unit = if decoder.in_thumb_mode() { 2 } else { 4 };
            let decoded = catch_embedded_decode_panic(|| {
                let mut reader = EndianReader::new(&data[offset..], $little_endian, unit);
                match decoder.decode(&mut reader) {
                    Ok(instruction) => {
                        let consumed =
                            <EndianReader as Reader<u64, u8>>::total_offset(&mut reader) as usize;
                        if consumed == 0 {
                            Ok(None)
                        } else {
                            Ok(Some((consumed, instruction.to_string())))
                        }
                    }
                    Err(error) => Err(error.data_exhausted()),
                }
            });
            match decoded {
                Some(Ok(Some((consumed, instruction)))) => {
                    let _ = writeln!($output, "{address:x}: {instruction}");
                    offset += consumed;
                }
                Some(Ok(None)) | Some(Err(true)) => break,
                Some(Err(false)) | None => {
                    let step = if decoder.in_thumb_mode() { 2 } else { 4 };
                    let skip = step.min(data.len() - offset);
                    emit_unknown_endian(
                        &mut $output,
                        address,
                        &data[offset..offset + skip],
                        $little_endian,
                    );
                    offset += skip;
                }
            }
            instruction_count = instruction_count.saturating_add(1);
        }
    }};
}

/// Disassemble an ELF/PE/Mach-O image with embedded pure-Rust decoders.
///
/// Only executable sections are emitted. Function symbols become labels and
/// each instruction is prefixed with its virtual address; the normalizer later
/// removes addresses so layout shifts do not dominate the diff. Fat Mach-O
/// images emit every supported architecture slice in file order.
pub fn disassemble_bytes(bytes: &[u8]) -> Result<String, String> {
    match catch_silent(|| disassemble_bytes_inner(bytes)) {
        Ok(result) => result,
        Err(()) => Err("embedded disassembler panicked; comparison degraded".to_string()),
    }
}

fn disassemble_bytes_inner(bytes: &[u8]) -> Result<String, String> {
    if let Some(slices) = fat_macho_slices(bytes) {
        let slices = slices?;
        return disassemble_fat_slices(&slices);
    }
    disassemble_thin(bytes)
}

fn disassemble_fat_slices(slices: &[(u32, &[u8])]) -> Result<String, String> {
    let mut output = String::new();
    let mut errors = Vec::new();
    let mut produced = 0usize;
    for (index, (cputype, slice)) in slices.iter().enumerate() {
        let architecture = macho_arch_name(*cputype);
        match disassemble_thin(slice) {
            Ok(text) => {
                let _ = writeln!(
                    output,
                    "Disassembly of Mach-O slice {index} ({architecture}):"
                );
                output.push_str(&text);
                produced += 1;
            }
            Err(error) => errors.push(format!("slice {index} ({architecture}): {error}")),
        }
    }
    if produced == 0 {
        return Err(if errors.is_empty() {
            "no Mach-O slices".to_string()
        } else {
            errors.join("; ")
        });
    }
    for error in errors {
        let _ = writeln!(output, "// disassembly unavailable for {error}");
    }
    Ok(output)
}

type FatMachOSlices<'a> = Vec<(u32, &'a [u8])>;

fn fat_macho_slices(bytes: &[u8]) -> Option<Result<FatMachOSlices<'_>, String>> {
    let (is_64, little_endian) = match bytes.get(0..4)? {
        [0xca, 0xfe, 0xba, 0xbe] => (false, false),
        [0xca, 0xfe, 0xba, 0xbf] => (true, false),
        [0xbe, 0xba, 0xfe, 0xca] => (false, true),
        [0xbf, 0xba, 0xfe, 0xca] => (true, true),
        _ => return None,
    };
    Some(parse_fat_macho_slices(bytes, is_64, little_endian))
}

fn parse_fat_macho_slices<'a>(
    bytes: &'a [u8],
    is_64: bool,
    little_endian: bool,
) -> Result<FatMachOSlices<'a>, String> {
    if bytes.len() < 8 {
        return Err("truncated fat Mach-O header".to_string());
    }
    let count = read_u32(&bytes[4..8], little_endian) as usize;
    if count == 0 || count > 64 {
        return Err(format!("invalid fat Mach-O architecture count: {count}"));
    }
    let entry_size = if is_64 { 32 } else { 20 };
    let table_end = 8usize
        .checked_add(
            count
                .checked_mul(entry_size)
                .ok_or_else(|| "fat Mach-O table overflow".to_string())?,
        )
        .ok_or_else(|| "fat Mach-O table overflow".to_string())?;
    if table_end > bytes.len() {
        return Err("truncated fat Mach-O table".to_string());
    }
    let mut slices = Vec::with_capacity(count);
    for index in 0..count {
        let entry = &bytes[8 + index * entry_size..8 + (index + 1) * entry_size];
        let cputype = read_u32(&entry[0..4], little_endian);
        let (offset, size) = if is_64 {
            (
                read_u64(&entry[8..16], little_endian),
                read_u64(&entry[16..24], little_endian),
            )
        } else {
            (
                u64::from(read_u32(&entry[8..12], little_endian)),
                u64::from(read_u32(&entry[12..16], little_endian)),
            )
        };
        let offset =
            usize::try_from(offset).map_err(|_| "fat Mach-O offset overflow".to_string())?;
        let size = usize::try_from(size).map_err(|_| "fat Mach-O size overflow".to_string())?;
        let slice = offset
            .checked_add(size)
            .and_then(|end| bytes.get(offset..end))
            .ok_or_else(|| format!("fat Mach-O slice {index} is out of range"))?;
        slices.push((cputype, slice));
    }
    Ok(slices)
}

fn read_u32(bytes: &[u8], little_endian: bool) -> u32 {
    let value: [u8; 4] = bytes.try_into().unwrap_or([0; 4]);
    if little_endian {
        u32::from_le_bytes(value)
    } else {
        u32::from_be_bytes(value)
    }
}

fn read_u64(bytes: &[u8], little_endian: bool) -> u64 {
    let value: [u8; 8] = bytes.try_into().unwrap_or([0; 8]);
    if little_endian {
        u64::from_le_bytes(value)
    } else {
        u64::from_be_bytes(value)
    }
}

fn macho_arch_name(cputype: u32) -> &'static str {
    match cputype {
        7 => "i386",
        0x0100_0007 => "x86_64",
        12 => "arm",
        0x0100_000c => "arm64",
        18 => "ppc",
        0x0100_0012 => "ppc64",
        _ => "unknown",
    }
}

fn disassemble_thin(bytes: &[u8]) -> Result<String, String> {
    let file = object::File::parse(bytes).map_err(|error| error.to_string())?;
    let arm = file.architecture() == object::Architecture::Arm;
    let mut symbols_by_section: BTreeMap<usize, BTreeMap<u64, String>> = BTreeMap::new();
    let mut arm_modes: BTreeMap<usize, BTreeMap<u64, ArmMode>> = BTreeMap::new();
    for symbol in file.symbols() {
        if symbol.is_undefined() {
            continue;
        }
        let Ok(name) = symbol.name() else {
            continue;
        };
        if name.is_empty() {
            continue;
        }
        let Some(section_index) = symbol.section_index() else {
            continue;
        };
        if arm && let Some(mode) = arm_mapping_symbol_mode(name) {
            let address = symbol.address() & !1;
            arm_modes
                .entry(section_index.0)
                .or_default()
                .entry(address)
                .or_insert(mode);
            continue;
        }
        if symbol.kind() != SymbolKind::Text {
            continue;
        }
        let raw_address = symbol.address();
        let (address, thumb) = if arm {
            (raw_address & !1, raw_address & 1 != 0)
        } else {
            (raw_address, false)
        };
        if arm && thumb {
            arm_modes
                .entry(section_index.0)
                .or_default()
                .entry(address)
                .or_insert(ArmMode::Thumb);
        }
        symbols_by_section
            .entry(section_index.0)
            .or_default()
            .entry(address)
            .or_insert_with(|| name.to_string());
    }

    let architecture = file.architecture();
    let empty_symbols: BTreeMap<u64, String> = BTreeMap::new();
    let empty_modes: BTreeMap<u64, ArmMode> = BTreeMap::new();
    let mut output = String::new();
    for section in file.sections() {
        if section.kind() != object::SectionKind::Text {
            continue;
        }
        let Ok(data) = section.data() else {
            continue;
        };
        if data.is_empty() {
            continue;
        }
        let name = section.name().unwrap_or("<invalid>");
        let _ = writeln!(output, "Disassembly of section {name}:");
        let address = section.address();
        let section_index = section.index().0;
        let symbols = symbols_by_section
            .get(&section_index)
            .unwrap_or(&empty_symbols);
        let little_endian = file.is_little_endian();
        match architecture {
            object::Architecture::X86_64 => {
                decode_section!(
                    yaxpeax_x86::amd64::InstDecoder::default(),
                    data,
                    address,
                    symbols,
                    output,
                    1,
                    true,
                    1
                );
            }
            object::Architecture::I386 => {
                decode_section!(
                    yaxpeax_x86::protected_mode::InstDecoder::default(),
                    data,
                    address,
                    symbols,
                    output,
                    1,
                    true,
                    1
                );
            }
            object::Architecture::Aarch64 => {
                decode_section!(
                    <yaxpeax_arm::armv8::a64::ARMv8 as yaxpeax_arch::Arch>::Decoder::default(),
                    data,
                    address,
                    symbols,
                    output,
                    4,
                    little_endian,
                    4
                );
            }
            object::Architecture::Arm => {
                let modes = arm_modes.get(&section_index).unwrap_or(&empty_modes);
                decode_arm_section!(data, address, symbols, modes, output, little_endian);
            }
            object::Architecture::Riscv32 | object::Architecture::Riscv64 => {
                let is_64 = architecture == object::Architecture::Riscv64;
                let little_endian = file.is_little_endian();
                decode_custom_section(
                    data,
                    address,
                    symbols,
                    &mut output,
                    little_endian,
                    |slice| riscv::fallback_len(slice, little_endian),
                    |slice, address| riscv::decode(slice, address, is_64, little_endian),
                );
            }
            object::Architecture::PowerPc | object::Architecture::PowerPc64 => {
                let is_64 = architecture == object::Architecture::PowerPc64;
                let little_endian = file.is_little_endian();
                decode_custom_section(
                    data,
                    address,
                    symbols,
                    &mut output,
                    little_endian,
                    |_| 4,
                    |slice, address| powerpc::decode(slice, address, is_64, little_endian),
                );
            }
            other => {
                return Err(format!("embedded disassembler does not support {other:?}"));
            }
        }
    }
    if output.is_empty() {
        return Err("no executable sections found".to_string());
    }
    Ok(output)
}

fn normalize_output(bytes: &[u8], max_lines: usize) -> (String, bool, usize) {
    let text = String::from_utf8_lossy(bytes);
    let total = text.lines().count();
    let mut out = String::new();
    let mut kept = 0usize;
    for line in text.lines() {
        if kept >= max_lines {
            break;
        }
        let normalized = normalize_line(line);
        out.push_str(&normalized);
        out.push('\n');
        kept += 1;
    }
    (out, total > kept, total)
}

fn normalize_line(line: &str) -> String {
    let stripped = strip_address(line);
    native_semantic::normalize_instruction(&stripped)
}

fn strip_address(line: &str) -> String {
    let trimmed = line.trim_start();
    let Some(end) = trimmed.find(|ch: char| ch == ':' || ch.is_whitespace()) else {
        return line.to_string();
    };
    let token = &trimmed[..end];
    if token.is_empty() || !token.chars().all(|ch| ch.is_ascii_hexdigit()) {
        return line.to_string();
    }
    let rest = &trimmed[end..];
    if let Some(rest) = rest.strip_prefix(':') {
        return rest.trim_start().to_string();
    }
    let rest = rest.trim_start();
    if rest.starts_with('<') {
        return rest.to_string();
    }
    line.to_string()
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ArchiveCodePresence {
    pub dex: bool,
    pub native: bool,
}

impl ArchiveCodePresence {
    pub fn has_code(self) -> bool {
        self.dex || self.native
    }
}

/// Scan a ZIP/APK's central directory once for DEX and native code entries.
/// Extension checks cover every entry; magic-byte probing is limited to the
/// first 2,000 entries to avoid decompressing a huge archive during preflight.
pub fn archive_code_presence(path: &Path) -> ArchiveCodePresence {
    let Ok(file) = std::fs::File::open(path) else {
        return ArchiveCodePresence::default();
    };
    let Ok(mut archive) = ZipArchive::new(file) else {
        return ArchiveCodePresence::default();
    };
    let mut presence = ArchiveCodePresence::default();
    for index in 0..archive.len() {
        let Ok(mut entry) = archive.by_index(index) else {
            continue;
        };
        let name = entry.name().to_ascii_lowercase();
        if name.ends_with(".dex") {
            presence.dex = true;
        } else if name.ends_with(".so")
            || name.ends_with(".dll")
            || name.ends_with(".exe")
            || name.ends_with(".elf")
        {
            presence.native = true;
        }
        if presence.dex && presence.native {
            break;
        }
        if index < 2_000 {
            let mut header = [0u8; 4];
            use std::io::Read as _;
            if entry.read_exact(&mut header).is_ok() {
                if header == *b"dex\n" {
                    presence.dex = true;
                } else if header == *b"\x7fELF" || (header[0] == b'M' && header[1] == b'Z') {
                    presence.native = true;
                }
            }
        }
    }
    presence
}

#[cfg(test)]
#[path = "../tests/unit/disassembly.rs"]
mod tests;
