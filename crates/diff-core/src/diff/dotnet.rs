//! Bounded, panic-safe parser for .NET / ECMA-335 CLI metadata in PE files.
//!
//! The parser locates the PE data directory for the CLI header, validates the
//! `BSJB` metadata root and stream headers, decodes the `#~`/`#-` table stream
//! header with bounded row counts, resolves string/blob/GUID heap references
//! and exposes the key metadata tables used for semantic comparison.

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

const MAX_SECTIONS: usize = 512;
const MAX_STREAMS: usize = 64;
const MAX_TABLES: usize = 45;
const MAX_TABLE_ID: usize = 0x2c;
const MAX_ROWS_PER_TABLE: u32 = 500_000;
const MAX_TOTAL_ROWS: u32 = 1_500_000;
const MAX_VERSION_STRING: usize = 4_096;
const MAX_STREAM_NAME: usize = 64;
const MAX_HEAP_STRING: usize = 64 * 1024;
const MAX_BLOB_BYTES: usize = 4 * 1024 * 1024;
const MAX_SIGNATURE_DEPTH: usize = 32;
const MAX_SIGNATURE_PARAMS: usize = 1_024;
const MAX_PUBLIC_KEY_BYTES: usize = 64 * 1024;
const MAX_SIGNATURE_GENERIC_ARGS: usize = 256;

fn read_u16_at(bytes: &[u8], offset: usize) -> Option<u16> {
    let slice = bytes.get(offset..offset.checked_add(2)?)?;
    Some(u16::from_le_bytes([slice[0], slice[1]]))
}

fn read_u32_at(bytes: &[u8], offset: usize) -> Option<u32> {
    let slice = bytes.get(offset..offset.checked_add(4)?)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn read_u64_at(bytes: &[u8], offset: usize) -> Option<u64> {
    let slice = bytes.get(offset..offset.checked_add(8)?)?;
    let mut raw = [0u8; 8];
    raw.copy_from_slice(slice);
    Some(u64::from_le_bytes(raw))
}

fn hex_bytes(bytes: &[u8]) -> String {
    let mut output = String::with_capacity(bytes.len().saturating_mul(2));
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(output, "{byte:02x}");
    }
    output
}

fn hex_digest(bytes: &[u8]) -> String {
    hex_bytes(&Sha256::digest(bytes))
}

#[derive(Clone, Copy)]
struct Section {
    virtual_address: u32,
    virtual_size: u32,
    raw_size: u32,
    raw_pointer: u32,
}

fn parse_sections(
    bytes: &[u8],
    section_table_offset: usize,
    section_count: usize,
) -> Result<Vec<Section>, String> {
    if section_count > MAX_SECTIONS {
        return Err(format!("PE section count exceeds {MAX_SECTIONS} limit"));
    }
    let table_bytes = section_count
        .checked_mul(40)
        .ok_or_else(|| "PE section table size overflow".to_string())?;
    let end = section_table_offset
        .checked_add(table_bytes)
        .ok_or_else(|| "PE section table offset overflow".to_string())?;
    if bytes.get(section_table_offset..end).is_none() {
        return Err("truncated PE section table".to_string());
    }
    let mut sections = Vec::with_capacity(section_count);
    for index in 0..section_count {
        let base = section_table_offset + index * 40;
        let virtual_size = read_u32_at(bytes, base + 8)
            .ok_or_else(|| "truncated PE section header".to_string())?;
        let virtual_address = read_u32_at(bytes, base + 12)
            .ok_or_else(|| "truncated PE section header".to_string())?;
        let raw_size = read_u32_at(bytes, base + 16)
            .ok_or_else(|| "truncated PE section header".to_string())?;
        let raw_pointer = read_u32_at(bytes, base + 20)
            .ok_or_else(|| "truncated PE section header".to_string())?;
        sections.push(Section {
            virtual_address,
            virtual_size,
            raw_size,
            raw_pointer,
        });
    }
    Ok(sections)
}

fn rva_to_offset(
    sections: &[Section],
    rva: u32,
    length: u32,
    file_len: usize,
) -> Result<usize, String> {
    let rva = u64::from(rva);
    let length = u64::from(length);
    for section in sections {
        let start = u64::from(section.virtual_address);
        let raw_size = u64::from(section.raw_size);
        let span = u64::from(section.virtual_size).max(raw_size);
        let end = start.saturating_add(span);
        if rva >= start && rva < end {
            let delta = rva - start;
            let range_end = delta
                .checked_add(length)
                .ok_or_else(|| "PE RVA range overflow".to_string())?;
            if range_end > raw_size {
                return Err("PE RVA points outside section raw data".to_string());
            }
            let offset = u64::from(section.raw_pointer)
                .checked_add(delta)
                .ok_or_else(|| "PE RVA offset overflow".to_string())?;
            let end = offset
                .checked_add(length)
                .ok_or_else(|| "PE RVA offset overflow".to_string())?;
            if end > file_len as u64 {
                return Err("PE RVA range is truncated".to_string());
            }
            return usize::try_from(offset)
                .map_err(|_| "PE RVA offset does not fit in usize".to_string());
        }
    }
    Err(format!("PE RVA {rva:#x} is not mapped by any section"))
}

struct PeHeaderParts {
    machine: u16,
    pe32_plus: bool,
    optional_size: usize,
    optional_start: usize,
    section_count: usize,
    cli_rva: u32,
}

fn parse_pe_parts(bytes: &[u8]) -> Result<PeHeaderParts, String> {
    if bytes.len() < 0x40 || bytes.get(0..2) != Some(b"MZ") {
        return Err("not a PE file (missing MZ header)".to_string());
    }
    let pe_offset =
        read_u32_at(bytes, 0x3c).ok_or_else(|| "truncated DOS header".to_string())? as usize;
    let pe_header_end = pe_offset
        .checked_add(24)
        .ok_or_else(|| "PE header offset overflow".to_string())?;
    if bytes.get(pe_offset..pe_header_end).is_none() {
        return Err("truncated PE header".to_string());
    }
    if bytes.get(pe_offset..pe_offset.saturating_add(4)) != Some(b"PE\0\0".as_slice()) {
        return Err("invalid PE signature".to_string());
    }
    let coff = pe_offset + 4;
    let machine = read_u16_at(bytes, coff).ok_or_else(|| "truncated COFF header".to_string())?;
    let section_count =
        read_u16_at(bytes, coff + 2).ok_or_else(|| "truncated COFF header".to_string())? as usize;
    let optional_size =
        read_u16_at(bytes, coff + 16).ok_or_else(|| "truncated COFF header".to_string())? as usize;
    let optional_start = pe_header_end;
    let optional_end = optional_start
        .checked_add(optional_size)
        .ok_or_else(|| "PE optional header size overflow".to_string())?;
    if bytes.get(optional_start..optional_end).is_none() {
        return Err("truncated PE optional header".to_string());
    }
    let magic = read_u16_at(bytes, optional_start)
        .ok_or_else(|| "truncated PE optional header".to_string())?;
    let (pe32_plus, number_of_rva_offset, data_directories_offset) = match magic {
        0x10b => (false, 92usize, 96usize),
        0x20b => (true, 108usize, 112usize),
        other => {
            return Err(format!("unsupported PE optional header magic {other:#x}"));
        }
    };
    let number_of_rva_offset = optional_start
        .checked_add(number_of_rva_offset)
        .ok_or_else(|| "PE optional header offset overflow".to_string())?;
    let number_of_rva = read_u32_at(bytes, number_of_rva_offset)
        .ok_or_else(|| "truncated PE optional header data directories".to_string())?;
    if number_of_rva < 15 {
        return Err("PE has no CLI header data directory".to_string());
    }
    let cli_directory_offset = optional_start
        .checked_add(data_directories_offset)
        .and_then(|offset| offset.checked_add(14 * 8))
        .ok_or_else(|| "PE data directory offset overflow".to_string())?;
    let cli_directory_end = cli_directory_offset
        .checked_add(8)
        .ok_or_else(|| "PE data directory offset overflow".to_string())?;
    if cli_directory_end > optional_end {
        return Err("PE CLI data directory is outside the optional header".to_string());
    }
    let cli_rva = read_u32_at(bytes, cli_directory_offset)
        .ok_or_else(|| "truncated PE CLI directory".to_string())?;
    let cli_size = read_u32_at(bytes, cli_directory_offset + 4)
        .ok_or_else(|| "truncated PE CLI directory".to_string())?;
    if cli_rva == 0 || cli_size < 72 {
        return Err("PE has an empty or undersized CLI header directory".to_string());
    }
    Ok(PeHeaderParts {
        machine,
        pe32_plus,
        optional_size,
        optional_start,
        section_count,
        cli_rva,
    })
}

/// Lightweight PE hint for detection: returns `Some(has_bsjb_visible)` when
/// the input contains a PE with a non-empty CLI header directory.
fn peek_dotnet_pe(bytes: &[u8]) -> Option<bool> {
    let parts = parse_pe_parts(bytes).ok()?;
    let optional_end = parts.optional_start.checked_add(parts.optional_size)?;
    let sections_offset = optional_end;
    let sections = parse_sections(bytes, sections_offset, parts.section_count).ok();
    let Some(sections) = sections else {
        return Some(false);
    };
    let cli_offset = rva_to_offset(&sections, parts.cli_rva, 72, bytes.len()).ok()?;
    let metadata_rva = read_u32_at(bytes, cli_offset + 8)?;
    let metadata_size = read_u32_at(bytes, cli_offset + 12)?;
    if metadata_rva == 0 || metadata_size < 4 {
        return Some(false);
    }
    let Some(metadata_offset) = rva_to_offset(&sections, metadata_rva, 4, bytes.len()).ok() else {
        return Some(false);
    };
    let metadata_end = metadata_offset.checked_add(4)?;
    Some(bytes.get(metadata_offset..metadata_end) == Some(b"BSJB"))
}

/// Detection helper for `.dll`/`.exe` .NET PE files. Non-PE inputs return
/// false; native PEs without a CLI directory stay generic executables.
pub(crate) fn looks_like_dotnet_pe(bytes: &[u8], name: &str) -> bool {
    let pe_extension = [".dll", ".exe", ".netmodule", ".winmd"]
        .iter()
        .any(|extension| {
            name.len() >= extension.len()
                && name.as_bytes()[name.len() - extension.len()..]
                    .eq_ignore_ascii_case(extension.as_bytes())
        });
    if parse_pe_parts(bytes).is_err() {
        return false;
    }
    if pe_extension {
        // parse_pe_parts already required a non-empty CLI header directory.
        return true;
    }
    peek_dotnet_pe(bytes).unwrap_or(false)
}

struct PeInfo<'a> {
    machine: u16,
    pe32_plus: bool,
    cli_header_size: u32,
    runtime_major: u16,
    runtime_minor: u16,
    cli_flags: u32,
    entry_point_token: u32,
    metadata_rva: u32,
    metadata_size: u32,
    metadata: &'a [u8],
}

fn parse_pe_cli<'a>(bytes: &'a [u8]) -> Result<PeInfo<'a>, String> {
    let parts = parse_pe_parts(bytes)?;
    let optional_end = parts
        .optional_start
        .checked_add(parts.optional_size)
        .ok_or_else(|| "PE optional header size overflow".to_string())?;
    let sections = parse_sections(bytes, optional_end, parts.section_count)?;
    let cli_offset = rva_to_offset(&sections, parts.cli_rva, 72, bytes.len())?;
    let cli_header_size =
        read_u32_at(bytes, cli_offset).ok_or_else(|| "truncated CLI header".to_string())?;
    if cli_header_size < 72 {
        return Err(format!("invalid CLI header size {cli_header_size}"));
    }
    let runtime_major =
        read_u16_at(bytes, cli_offset + 4).ok_or_else(|| "truncated CLI header".to_string())?;
    let runtime_minor =
        read_u16_at(bytes, cli_offset + 6).ok_or_else(|| "truncated CLI header".to_string())?;
    let metadata_rva = read_u32_at(bytes, cli_offset + 8)
        .ok_or_else(|| "truncated CLI header metadata directory".to_string())?;
    let metadata_size = read_u32_at(bytes, cli_offset + 12)
        .ok_or_else(|| "truncated CLI header metadata directory".to_string())?;
    let cli_flags =
        read_u32_at(bytes, cli_offset + 16).ok_or_else(|| "truncated CLI header".to_string())?;
    let entry_point_token =
        read_u32_at(bytes, cli_offset + 20).ok_or_else(|| "truncated CLI header".to_string())?;
    if metadata_rva == 0 || metadata_size == 0 {
        return Err("CLI header has an empty metadata directory".to_string());
    }
    let metadata_offset = rva_to_offset(&sections, metadata_rva, metadata_size, bytes.len())?;
    let metadata_end = metadata_offset
        .checked_add(metadata_size as usize)
        .ok_or_else(|| "metadata range overflow".to_string())?;
    let metadata = bytes
        .get(metadata_offset..metadata_end)
        .ok_or_else(|| "truncated CLI metadata".to_string())?;
    Ok(PeInfo {
        machine: parts.machine,
        pe32_plus: parts.pe32_plus,
        cli_header_size,
        runtime_major,
        runtime_minor,
        cli_flags,
        entry_point_token,
        metadata_rva,
        metadata_size,
        metadata,
    })
}

struct StreamHeader<'a> {
    name: String,
    offset: u32,
    size: u32,
    data: &'a [u8],
}

struct MetadataRoot<'a> {
    major: u16,
    minor: u16,
    version: String,
    flags: u16,
    streams: Vec<StreamHeader<'a>>,
}

fn parse_metadata_root(metadata: &[u8]) -> Result<MetadataRoot<'_>, String> {
    if metadata.len() < 20 {
        return Err("truncated CLI metadata root".to_string());
    }
    if read_u32_at(metadata, 0) != Some(0x424a_5342) {
        return Err("invalid CLI metadata signature (expected BSJB)".to_string());
    }
    let major = read_u16_at(metadata, 4).ok_or_else(|| "truncated metadata root".to_string())?;
    let minor = read_u16_at(metadata, 6).ok_or_else(|| "truncated metadata root".to_string())?;
    let reserved = read_u32_at(metadata, 8).ok_or_else(|| "truncated metadata root".to_string())?;
    if reserved != 0 {
        return Err("CLI metadata root reserved field is non-zero".to_string());
    }
    let version_length =
        read_u32_at(metadata, 12).ok_or_else(|| "truncated metadata root".to_string())? as usize;
    if version_length == 0 || version_length > MAX_VERSION_STRING {
        return Err(format!("invalid metadata version length {version_length}"));
    }
    let version_end = 16usize
        .checked_add(version_length)
        .ok_or_else(|| "metadata version length overflow".to_string())?;
    let version_bytes = metadata
        .get(16..version_end)
        .ok_or_else(|| "truncated metadata version string".to_string())?;
    let version_bytes = match version_bytes.iter().position(|&byte| byte == 0) {
        Some(index) => &version_bytes[..index],
        None => version_bytes,
    };
    let version = String::from_utf8_lossy(version_bytes).into_owned();
    let flags_offset = version_end;
    let flags = read_u16_at(metadata, flags_offset)
        .ok_or_else(|| "truncated metadata root flags".to_string())?;
    let stream_count = read_u16_at(metadata, flags_offset + 2)
        .ok_or_else(|| "truncated metadata stream count".to_string())?
        as usize;
    if stream_count > MAX_STREAMS {
        return Err(format!("metadata stream count exceeds {MAX_STREAMS} limit"));
    }
    let mut pos = flags_offset
        .checked_add(4)
        .ok_or_else(|| "metadata header offset overflow".to_string())?;
    let mut headers = Vec::with_capacity(stream_count);
    let mut names = BTreeSet::new();
    for _ in 0..stream_count {
        let offset = read_u32_at(metadata, pos)
            .ok_or_else(|| "truncated metadata stream header".to_string())?;
        let size = read_u32_at(metadata, pos + 4)
            .ok_or_else(|| "truncated metadata stream header".to_string())?;
        pos = pos
            .checked_add(8)
            .ok_or_else(|| "metadata stream header overflow".to_string())?;
        let name_start = pos;
        let mut name_end = None;
        let max_end = metadata
            .len()
            .min(name_start.saturating_add(MAX_STREAM_NAME + 1));
        for index in name_start..max_end {
            if read_u8(metadata, index) == Some(0) {
                name_end = Some(index);
                break;
            }
        }
        let name_end = name_end.ok_or_else(|| "unterminated metadata stream name".to_string())?;
        let name_bytes = metadata
            .get(name_start..name_end)
            .ok_or_else(|| "truncated metadata stream name".to_string())?;
        let name = String::from_utf8_lossy(name_bytes).into_owned();
        if name.is_empty() {
            return Err("empty metadata stream name".to_string());
        }
        if !names.insert(name.clone()) {
            return Err(format!("duplicate metadata stream {name:?}"));
        }
        pos = name_end
            .checked_add(1)
            .ok_or_else(|| "metadata stream name overflow".to_string())?;
        let aligned = pos
            .checked_add(3)
            .map(|value| value & !3)
            .ok_or_else(|| "metadata stream alignment overflow".to_string())?;
        if aligned > metadata.len() {
            return Err("truncated metadata stream header alignment".to_string());
        }
        pos = aligned;
        headers.push(StreamHeader {
            name,
            offset,
            size,
            data: &[],
        });
    }
    let header_end = pos;
    let mut streams = Vec::with_capacity(headers.len());
    let mut ranges: Vec<(usize, usize, String)> = Vec::with_capacity(headers.len());
    for header in headers {
        let offset_usize = usize::try_from(header.offset).map_err(|_| {
            format!(
                "metadata stream {:?} offset exceeds address space",
                header.name
            )
        })?;
        let size_usize = usize::try_from(header.size).map_err(|_| {
            format!(
                "metadata stream {:?} size exceeds address space",
                header.name
            )
        })?;
        if offset_usize < header_end {
            return Err(format!(
                "metadata stream {:?} overlaps the metadata header",
                header.name
            ));
        }
        let end = offset_usize
            .checked_add(size_usize)
            .ok_or_else(|| format!("metadata stream {:?} range overflow", header.name))?;
        let data = metadata.get(offset_usize..end).ok_or_else(|| {
            format!(
                "metadata stream {:?} is out of metadata bounds",
                header.name
            )
        })?;
        if size_usize > 0 {
            ranges.push((offset_usize, end, header.name.clone()));
        }
        streams.push(StreamHeader {
            name: header.name,
            offset: header.offset,
            size: header.size,
            data,
        });
    }
    ranges.sort_unstable_by_key(|(start, end, _)| (*start, *end));
    for pair in ranges.windows(2) {
        let (_, previous_end, previous_name) = &pair[0];
        let (next_start, _, next_name) = &pair[1];
        if next_start < previous_end {
            return Err(format!(
                "metadata stream {next_name:?} overlaps stream {previous_name:?}"
            ));
        }
    }
    Ok(MetadataRoot {
        major,
        minor,
        version,
        flags,
        streams,
    })
}

fn read_u8(bytes: &[u8], offset: usize) -> Option<u8> {
    bytes.get(offset).copied()
}

#[derive(Clone, Copy)]
enum CodedKind {
    ResolutionScope,
    TypeDefOrRef,
    MemberRefParent,
    HasConstant,
    HasCustomAttribute,
    HasFieldMarshal,
    HasDeclSecurity,
    HasSemantics,
    MethodDefOrRef,
    MemberForwarded,
    Implementation,
    CustomAttributeType,
    TypeOrMethodDef,
}

impl CodedKind {
    fn tag_bits(self) -> u8 {
        match self {
            Self::ResolutionScope
            | Self::TypeDefOrRef
            | Self::HasConstant
            | Self::HasDeclSecurity
            | Self::Implementation => 2,
            Self::MemberRefParent | Self::CustomAttributeType => 3,
            Self::HasCustomAttribute => 5,
            Self::HasFieldMarshal
            | Self::HasSemantics
            | Self::MethodDefOrRef
            | Self::MemberForwarded
            | Self::TypeOrMethodDef => 1,
        }
    }

    fn tables(self) -> &'static [u8] {
        match self {
            Self::ResolutionScope => &[0, 26, 35, 1],
            Self::TypeDefOrRef => &[2, 1, 27],
            Self::MemberRefParent => &[2, 1, 26, 6, 27],
            Self::HasConstant => &[4, 8, 23],
            Self::HasCustomAttribute => &[
                6, 4, 1, 2, 8, 9, 10, 0, 14, 23, 20, 17, 26, 27, 32, 35, 38, 39, 40, 42, 44, 43,
            ],
            Self::HasFieldMarshal => &[4, 8],
            Self::HasDeclSecurity => &[2, 6, 32],
            Self::HasSemantics => &[20, 23],
            Self::MethodDefOrRef => &[6, 10],
            Self::MemberForwarded => &[4, 6],
            Self::Implementation => &[38, 35, 39],
            Self::CustomAttributeType => &[6, 10],
            Self::TypeOrMethodDef => &[2, 6],
        }
    }

    fn table_for_tag(self, tag: u32) -> Option<usize> {
        match self {
            Self::CustomAttributeType => match tag {
                2 => Some(6),
                3 => Some(10),
                _ => None,
            },
            _ => self.tables().get(tag as usize).map(|&table| table as usize),
        }
    }
}

#[derive(Clone, Copy)]
enum Column {
    U8,
    U16,
    U32,
    Str,
    Guid,
    Blob,
    Table(u8),
    Coded(CodedKind),
}

const TABLE_SCHEMAS: &[&[Column]] = &[
    // 0x00 Module
    &[
        Column::U16,
        Column::Str,
        Column::Guid,
        Column::Guid,
        Column::Guid,
    ],
    // 0x01 TypeRef
    &[
        Column::Coded(CodedKind::ResolutionScope),
        Column::Str,
        Column::Str,
    ],
    // 0x02 TypeDef
    &[
        Column::U32,
        Column::Str,
        Column::Str,
        Column::Coded(CodedKind::TypeDefOrRef),
        Column::Table(4),
        Column::Table(6),
    ],
    // 0x03 FieldPtr
    &[Column::Table(4)],
    // 0x04 Field
    &[Column::U16, Column::Str, Column::Blob],
    // 0x05 MethodPtr
    &[Column::Table(6)],
    // 0x06 MethodDef
    &[
        Column::U32,
        Column::U16,
        Column::U16,
        Column::Str,
        Column::Blob,
        Column::Table(8),
    ],
    // 0x07 ParamPtr
    &[Column::Table(8)],
    // 0x08 Param
    &[Column::U16, Column::U16, Column::Str],
    // 0x09 InterfaceImpl
    &[Column::Table(2), Column::Coded(CodedKind::TypeDefOrRef)],
    // 0x0A MemberRef
    &[
        Column::Coded(CodedKind::MemberRefParent),
        Column::Str,
        Column::Blob,
    ],
    // 0x0B Constant
    &[
        Column::U8,
        Column::U8,
        Column::Coded(CodedKind::HasConstant),
        Column::Blob,
    ],
    // 0x0C CustomAttribute
    &[
        Column::Coded(CodedKind::HasCustomAttribute),
        Column::Coded(CodedKind::CustomAttributeType),
        Column::Blob,
    ],
    // 0x0D FieldMarshal
    &[Column::Coded(CodedKind::HasFieldMarshal), Column::Blob],
    // 0x0E DeclSecurity
    &[
        Column::U16,
        Column::Coded(CodedKind::HasDeclSecurity),
        Column::Blob,
    ],
    // 0x0F ClassLayout
    &[Column::U16, Column::U32, Column::Table(2)],
    // 0x10 FieldLayout
    &[Column::U32, Column::Table(4)],
    // 0x11 StandAloneSig
    &[Column::Blob],
    // 0x12 EventMap
    &[Column::Table(2), Column::Table(20)],
    // 0x13 EventPtr
    &[Column::Table(20)],
    // 0x14 Event
    &[
        Column::U16,
        Column::Str,
        Column::Coded(CodedKind::TypeDefOrRef),
    ],
    // 0x15 PropertyMap
    &[Column::Table(2), Column::Table(23)],
    // 0x16 PropertyPtr
    &[Column::Table(23)],
    // 0x17 Property
    &[Column::U16, Column::Str, Column::Blob],
    // 0x18 MethodSemantics
    &[
        Column::U16,
        Column::Table(6),
        Column::Coded(CodedKind::HasSemantics),
    ],
    // 0x19 MethodImpl
    &[
        Column::Table(2),
        Column::Coded(CodedKind::MethodDefOrRef),
        Column::Coded(CodedKind::MethodDefOrRef),
    ],
    // 0x1A ModuleRef
    &[Column::Str],
    // 0x1B TypeSpec
    &[Column::Blob],
    // 0x1C ImplMap
    &[
        Column::U16,
        Column::Coded(CodedKind::MemberForwarded),
        Column::Str,
        Column::Table(26),
    ],
    // 0x1D FieldRVA
    &[Column::U32, Column::Table(4)],
    // 0x1E ENCLog
    &[Column::U32, Column::U32],
    // 0x1F ENCMap
    &[Column::U32],
    // 0x20 Assembly
    &[
        Column::U32,
        Column::U16,
        Column::U16,
        Column::U16,
        Column::U16,
        Column::U32,
        Column::Blob,
        Column::Str,
        Column::Str,
    ],
    // 0x21 AssemblyProcessor
    &[Column::U32],
    // 0x22 AssemblyOS
    &[Column::U32, Column::U32, Column::U32],
    // 0x23 AssemblyRef
    &[
        Column::U16,
        Column::U16,
        Column::U16,
        Column::U16,
        Column::U32,
        Column::Blob,
        Column::Str,
        Column::Str,
        Column::Blob,
    ],
    // 0x24 AssemblyRefProcessor
    &[Column::U32, Column::Table(35)],
    // 0x25 AssemblyRefOS
    &[Column::U32, Column::U32, Column::U32, Column::Table(35)],
    // 0x26 File
    &[Column::U32, Column::Str, Column::Blob],
    // 0x27 ExportedType
    &[
        Column::U32,
        Column::U32,
        Column::Str,
        Column::Str,
        Column::Coded(CodedKind::Implementation),
    ],
    // 0x28 ManifestResource
    &[
        Column::U32,
        Column::U32,
        Column::Str,
        Column::Coded(CodedKind::Implementation),
    ],
    // 0x29 NestedClass
    &[Column::Table(2), Column::Table(2)],
    // 0x2A GenericParam
    &[
        Column::U16,
        Column::U16,
        Column::Coded(CodedKind::TypeOrMethodDef),
        Column::Str,
    ],
    // 0x2B MethodSpec
    &[Column::Coded(CodedKind::MethodDefOrRef), Column::Blob],
    // 0x2C GenericParamConstraint
    &[Column::Table(42), Column::Coded(CodedKind::TypeDefOrRef)],
];

const TABLE_NAMES: [&str; MAX_TABLES] = [
    "Module",
    "TypeRef",
    "TypeDef",
    "FieldPtr",
    "Field",
    "MethodPtr",
    "MethodDef",
    "ParamPtr",
    "Param",
    "InterfaceImpl",
    "MemberRef",
    "Constant",
    "CustomAttribute",
    "FieldMarshal",
    "DeclSecurity",
    "ClassLayout",
    "FieldLayout",
    "StandAloneSig",
    "EventMap",
    "EventPtr",
    "Event",
    "PropertyMap",
    "PropertyPtr",
    "Property",
    "MethodSemantics",
    "MethodImpl",
    "ModuleRef",
    "TypeSpec",
    "ImplMap",
    "FieldRVA",
    "ENCLog",
    "ENCMap",
    "Assembly",
    "AssemblyProcessor",
    "AssemblyOS",
    "AssemblyRef",
    "AssemblyRefProcessor",
    "AssemblyRefOS",
    "File",
    "ExportedType",
    "ManifestResource",
    "NestedClass",
    "GenericParam",
    "MethodSpec",
    "GenericParamConstraint",
];

fn table_name(id: usize) -> &'static str {
    TABLE_NAMES.get(id).copied().unwrap_or("Unknown")
}

fn simple_index_size(rows: &[u32; MAX_TABLES], table: usize) -> usize {
    if rows.get(table).copied().unwrap_or(0) < 0x10000 {
        2
    } else {
        4
    }
}

fn coded_index_size(rows: &[u32; MAX_TABLES], coded: CodedKind) -> usize {
    let tag_bits = u32::from(coded.tag_bits());
    let threshold = 1u32 << (16 - tag_bits);
    let max_rows = coded
        .tables()
        .iter()
        .map(|&table| rows.get(table as usize).copied().unwrap_or(0))
        .max()
        .unwrap_or(0);
    if max_rows < threshold { 2 } else { 4 }
}

fn heap_index_size(heap_sizes: u8, column: Column) -> usize {
    let bit = match column {
        Column::Str => 0x01,
        Column::Guid => 0x02,
        Column::Blob => 0x04,
        _ => return 0,
    };
    if heap_sizes & bit != 0 { 4 } else { 2 }
}

fn column_size(rows: &[u32; MAX_TABLES], heap_sizes: u8, column: Column) -> usize {
    match column {
        Column::U8 => 1,
        Column::U16 => 2,
        Column::U32 => 4,
        Column::Str | Column::Guid | Column::Blob => heap_index_size(heap_sizes, column),
        Column::Table(table) => simple_index_size(rows, table as usize),
        Column::Coded(coded) => coded_index_size(rows, coded),
    }
}

struct TableLayout<'a> {
    data: &'a [u8],
    name: String,
    major: u8,
    minor: u8,
    heap_sizes: u8,
    valid: u64,
    sorted: u64,
    rows: [u32; MAX_TABLES],
    row_sizes: [usize; MAX_TABLES],
    offsets: [Option<usize>; MAX_TABLES],
    present_order: Vec<usize>,
    trailing_bytes: usize,
}

impl<'a> TableLayout<'a> {
    fn parse(name: String, data: &'a [u8]) -> Result<Self, String> {
        if data.len() < 24 {
            return Err("truncated metadata table stream header".to_string());
        }
        let reserved = read_u32_at(data, 0).unwrap_or(0);
        if reserved != 0 {
            return Err("metadata table stream reserved field is non-zero".to_string());
        }
        let major = read_u8(data, 4).unwrap_or(0);
        let minor = read_u8(data, 5).unwrap_or(0);
        let heap_sizes = read_u8(data, 6).unwrap_or(0);
        let reserved2 = read_u8(data, 7).unwrap_or(0);
        if reserved2 != 1 {
            return Err("invalid metadata table stream reserved byte".to_string());
        }
        if !matches!(major, 1 | 2) {
            return Err(format!(
                "unsupported metadata table stream version {major}.{minor}"
            ));
        }
        let valid = read_u64_at(data, 8).unwrap_or(0);
        let sorted = read_u64_at(data, 16).unwrap_or(0);
        let known_mask = (1u64 << (MAX_TABLE_ID + 1)) - 1;
        let unknown_valid = valid & !known_mask;
        if unknown_valid != 0 {
            let id = unknown_valid.trailing_zeros() as usize;
            return Err(format!("unsupported metadata table id {id:#x}"));
        }
        let unknown_sorted = sorted & !known_mask;
        if unknown_sorted != 0 {
            let id = unknown_sorted.trailing_zeros() as usize;
            return Err(format!("unsupported sorted metadata table id {id:#x}"));
        }
        if sorted & !valid != 0 {
            return Err("metadata sorted mask references a missing table".to_string());
        }
        let present_count = valid.count_ones() as usize;
        let rows_header_size = present_count
            .checked_mul(4)
            .and_then(|bytes| 24usize.checked_add(bytes))
            .ok_or_else(|| "metadata rows header overflow".to_string())?;
        if rows_header_size > data.len() {
            return Err("truncated metadata table row counts".to_string());
        }
        let mut rows = [0u32; MAX_TABLES];
        let mut present_order = Vec::with_capacity(present_count);
        let mut cursor = 24usize;
        let mut total_rows = 0u64;
        for (table, row_slot) in rows.iter_mut().enumerate() {
            if valid & (1u64 << table) == 0 {
                continue;
            }
            let count = read_u32_at(data, cursor)
                .ok_or_else(|| "truncated metadata table row count".to_string())?;
            cursor += 4;
            if count > MAX_ROWS_PER_TABLE {
                let name = table_name(table);
                return Err(format!(
                    "metadata table {name} row count {count} exceeds {MAX_ROWS_PER_TABLE}"
                ));
            }
            total_rows += u64::from(count);
            if total_rows > u64::from(MAX_TOTAL_ROWS) {
                return Err(format!("metadata total row count exceeds {MAX_TOTAL_ROWS}"));
            }
            *row_slot = count;
            present_order.push(table);
        }
        let mut row_sizes = [0usize; MAX_TABLES];
        for &table in &present_order {
            let schema = TABLE_SCHEMAS
                .get(table)
                .copied()
                .ok_or_else(|| format!("unsupported metadata table {table:#x}"))?;
            let mut size = 0usize;
            for &column in schema {
                size = size
                    .checked_add(column_size(&rows, heap_sizes, column))
                    .ok_or_else(|| "metadata row size overflow".to_string())?;
            }
            row_sizes[table] = size;
        }
        let mut offsets = [None; MAX_TABLES];
        let mut offset = rows_header_size;
        for &table in &present_order {
            let size = row_sizes[table];
            let total = (rows[table] as usize)
                .checked_mul(size)
                .ok_or_else(|| "metadata table size overflow".to_string())?;
            let end = offset
                .checked_add(total)
                .ok_or_else(|| "metadata table offset overflow".to_string())?;
            if end > data.len() {
                return Err(format!("metadata table {} is truncated", table_name(table)));
            }
            offsets[table] = Some(offset);
            offset = end;
        }
        let trailing_bytes = data.len().saturating_sub(offset);
        Ok(Self {
            data,
            name,
            major,
            minor,
            heap_sizes,
            valid,
            sorted,
            rows,
            row_sizes,
            offsets,
            present_order,
            trailing_bytes,
        })
    }

    fn table_slice(&self, table: usize) -> Option<&'a [u8]> {
        let offset = self.offsets.get(table).copied().flatten()?;
        let size = *self.row_sizes.get(table)?;
        let rows = *self.rows.get(table)? as usize;
        let length = rows.checked_mul(size)?;
        let end = offset.checked_add(length)?;
        self.data.get(offset..end)
    }

    fn parse_rows<T>(
        &self,
        table: usize,
        mut convert: impl FnMut(&[RawField]) -> Result<T, String>,
    ) -> Result<Vec<T>, String> {
        let Some(offset) = self.offsets.get(table).copied().flatten() else {
            return Ok(Vec::new());
        };
        let row_size = *self
            .row_sizes
            .get(table)
            .ok_or_else(|| "metadata row size overflow".to_string())?;
        let rows = *self
            .rows
            .get(table)
            .ok_or_else(|| "metadata row count overflow".to_string())? as usize;
        let length = rows
            .checked_mul(row_size)
            .ok_or_else(|| "metadata table size overflow".to_string())?;
        let end = offset
            .checked_add(length)
            .ok_or_else(|| "metadata table offset overflow".to_string())?;
        let schema = TABLE_SCHEMAS
            .get(table)
            .copied()
            .ok_or_else(|| format!("unsupported metadata table {table:#x}"))?;
        let mut cursor = TableCursor {
            data: self.data,
            pos: offset,
            end,
        };
        let mut output = Vec::with_capacity(rows.min(4_096));
        for _ in 0..rows {
            let mut fields = Vec::with_capacity(schema.len());
            for &column in schema {
                let field = match column {
                    Column::U8 => {
                        let _ = cursor.read_u8()?;
                        RawField::U8
                    }
                    Column::U16 => RawField::U16(cursor.read_u16()?),
                    Column::U32 => RawField::U32(cursor.read_u32()?),
                    Column::Str | Column::Guid | Column::Blob => {
                        let width = heap_index_size(self.heap_sizes, column);
                        RawField::Idx(cursor.read_index(width)?)
                    }
                    Column::Table(target) => {
                        let width = simple_index_size(&self.rows, target as usize);
                        RawField::Idx(cursor.read_index(width)?)
                    }
                    Column::Coded(coded) => {
                        let width = coded_index_size(&self.rows, coded);
                        let raw = cursor.read_index(width)?;
                        let bits = u32::from(coded.tag_bits());
                        let mask = (1u32 << bits) - 1;
                        RawField::Coded {
                            tag: raw & mask,
                            row: raw >> bits,
                        }
                    }
                };
                fields.push(field);
            }
            output.push(convert(&fields)?);
        }
        if cursor.pos != end {
            return Err(format!(
                "metadata table {} row layout mismatch",
                table_name(table)
            ));
        }
        Ok(output)
    }
}

struct TableCursor<'a> {
    data: &'a [u8],
    pos: usize,
    end: usize,
}

impl<'a> TableCursor<'a> {
    fn read_u8(&mut self) -> Result<u8, String> {
        let value = self
            .data
            .get(self.pos)
            .copied()
            .ok_or_else(|| "truncated metadata table row".to_string())?;
        self.pos += 1;
        Ok(value)
    }

    fn read_u16(&mut self) -> Result<u16, String> {
        let end = self
            .pos
            .checked_add(2)
            .ok_or_else(|| "metadata table offset overflow".to_string())?;
        if end > self.end {
            return Err("truncated metadata table row".to_string());
        }
        let slice = self
            .data
            .get(self.pos..end)
            .ok_or_else(|| "truncated metadata table row".to_string())?;
        self.pos = end;
        Ok(u16::from_le_bytes([slice[0], slice[1]]))
    }

    fn read_u32(&mut self) -> Result<u32, String> {
        let end = self
            .pos
            .checked_add(4)
            .ok_or_else(|| "metadata table offset overflow".to_string())?;
        if end > self.end {
            return Err("truncated metadata table row".to_string());
        }
        let slice = self
            .data
            .get(self.pos..end)
            .ok_or_else(|| "truncated metadata table row".to_string())?;
        self.pos = end;
        Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
    }

    fn read_index(&mut self, width: usize) -> Result<u32, String> {
        match width {
            2 => Ok(u32::from(self.read_u16()?)),
            4 => self.read_u32(),
            other => Err(format!("unsupported metadata index width {other}")),
        }
    }
}

enum RawField {
    U8,
    U16(u16),
    U32(u32),
    Idx(u32),
    Coded { tag: u32, row: u32 },
}

#[derive(Clone, Copy)]
struct CodedRef {
    tag: u32,
    row: u32,
}

fn expect_u16(fields: &[RawField], index: usize, context: &str) -> Result<u16, String> {
    match fields.get(index) {
        Some(RawField::U16(value)) => Ok(*value),
        _ => Err(format!("invalid {context} row layout")),
    }
}

fn expect_u32(fields: &[RawField], index: usize, context: &str) -> Result<u32, String> {
    match fields.get(index) {
        Some(RawField::U32(value)) => Ok(*value),
        _ => Err(format!("invalid {context} row layout")),
    }
}

fn expect_idx(fields: &[RawField], index: usize, context: &str) -> Result<u32, String> {
    match fields.get(index) {
        Some(RawField::Idx(value)) => Ok(*value),
        _ => Err(format!("invalid {context} row layout")),
    }
}

fn expect_coded(fields: &[RawField], index: usize, context: &str) -> Result<CodedRef, String> {
    match fields.get(index) {
        Some(RawField::Coded { tag, row }) => Ok(CodedRef {
            tag: *tag,
            row: *row,
        }),
        _ => Err(format!("invalid {context} row layout")),
    }
}

struct ModuleRow {
    generation: u16,
    name_idx: u32,
    mvid_idx: u32,
    enc_id_idx: u32,
    enc_base_id_idx: u32,
}

struct TypeRefRow {
    scope: CodedRef,
    name_idx: u32,
    namespace_idx: u32,
}

struct TypeDefRow {
    flags: u32,
    name_idx: u32,
    namespace_idx: u32,
    extends: CodedRef,
    field_list: u32,
    method_list: u32,
}

struct FieldRow {
    flags: u16,
    name_idx: u32,
    signature_idx: u32,
}

struct MethodRow {
    rva: u32,
    impl_flags: u16,
    flags: u16,
    name_idx: u32,
    signature_idx: u32,
    param_list: u32,
}

struct ParamRow {
    flags: u16,
    sequence: u16,
    name_idx: u32,
}

struct MemberRefRow {
    class: CodedRef,
    name_idx: u32,
    signature_idx: u32,
}

struct AssemblyRow {
    hash_algorithm_id: u32,
    major: u16,
    minor: u16,
    build: u16,
    revision: u16,
    flags: u32,
    public_key_idx: u32,
    name_idx: u32,
    culture_idx: u32,
}

struct AssemblyRefRow {
    major: u16,
    minor: u16,
    build: u16,
    revision: u16,
    flags: u32,
    public_key_or_token_idx: u32,
    name_idx: u32,
    culture_idx: u32,
    hash_value_idx: u32,
}

struct Heaps<'a> {
    strings: &'a [u8],
    guid: &'a [u8],
    blob: &'a [u8],
}

impl<'a> Heaps<'a> {
    fn string(&self, index: u32) -> Result<String, String> {
        if index == 0 {
            return Ok(String::new());
        }
        let index = index as usize;
        if index >= self.strings.len() {
            return Err(format!("metadata string index {index} is out of bounds"));
        }
        let rest = &self.strings[index..];
        let limit = rest.len().min(MAX_HEAP_STRING + 1);
        let Some(end) = rest[..limit].iter().position(|&byte| byte == 0) else {
            return Err("unterminated metadata string heap entry".to_string());
        };
        Ok(String::from_utf8_lossy(&rest[..end]).into_owned())
    }

    fn blob(&self, index: u32) -> Result<&'a [u8], String> {
        if index == 0 {
            return Ok(&[]);
        }
        let index = index as usize;
        if index >= self.blob.len() {
            return Err(format!("metadata blob index {index} is out of bounds"));
        }
        let (length, used) = decode_compressed_uint(self.blob, index)?;
        let length = length as usize;
        if length > MAX_BLOB_BYTES {
            return Err(format!(
                "metadata blob exceeds the {MAX_BLOB_BYTES} byte limit"
            ));
        }
        let start = index
            .checked_add(used)
            .ok_or_else(|| "metadata blob offset overflow".to_string())?;
        let end = start
            .checked_add(length)
            .ok_or_else(|| "metadata blob length overflow".to_string())?;
        self.blob
            .get(start..end)
            .ok_or_else(|| "truncated metadata blob entry".to_string())
    }

    fn guid(&self, index: u32) -> Result<Option<String>, String> {
        if index == 0 {
            return Ok(None);
        }
        let start = (index as usize)
            .checked_sub(1)
            .and_then(|offset| offset.checked_mul(16))
            .ok_or_else(|| "metadata GUID index overflow".to_string())?;
        let end = start
            .checked_add(16)
            .ok_or_else(|| "metadata GUID index overflow".to_string())?;
        let bytes = self
            .guid
            .get(start..end)
            .ok_or_else(|| format!("metadata GUID index {index} is out of bounds"))?;
        let d1 = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        let d2 = u16::from_le_bytes([bytes[4], bytes[5]]);
        let d3 = u16::from_le_bytes([bytes[6], bytes[7]]);
        Ok(Some(format!(
            "{d1:08x}-{d2:04x}-{d3:04x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
            bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15]
        )))
    }
}

fn decode_compressed_uint(bytes: &[u8], offset: usize) -> Result<(u32, usize), String> {
    let first = *bytes
        .get(offset)
        .ok_or_else(|| "truncated metadata compressed integer".to_string())?;
    if first & 0x80 == 0 {
        return Ok((u32::from(first), 1));
    }
    let read_at = |delta: usize| -> Result<u8, String> {
        let position = offset
            .checked_add(delta)
            .ok_or_else(|| "metadata compressed integer offset overflow".to_string())?;
        bytes
            .get(position)
            .copied()
            .ok_or_else(|| "truncated metadata compressed integer".to_string())
    };
    if first & 0xC0 == 0x80 {
        let second = read_at(1)?;
        let value = (u32::from(first & 0x3f) << 8) | u32::from(second);
        return Ok((value, 2));
    }
    if first & 0xE0 == 0xC0 {
        let second = read_at(1)?;
        let third = read_at(2)?;
        let fourth = read_at(3)?;
        let value = (u32::from(first & 0x1f) << 24)
            | (u32::from(second) << 16)
            | (u32::from(third) << 8)
            | u32::from(fourth);
        return Ok((value, 4));
    }
    Err("invalid metadata compressed integer leading byte".to_string())
}

fn blob_summary(bytes: &[u8]) -> Value {
    json!({
        "size": bytes.len(),
        "digest": hex_digest(bytes),
    })
}

fn sha1(data: &[u8]) -> [u8; 20] {
    let mut message = data.to_vec();
    let bit_len = (data.len() as u64).wrapping_mul(8);
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&bit_len.to_be_bytes());
    let mut h0: u32 = 0x6745_2301;
    let mut h1: u32 = 0xefcd_ab89;
    let mut h2: u32 = 0x98ba_dcfe;
    let mut h3: u32 = 0x1032_5476;
    let mut h4: u32 = 0xc3d2_e1f0;
    for chunk in message.as_chunks::<64>().0 {
        let mut w = [0u32; 80];
        for (index, word) in w.iter_mut().take(16).enumerate() {
            let base = index * 4;
            if let Some(bytes) = chunk.get(base..base + 4) {
                *word = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
            }
        }
        for index in 16..80 {
            let value = w[index - 3] ^ w[index - 8] ^ w[index - 14] ^ w[index - 16];
            w[index] = value.rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h0, h1, h2, h3, h4);
        for (index, &word) in w.iter().enumerate() {
            let (f, k) = match index {
                0..=19 => ((b & c) | ((!b) & d), 0x5a82_7999u32),
                20..=39 => (b ^ c ^ d, 0x6ed9_eba1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8f1b_bcdc),
                _ => (b ^ c ^ d, 0xca62_c1d6),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(word);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h0 = h0.wrapping_add(a);
        h1 = h1.wrapping_add(b);
        h2 = h2.wrapping_add(c);
        h3 = h3.wrapping_add(d);
        h4 = h4.wrapping_add(e);
    }
    let mut output = [0u8; 20];
    for (index, word) in [h0, h1, h2, h3, h4].iter().enumerate() {
        let bytes = word.to_be_bytes();
        if let Some(slot) = output.get_mut(index * 4..index * 4 + 4) {
            slot.copy_from_slice(&bytes);
        }
    }
    output
}

fn public_key_token(public_key: &[u8]) -> String {
    let hash = sha1(public_key);
    let mut token = [0u8; 8];
    for (index, slot) in token.iter_mut().enumerate() {
        *slot = hash[19 - index];
    }
    hex_bytes(&token)
}

#[derive(Default)]
struct TypeNames {
    type_refs: Vec<String>,
    type_defs: Vec<String>,
}

impl TypeNames {
    fn name(&self, table: usize, row: u32) -> Option<String> {
        if row == 0 {
            return None;
        }
        let index = (row as usize).checked_sub(1)?;
        match table {
            1 => self.type_refs.get(index).cloned(),
            2 => self.type_defs.get(index).cloned(),
            _ => None,
        }
    }
}

fn coded_ref_json(coded: CodedRef, kind: CodedKind, names: &TypeNames) -> Value {
    let table = kind.table_for_tag(coded.tag);
    let mut object = Map::new();
    object.insert("tag".to_string(), Value::from(coded.tag));
    object.insert("row".to_string(), Value::from(coded.row));
    if let Some(table_id) = table {
        object.insert(
            "table".to_string(),
            Value::String(table_name(table_id).to_string()),
        );
        if let Some(name) = names.name(table_id, coded.row) {
            object.insert("name".to_string(), Value::String(name));
        } else if coded.row != 0 && table_id == 27 {
            object.insert(
                "name".to_string(),
                Value::String(format!("TypeSpec#{}", coded.row)),
            );
        }
    } else {
        object.insert("table".to_string(), Value::Null);
    }
    Value::Object(object)
}

fn full_name(namespace: &str, name: &str) -> String {
    if namespace.is_empty() {
        name.to_string()
    } else if name.is_empty() {
        namespace.to_string()
    } else {
        format!("{namespace}.{name}")
    }
}

struct SignatureReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> SignatureReader<'a> {
    fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    fn u8(&mut self) -> Result<u8, String> {
        let value = *self
            .data
            .get(self.pos)
            .ok_or_else(|| "truncated metadata signature".to_string())?;
        self.pos += 1;
        Ok(value)
    }

    fn peek(&self) -> Option<u8> {
        self.data.get(self.pos).copied()
    }

    fn compressed_uint(&mut self) -> Result<u32, String> {
        let (value, used) = decode_compressed_uint(self.data, self.pos)?;
        self.pos = self
            .pos
            .checked_add(used)
            .ok_or_else(|| "signature offset overflow".to_string())?;
        Ok(value)
    }
}

fn resolve_signature_type(token: u32, names: &TypeNames, element: u8) -> String {
    let tag = token & 0x3;
    let row = token >> 2;
    let prefix = if element == 0x11 {
        "valuetype"
    } else {
        "class"
    };
    match tag {
        0 => {
            if let Some(name) = names.name(2, row) {
                format!("{prefix} {name}")
            } else {
                format!("{prefix} TypeDef#{row}")
            }
        }
        1 => {
            if let Some(name) = names.name(1, row) {
                format!("{prefix} {name}")
            } else {
                format!("{prefix} TypeRef#{row}")
            }
        }
        2 => format!("class TypeSpec#{row}"),
        _ => format!("class TypeDefOrRef#{token}"),
    }
}

fn read_signature_type(
    reader: &mut SignatureReader<'_>,
    names: &TypeNames,
    depth: usize,
) -> Result<String, String> {
    if depth > MAX_SIGNATURE_DEPTH {
        return Err("metadata signature nesting limit exceeded".to_string());
    }
    let element = reader.u8()?;
    match element {
        0x01 => Ok("void".to_string()),
        0x02 => Ok("bool".to_string()),
        0x03 => Ok("char".to_string()),
        0x04 => Ok("int8".to_string()),
        0x05 => Ok("uint8".to_string()),
        0x06 => Ok("int16".to_string()),
        0x07 => Ok("uint16".to_string()),
        0x08 => Ok("int32".to_string()),
        0x09 => Ok("uint32".to_string()),
        0x0a => Ok("int64".to_string()),
        0x0b => Ok("uint64".to_string()),
        0x0c => Ok("float32".to_string()),
        0x0d => Ok("float64".to_string()),
        0x0e => Ok("string".to_string()),
        0x0f => {
            let inner = read_signature_type(reader, names, depth + 1)?;
            Ok(format!("{inner}*"))
        }
        0x10 => {
            let inner = read_signature_type(reader, names, depth + 1)?;
            Ok(format!("{inner}&"))
        }
        0x11 | 0x12 => {
            let token = reader.compressed_uint()?;
            Ok(resolve_signature_type(token, names, element))
        }
        0x13 => {
            let number = reader.compressed_uint()?;
            Ok(format!("!{number}"))
        }
        0x14 => {
            let inner = read_signature_type(reader, names, depth + 1)?;
            let rank = reader.compressed_uint()?;
            let num_sizes = reader.compressed_uint()?;
            if num_sizes > MAX_SIGNATURE_GENERIC_ARGS as u32 {
                return Err("metadata array signature has too many sizes".to_string());
            }
            for _ in 0..num_sizes {
                let _ = reader.compressed_uint()?;
            }
            let num_lo = reader.compressed_uint()?;
            if num_lo > MAX_SIGNATURE_GENERIC_ARGS as u32 {
                return Err("metadata array signature has too many bounds".to_string());
            }
            for _ in 0..num_lo {
                let _ = reader.compressed_uint()?;
            }
            Ok(format!("{inner}[rank {rank}]"))
        }
        0x15 => {
            let class_or_value = reader.u8()?;
            if class_or_value != 0x11 && class_or_value != 0x12 {
                return Err("invalid generic instantiation signature".to_string());
            }
            let token = reader.compressed_uint()?;
            let base = resolve_signature_type(token, names, class_or_value);
            let count = reader.compressed_uint()?;
            if count > MAX_SIGNATURE_GENERIC_ARGS as u32 {
                return Err("generic signature has too many arguments".to_string());
            }
            let mut arguments = Vec::with_capacity(count as usize);
            for _ in 0..count {
                arguments.push(read_signature_type(reader, names, depth + 1)?);
            }
            Ok(format!("{base}<{}>", arguments.join(",")))
        }
        0x16 => Ok("typedbyref".to_string()),
        0x18 => Ok("intptr".to_string()),
        0x19 => Ok("uintptr".to_string()),
        0x1b => {
            let _fnptr = read_method_signature_internal(reader, names, depth + 1)?;
            Ok("fnptr".to_string())
        }
        0x1c => Ok("object".to_string()),
        0x1d => {
            let inner = read_signature_type(reader, names, depth + 1)?;
            Ok(format!("{inner}[]"))
        }
        0x1e => {
            let number = reader.compressed_uint()?;
            Ok(format!("!!{number}"))
        }
        0x1f | 0x20 => {
            let _modifier = reader.compressed_uint()?;
            read_signature_type(reader, names, depth + 1)
        }
        0x45 => read_signature_type(reader, names, depth + 1),
        0x21 => Ok("internal".to_string()),
        0x41 => Err("unexpected sentinel in type signature".to_string()),
        other => Err(format!("unsupported signature element type {other:#x}")),
    }
}

struct MethodSignature {
    calling_convention: u8,
    generic: bool,
    has_this: bool,
    explicit_this: bool,
    generic_param_count: usize,
    return_type: String,
    parameter_types: Vec<String>,
}

fn read_method_signature_internal(
    reader: &mut SignatureReader<'_>,
    names: &TypeNames,
    depth: usize,
) -> Result<MethodSignature, String> {
    if depth > MAX_SIGNATURE_DEPTH {
        return Err("metadata method signature nesting limit exceeded".to_string());
    }
    let header = reader.u8()?;
    let calling_convention = header & 0x0f;
    let generic = header & 0x10 != 0;
    let has_this = header & 0x20 != 0;
    let explicit_this = header & 0x40 != 0;
    let generic_param_count = if generic {
        reader.compressed_uint()? as usize
    } else {
        0
    };
    if generic_param_count > MAX_SIGNATURE_PARAMS {
        return Err("metadata generic parameter count exceeds limit".to_string());
    }
    let parameter_count = reader.compressed_uint()? as usize;
    if parameter_count > MAX_SIGNATURE_PARAMS {
        return Err("metadata parameter count exceeds limit".to_string());
    }
    let return_type = read_signature_type(reader, names, depth + 1)?;
    let mut parameter_types = Vec::with_capacity(parameter_count.min(64));
    let mut parsed = 0usize;
    let mut guard = 0usize;
    while parsed < parameter_count {
        guard += 1;
        if guard > MAX_SIGNATURE_PARAMS + 16 {
            return Err("metadata signature parameter loop limit exceeded".to_string());
        }
        if reader.peek() == Some(0x41) {
            let _ = reader.u8()?;
            continue;
        }
        parameter_types.push(read_signature_type(reader, names, depth + 1)?);
        parsed += 1;
    }
    Ok(MethodSignature {
        calling_convention,
        generic,
        has_this,
        explicit_this,
        generic_param_count,
        return_type,
        parameter_types,
    })
}

fn calling_convention_name(value: u8) -> String {
    match value {
        0 => "default".to_string(),
        1 => "c".to_string(),
        2 => "stdcall".to_string(),
        3 => "thiscall".to_string(),
        4 => "fastcall".to_string(),
        5 => "vararg".to_string(),
        6 => "unmanaged".to_string(),
        other => format!("unknown_{other}"),
    }
}

fn field_signature_json(blob: &[u8], names: &TypeNames) -> Value {
    let mut reader = SignatureReader { data: blob, pos: 0 };
    let decoded = (|| -> Result<(String, String), String> {
        let kind = reader.u8()?;
        if kind != 0x06 {
            return Err(format!("unsupported field signature kind {kind:#x}"));
        }
        let ty = read_signature_type(&mut reader, names, 0)?;
        if reader.remaining() != 0 {
            return Err("trailing bytes in field signature".to_string());
        }
        Ok(("field".to_string(), ty))
    })();
    let mut object = Map::new();
    object.insert("size".to_string(), Value::from(blob.len()));
    object.insert("digest".to_string(), Value::String(hex_digest(blob)));
    match decoded {
        Ok((kind, ty)) => {
            object.insert("kind".to_string(), Value::String(kind));
            object.insert("type".to_string(), Value::String(ty));
        }
        Err(error) => {
            object.insert("decode_error".to_string(), Value::String(error));
        }
    }
    Value::Object(object)
}

fn method_signature_json(blob: &[u8], names: &TypeNames) -> Value {
    let mut reader = SignatureReader { data: blob, pos: 0 };
    let decoded = (|| -> Result<MethodSignature, String> {
        let signature = read_method_signature_internal(&mut reader, names, 0)?;
        if reader.remaining() != 0 {
            return Err("trailing bytes in method signature".to_string());
        }
        Ok(signature)
    })();
    let mut object = Map::new();
    object.insert("size".to_string(), Value::from(blob.len()));
    object.insert("digest".to_string(), Value::String(hex_digest(blob)));
    match decoded {
        Ok(signature) => {
            object.insert("kind".to_string(), Value::String("method".to_string()));
            object.insert(
                "calling_convention".to_string(),
                Value::String(calling_convention_name(signature.calling_convention)),
            );
            object.insert("has_this".to_string(), Value::Bool(signature.has_this));
            object.insert(
                "explicit_this".to_string(),
                Value::Bool(signature.explicit_this),
            );
            object.insert("generic".to_string(), Value::Bool(signature.generic));
            object.insert(
                "generic_param_count".to_string(),
                Value::from(signature.generic_param_count),
            );
            object.insert(
                "param_count".to_string(),
                Value::from(signature.parameter_types.len()),
            );
            object.insert(
                "return_type".to_string(),
                Value::String(signature.return_type),
            );
            object.insert(
                "parameter_types".to_string(),
                Value::Array(
                    signature
                        .parameter_types
                        .into_iter()
                        .map(Value::String)
                        .collect(),
                ),
            );
        }
        Err(error) => {
            object.insert("decode_error".to_string(), Value::String(error));
        }
    }
    Value::Object(object)
}

fn member_ref_signature_json(blob: &[u8], names: &TypeNames) -> Value {
    if blob.first() == Some(&0x06) {
        field_signature_json(blob, names)
    } else {
        method_signature_json(blob, names)
    }
}

fn version_string(major: u16, minor: u16, build: u16, revision: u16) -> String {
    format!("{major}.{minor}.{build}.{revision}")
}

fn read_guid_field(heaps: &Heaps<'_>, index: u32) -> Result<Value, String> {
    Ok(heaps.guid(index)?.map(Value::String).unwrap_or(Value::Null))
}

fn assembly_public_key(
    heaps: &Heaps<'_>,
    index: u32,
    flags: u32,
    is_reference: bool,
) -> Result<(Value, Value), String> {
    let blob = heaps.blob(index)?;
    if blob.len() > MAX_PUBLIC_KEY_BYTES {
        return Err(format!(
            "public key blob exceeds {MAX_PUBLIC_KEY_BYTES} byte limit"
        ));
    }
    let summary = blob_summary(blob);
    let token = if blob.is_empty() {
        Value::Null
    } else if is_reference && flags & 0x0001 == 0 {
        if blob.len() == 8 {
            Value::String(hex_bytes(blob))
        } else {
            Value::Null
        }
    } else {
        Value::String(public_key_token(blob))
    };
    Ok((summary, token))
}

fn validate_list_start(start: u32, rows: usize, context: &str) -> Result<usize, String> {
    let normalized = if start == 0 { 1 } else { start as usize };
    if normalized > rows + 1 {
        return Err(format!("{context} {start} is out of table bounds"));
    }
    Ok(normalized)
}

fn range_ends(starts: &[u32], rows: usize, context: &str) -> Result<Vec<(usize, usize)>, String> {
    let mut normalized = Vec::with_capacity(starts.len());
    for &start in starts {
        normalized.push(validate_list_start(start, rows, context)?);
    }
    let mut ranges = Vec::with_capacity(starts.len());
    for index in 0..normalized.len() {
        let start = normalized[index];
        let next = normalized.get(index + 1).copied().unwrap_or(rows + 1);
        let end = if next < start {
            start
        } else {
            next.min(rows + 1)
        };
        ranges.push((start, end));
    }
    Ok(ranges)
}

/// Parse a .NET PE/CLI metadata file into a deterministic semantic model.
pub fn parse_dotnet_metadata(bytes: &[u8]) -> Result<Value, String> {
    let pe = parse_pe_cli(bytes)?;
    let root = parse_metadata_root(pe.metadata)?;

    let mut strings = &[][..];
    let mut user_strings = &[][..];
    let mut guid = &[][..];
    let mut blob = &[][..];
    let mut table_stream: Option<(&str, &[u8])> = None;
    for stream in &root.streams {
        match stream.name.as_str() {
            "#Strings" => strings = stream.data,
            "#US" => user_strings = stream.data,
            "#GUID" => guid = stream.data,
            "#Blob" => blob = stream.data,
            "#~" | "#-" => {
                if table_stream.is_some() {
                    return Err("CLI metadata has multiple table streams".to_string());
                }
                table_stream = Some((stream.name.as_str(), stream.data));
            }
            _ => {}
        }
    }
    let (table_stream_name, table_stream_data) =
        table_stream.ok_or_else(|| "CLI metadata has no #~ or #- table stream".to_string())?;
    let tables = TableLayout::parse(table_stream_name.to_string(), table_stream_data)?;
    let heaps = Heaps {
        strings,
        guid,
        blob,
    };

    // Decode raw rows for the key tables.
    let module_rows: Vec<ModuleRow> = tables.parse_rows(0, |fields| {
        Ok(ModuleRow {
            generation: expect_u16(fields, 0, "Module")?,
            name_idx: expect_idx(fields, 1, "Module")?,
            mvid_idx: expect_idx(fields, 2, "Module")?,
            enc_id_idx: expect_idx(fields, 3, "Module")?,
            enc_base_id_idx: expect_idx(fields, 4, "Module")?,
        })
    })?;
    if module_rows.len() > 1 {
        return Err("CLI metadata Module table has duplicate rows".to_string());
    }
    let type_ref_rows: Vec<TypeRefRow> = tables.parse_rows(1, |fields| {
        Ok(TypeRefRow {
            scope: expect_coded(fields, 0, "TypeRef")?,
            name_idx: expect_idx(fields, 1, "TypeRef")?,
            namespace_idx: expect_idx(fields, 2, "TypeRef")?,
        })
    })?;
    let type_def_rows: Vec<TypeDefRow> = tables.parse_rows(2, |fields| {
        Ok(TypeDefRow {
            flags: expect_u32(fields, 0, "TypeDef")?,
            name_idx: expect_idx(fields, 1, "TypeDef")?,
            namespace_idx: expect_idx(fields, 2, "TypeDef")?,
            extends: expect_coded(fields, 3, "TypeDef")?,
            field_list: expect_idx(fields, 4, "TypeDef")?,
            method_list: expect_idx(fields, 5, "TypeDef")?,
        })
    })?;
    let field_rows: Vec<FieldRow> = tables.parse_rows(4, |fields| {
        Ok(FieldRow {
            flags: expect_u16(fields, 0, "Field")?,
            name_idx: expect_idx(fields, 1, "Field")?,
            signature_idx: expect_idx(fields, 2, "Field")?,
        })
    })?;
    let method_rows: Vec<MethodRow> = tables.parse_rows(6, |fields| {
        Ok(MethodRow {
            rva: expect_u32(fields, 0, "MethodDef")?,
            impl_flags: expect_u16(fields, 1, "MethodDef")?,
            flags: expect_u16(fields, 2, "MethodDef")?,
            name_idx: expect_idx(fields, 3, "MethodDef")?,
            signature_idx: expect_idx(fields, 4, "MethodDef")?,
            param_list: expect_idx(fields, 5, "MethodDef")?,
        })
    })?;
    let param_rows: Vec<ParamRow> = tables.parse_rows(8, |fields| {
        Ok(ParamRow {
            flags: expect_u16(fields, 0, "Param")?,
            sequence: expect_u16(fields, 1, "Param")?,
            name_idx: expect_idx(fields, 2, "Param")?,
        })
    })?;
    let member_ref_rows: Vec<MemberRefRow> = tables.parse_rows(10, |fields| {
        Ok(MemberRefRow {
            class: expect_coded(fields, 0, "MemberRef")?,
            name_idx: expect_idx(fields, 1, "MemberRef")?,
            signature_idx: expect_idx(fields, 2, "MemberRef")?,
        })
    })?;
    let assembly_rows: Vec<AssemblyRow> = tables.parse_rows(32, |fields| {
        Ok(AssemblyRow {
            hash_algorithm_id: expect_u32(fields, 0, "Assembly")?,
            major: expect_u16(fields, 1, "Assembly")?,
            minor: expect_u16(fields, 2, "Assembly")?,
            build: expect_u16(fields, 3, "Assembly")?,
            revision: expect_u16(fields, 4, "Assembly")?,
            flags: expect_u32(fields, 5, "Assembly")?,
            public_key_idx: expect_idx(fields, 6, "Assembly")?,
            name_idx: expect_idx(fields, 7, "Assembly")?,
            culture_idx: expect_idx(fields, 8, "Assembly")?,
        })
    })?;
    if assembly_rows.len() > 1 {
        return Err("CLI metadata Assembly table has duplicate rows".to_string());
    }
    let assembly_ref_rows: Vec<AssemblyRefRow> = tables.parse_rows(35, |fields| {
        Ok(AssemblyRefRow {
            major: expect_u16(fields, 0, "AssemblyRef")?,
            minor: expect_u16(fields, 1, "AssemblyRef")?,
            build: expect_u16(fields, 2, "AssemblyRef")?,
            revision: expect_u16(fields, 3, "AssemblyRef")?,
            flags: expect_u32(fields, 4, "AssemblyRef")?,
            public_key_or_token_idx: expect_idx(fields, 5, "AssemblyRef")?,
            name_idx: expect_idx(fields, 6, "AssemblyRef")?,
            culture_idx: expect_idx(fields, 7, "AssemblyRef")?,
            hash_value_idx: expect_idx(fields, 8, "AssemblyRef")?,
        })
    })?;

    // Build type name lookup tables first (used by signatures and coded refs).
    let mut names = TypeNames::default();
    let mut type_refs_json = Vec::with_capacity(type_ref_rows.len());
    for (index, row) in type_ref_rows.iter().enumerate() {
        let namespace = heaps.string(row.namespace_idx)?;
        let name = heaps.string(row.name_idx)?;
        let full = full_name(&namespace, &name);
        names.type_refs.push(full.clone());
        type_refs_json.push(json!({
            "row": index + 1,
            "namespace": namespace,
            "name": name,
            "full_name": full,
            "resolution_scope": coded_ref_json(row.scope, CodedKind::ResolutionScope, &names),
        }));
    }
    let mut type_def_names = Vec::with_capacity(type_def_rows.len());
    for row in &type_def_rows {
        let namespace = heaps.string(row.namespace_idx)?;
        let name = heaps.string(row.name_idx)?;
        type_def_names.push((namespace, name));
    }
    for (namespace, name) in &type_def_names {
        names.type_defs.push(full_name(namespace, name));
    }

    let module_json = if let Some(row) = module_rows.first() {
        json!({
            "row": 1,
            "generation": row.generation,
            "name": heaps.string(row.name_idx)?,
            "mvid": read_guid_field(&heaps, row.mvid_idx)?,
            "enc_id": read_guid_field(&heaps, row.enc_id_idx)?,
            "enc_base_id": read_guid_field(&heaps, row.enc_base_id_idx)?,
        })
    } else {
        Value::Null
    };

    let assembly_json = if let Some(row) = assembly_rows.first() {
        let (public_key, token) =
            assembly_public_key(&heaps, row.public_key_idx, row.flags, false)?;
        json!({
            "hash_algorithm_id": row.hash_algorithm_id,
            "version": version_string(row.major, row.minor, row.build, row.revision),
            "flags": row.flags,
            "public_key": public_key,
            "public_key_token": token,
            "name": heaps.string(row.name_idx)?,
            "culture": heaps.string(row.culture_idx)?,
        })
    } else {
        Value::Null
    };

    let mut assembly_refs_json = Vec::with_capacity(assembly_ref_rows.len());
    for (index, row) in assembly_ref_rows.iter().enumerate() {
        let (public_key_or_token, token) =
            assembly_public_key(&heaps, row.public_key_or_token_idx, row.flags, true)?;
        assembly_refs_json.push(json!({
            "row": index + 1,
            "version": version_string(row.major, row.minor, row.build, row.revision),
            "flags": row.flags,
            "public_key_or_token": public_key_or_token,
            "public_key_token": token,
            "name": heaps.string(row.name_idx)?,
            "culture": heaps.string(row.culture_idx)?,
            "hash_value": blob_summary(heaps.blob(row.hash_value_idx)?),
        }));
    }

    // TypeDef list ranges, field/method owner maps.
    let field_starts: Vec<u32> = type_def_rows.iter().map(|row| row.field_list).collect();
    let method_starts: Vec<u32> = type_def_rows.iter().map(|row| row.method_list).collect();
    let field_ranges = range_ends(&field_starts, field_rows.len(), "TypeDef field list")?;
    let method_ranges = range_ends(&method_starts, method_rows.len(), "TypeDef method list")?;
    let mut field_owners: Vec<Option<String>> = vec![None; field_rows.len()];
    for (type_index, &(start, end)) in field_ranges.iter().enumerate() {
        if let Some(owner) = names.type_defs.get(type_index) {
            for row in start..=end.saturating_sub(1) {
                if let Some(slot) = field_owners.get_mut(row.saturating_sub(1)) {
                    *slot = Some(owner.clone());
                }
            }
        }
    }
    let mut method_owners: Vec<Option<String>> = vec![None; method_rows.len()];
    for (type_index, &(start, end)) in method_ranges.iter().enumerate() {
        if let Some(owner) = names.type_defs.get(type_index) {
            for row in start..=end.saturating_sub(1) {
                if let Some(slot) = method_owners.get_mut(row.saturating_sub(1)) {
                    *slot = Some(owner.clone());
                }
            }
        }
    }

    let mut types_json = Vec::with_capacity(type_def_rows.len());
    for (index, row) in type_def_rows.iter().enumerate() {
        let (namespace, name) = type_def_names
            .get(index)
            .cloned()
            .unwrap_or_else(|| (String::new(), String::new()));
        let full = full_name(&namespace, &name);
        let (field_start, field_end) = field_ranges.get(index).copied().unwrap_or((1, 1));
        let (method_start, method_end) = method_ranges.get(index).copied().unwrap_or((1, 1));
        types_json.push(json!({
            "row": index + 1,
            "namespace": namespace,
            "name": name,
            "full_name": full,
            "flags": row.flags,
            "extends": coded_ref_json(row.extends, CodedKind::TypeDefOrRef, &names),
            "field_list": row.field_list,
            "field_count": field_end.saturating_sub(field_start),
            "method_list": row.method_list,
            "method_count": method_end.saturating_sub(method_start),
        }));
    }

    let mut fields_json = Vec::with_capacity(field_rows.len());
    for (index, row) in field_rows.iter().enumerate() {
        let name = heaps.string(row.name_idx)?;
        let blob = heaps.blob(row.signature_idx)?;
        fields_json.push(json!({
            "row": index + 1,
            "owner": field_owners.get(index).cloned().flatten(),
            "flags": row.flags,
            "name": name,
            "signature": field_signature_json(blob, &names),
        }));
    }

    let param_starts: Vec<u32> = method_rows.iter().map(|row| row.param_list).collect();
    let param_ranges = range_ends(&param_starts, param_rows.len(), "MethodDef param list")?;
    let mut params_json = Vec::with_capacity(param_rows.len());
    for (index, row) in param_rows.iter().enumerate() {
        params_json.push(json!({
            "row": index + 1,
            "flags": row.flags,
            "sequence": row.sequence,
            "name": heaps.string(row.name_idx)?,
        }));
    }

    let mut methods_json = Vec::with_capacity(method_rows.len());
    for (index, row) in method_rows.iter().enumerate() {
        let name = heaps.string(row.name_idx)?;
        let blob = heaps.blob(row.signature_idx)?;
        let (param_start, param_end) = param_ranges.get(index).copied().unwrap_or((1, 1));
        let mut parameters = Vec::new();
        for param_index in param_start..param_end {
            let Some(param) = param_rows.get(param_index.saturating_sub(1)) else {
                break;
            };
            parameters.push(json!({
                "row": param_index,
                "flags": param.flags,
                "sequence": param.sequence,
                "name": heaps.string(param.name_idx)?,
            }));
        }
        methods_json.push(json!({
            "row": index + 1,
            "owner": method_owners.get(index).cloned().flatten(),
            "rva": row.rva,
            "impl_flags": row.impl_flags,
            "flags": row.flags,
            "name": name,
            "signature": method_signature_json(blob, &names),
            "param_list": row.param_list,
            "parameters": parameters,
        }));
    }

    let mut member_refs_json = Vec::with_capacity(member_ref_rows.len());
    for (index, row) in member_ref_rows.iter().enumerate() {
        let name = heaps.string(row.name_idx)?;
        let blob = heaps.blob(row.signature_idx)?;
        member_refs_json.push(json!({
            "row": index + 1,
            "class": coded_ref_json(row.class, CodedKind::MemberRefParent, &names),
            "name": name,
            "signature": member_ref_signature_json(blob, &names),
        }));
    }

    let custom_attribute_count = tables.rows.get(12).copied().unwrap_or(0);
    let custom_attribute_digest = tables
        .table_slice(12)
        .map(hex_digest)
        .unwrap_or_else(|| hex_digest(&[]));
    let custom_attributes_json = json!({
        "count": custom_attribute_count,
        "digest": custom_attribute_digest,
    });

    let mut table_list = Vec::with_capacity(tables.present_order.len());
    for &table in &tables.present_order {
        let decoded = matches!(table, 0 | 1 | 2 | 4 | 6 | 8 | 10 | 32 | 35 | 12);
        table_list.push(json!({
            "id": table,
            "name": table_name(table),
            "rows": tables.rows[table],
            "row_size": tables.row_sizes[table],
            "decoded": decoded,
        }));
    }

    let mut streams_json = Vec::with_capacity(root.streams.len());
    for stream in &root.streams {
        streams_json.push(json!({
            "name": stream.name,
            "offset": stream.offset,
            "size": stream.size,
            "digest": hex_digest(stream.data),
        }));
    }

    let mut heaps_json = Map::new();
    heaps_json.insert("strings_size".to_string(), Value::from(strings.len()));
    heaps_json.insert(
        "user_strings_size".to_string(),
        Value::from(user_strings.len()),
    );
    heaps_json.insert("guid_size".to_string(), Value::from(guid.len()));
    heaps_json.insert("blob_size".to_string(), Value::from(blob.len()));

    let mut digests = Map::new();
    digests.insert(
        "metadata".to_string(),
        Value::String(hex_digest(pe.metadata)),
    );
    digests.insert(
        "table_stream".to_string(),
        Value::String(hex_digest(table_stream_data)),
    );
    for (label, value) in [
        ("type_refs", Value::Array(type_refs_json.clone())),
        ("types", Value::Array(types_json.clone())),
        ("fields", Value::Array(fields_json.clone())),
        ("methods", Value::Array(methods_json.clone())),
        ("params", Value::Array(params_json.clone())),
        ("member_refs", Value::Array(member_refs_json.clone())),
        ("assembly_refs", Value::Array(assembly_refs_json.clone())),
    ] {
        let encoded = serde_json::to_vec(&value)
            .map_err(|error| format!("failed to serialize {label} digest input: {error}"))?;
        digests.insert(label.to_string(), Value::String(hex_digest(&encoded)));
    }

    let mut root_json = Map::new();
    root_json.insert(
        "format".to_string(),
        Value::String("dotnet-metadata".to_string()),
    );
    root_json.insert(
        "pe".to_string(),
        json!({
            "machine": pe.machine,
            "pe32_plus": pe.pe32_plus,
            "cli_header_size": pe.cli_header_size,
            "runtime_major": pe.runtime_major,
            "runtime_minor": pe.runtime_minor,
            "cli_flags": pe.cli_flags,
            "entry_point_token": pe.entry_point_token,
            "metadata_rva": pe.metadata_rva,
            "metadata_size": pe.metadata_size,
        }),
    );
    root_json.insert(
        "metadata_version".to_string(),
        Value::String(root.version.clone()),
    );
    root_json.insert(
        "metadata_root_version".to_string(),
        Value::String(format!("{}.{}", root.major, root.minor)),
    );
    root_json.insert("metadata_flags".to_string(), Value::from(root.flags));
    root_json.insert("streams".to_string(), Value::Array(streams_json));
    root_json.insert(
        "table_stream".to_string(),
        Value::String(tables.name.clone()),
    );
    root_json.insert(
        "table_stream_trailing_bytes".to_string(),
        Value::from(tables.trailing_bytes),
    );
    root_json.insert(
        "table_stream_version".to_string(),
        Value::String(format!("{}.{}", tables.major, tables.minor)),
    );
    root_json.insert("heap_sizes".to_string(), Value::from(tables.heap_sizes));
    root_json.insert(
        "valid_mask".to_string(),
        Value::String(format!("0x{:016x}", tables.valid)),
    );
    root_json.insert(
        "sorted_mask".to_string(),
        Value::String(format!("0x{:016x}", tables.sorted)),
    );
    root_json.insert("tables".to_string(), Value::Array(table_list));
    root_json.insert("module".to_string(), module_json);
    root_json.insert("assembly".to_string(), assembly_json);
    root_json.insert(
        "assembly_refs".to_string(),
        Value::Array(assembly_refs_json),
    );
    root_json.insert("type_refs".to_string(), Value::Array(type_refs_json));
    root_json.insert("types".to_string(), Value::Array(types_json));
    root_json.insert("fields".to_string(), Value::Array(fields_json));
    root_json.insert("methods".to_string(), Value::Array(methods_json));
    root_json.insert("params".to_string(), Value::Array(params_json));
    root_json.insert("member_refs".to_string(), Value::Array(member_refs_json));
    root_json.insert("custom_attributes".to_string(), custom_attributes_json);
    root_json.insert("heaps".to_string(), Value::Object(heaps_json));
    root_json.insert("digests".to_string(), Value::Object(digests));
    Ok(Value::Object(root_json))
}

#[cfg(test)]
#[path = "../../tests/unit/diff/dotnet.rs"]
mod tests;
