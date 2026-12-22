use object::read::coff::CoffHeader;
use object::read::macho::{LoadCommandIterator, LoadCommandVariant, MachHeader};
use object::read::pe::{
    ImageNtHeaders, ImageOptionalHeader, ResourceDirectory, ResourceDirectoryEntryData,
    ResourceDirectoryTable, ResourceNameOrId, SectionTable,
};
use object::{
    Endianness, ExportFlags, ExportTarget, FileFlags, ImportFlags, LittleEndian as LE,
    NameOrOrdinal, Object, ObjectSection, ObjectSegment, ObjectSymbol, SectionFlags, SegmentFlags,
    SymbolKind, SymbolScope,
};
use serde_json::{Map, Value, json};
use std::cmp::Ordering;
use std::collections::BTreeMap;

const MAX_SECTIONS: usize = 2_000;
const MAX_SEGMENTS: usize = 2_000;
const MAX_SYMBOLS: usize = 5_000;
const MAX_IMPORTS: usize = 5_000;
const MAX_EXPORTS: usize = 5_000;
const MAX_RESOURCES: usize = 2_048;
const MAX_RESOURCE_NODES: usize = 16_384;
const MAX_RESOURCE_DEPTH: usize = 8;
const MAX_PROGRAM_HEADERS: usize = 2_000;

pub fn parse_executable(bytes: &[u8]) -> Result<Value, String> {
    if let Some(result) = parse_fat_executable(bytes) {
        return result;
    }
    parse_thin_executable(bytes)
}

fn parse_fat_executable(bytes: &[u8]) -> Option<Result<Value, String>> {
    let magic = bytes.get(0..4)?;
    let (is_64, little_endian) = match magic {
        [0xca, 0xfe, 0xba, 0xbe] => (false, false),
        [0xca, 0xfe, 0xba, 0xbf] => (true, false),
        [0xbe, 0xba, 0xfe, 0xca] => (false, true),
        [0xbf, 0xba, 0xfe, 0xca] => (true, true),
        _ => return None,
    };
    Some(parse_fat_inner(bytes, is_64, little_endian))
}

fn parse_fat_inner(bytes: &[u8], is_64: bool, little_endian: bool) -> Result<Value, String> {
    if bytes.len() < 8 {
        return Err("truncated fat Mach-O header".to_string());
    }
    let count = read_u32_from(&bytes[4..8], little_endian) as usize;
    if count == 0 || count > 64 {
        return Err(format!("invalid fat Mach-O architecture count: {count}"));
    }
    let entry_size = if is_64 { 32 } else { 20 };
    let table_end = 8usize
        .checked_add(count.saturating_mul(entry_size))
        .ok_or_else(|| "fat Mach-O table overflow".to_string())?;
    if table_end > bytes.len() {
        return Err("truncated fat Mach-O table".to_string());
    }

    let mut architectures = Vec::with_capacity(count);
    for index in 0..count {
        let entry = &bytes[8 + index * entry_size..8 + (index + 1) * entry_size];
        let cputype = read_u32_from(&entry[0..4], little_endian);
        let cpusubtype = read_u32_from(&entry[4..8], little_endian);
        let (offset, size) = if is_64 {
            let offset = read_u64_from(&entry[8..16], little_endian);
            let size = read_u64_from(&entry[16..24], little_endian);
            (offset, size)
        } else {
            (
                u64::from(read_u32_from(&entry[8..12], little_endian)),
                u64::from(read_u32_from(&entry[12..16], little_endian)),
            )
        };
        let align_power = if is_64 {
            read_u32_from(&entry[24..28], little_endian)
        } else {
            read_u32_from(&entry[16..20], little_endian)
        };
        let offset =
            usize::try_from(offset).map_err(|_| "fat Mach-O offset overflow".to_string())?;
        let size = usize::try_from(size).map_err(|_| "fat Mach-O size overflow".to_string())?;
        let slice = offset
            .checked_add(size)
            .and_then(|end| bytes.get(offset..end))
            .ok_or_else(|| format!("fat Mach-O slice {index} is out of range"))?;
        let mut value = match parse_thin_executable(slice) {
            Ok(value) => value,
            Err(error) => json!({
                "error": error,
                "offset": offset,
                "size": size,
            }),
        };
        if let Some(object) = value.as_object_mut() {
            object.insert("offset".to_string(), json!(offset));
            object.insert("size".to_string(), json!(size));
            object.insert("align_power".to_string(), json!(align_power));
            object.insert("cpu_type".to_string(), json!(cputype));
            object.insert("cpu_subtype".to_string(), json!(cpusubtype));
        }
        architectures.push(value);
    }

    Ok(json!({
        "format": "mach-o-fat",
        "architecture_count": count,
        "architectures": architectures,
    }))
}

#[derive(Debug, PartialEq, Eq)]
struct ExportRecord {
    name: String,
    target: &'static str,
    address: Option<u64>,
    value: Option<u64>,
    offset: Option<u64>,
    resolver: Option<u64>,
    stub: Option<u64>,
    library: Option<String>,
    reexport: Option<String>,
    reexport_ordinal: Option<u64>,
    ordinal: Option<u64>,
    version: Option<String>,
    version_hidden: bool,
    weak: bool,
}

fn export_flags_rank(version_hidden: bool, weak: bool) -> u8 {
    match (version_hidden, weak) {
        (true, true) => 0,
        (true, false) => 1,
        (false, true) => 2,
        (false, false) => 3,
    }
}

impl Ord for ExportRecord {
    fn cmp(&self, other: &Self) -> Ordering {
        self.name
            .cmp(&other.name)
            .then(self.target.cmp(other.target))
            .then(self.address.cmp(&other.address))
            .then(self.value.cmp(&other.value))
            .then(self.offset.cmp(&other.offset))
            .then(self.resolver.cmp(&other.resolver))
            .then(self.stub.cmp(&other.stub))
            .then(self.library.as_deref().cmp(&other.library.as_deref()))
            .then(self.reexport.as_deref().cmp(&other.reexport.as_deref()))
            .then(self.reexport_ordinal.cmp(&other.reexport_ordinal))
            .then(self.ordinal.cmp(&other.ordinal))
            .then(self.version.as_deref().cmp(&other.version.as_deref()))
            .then(
                export_flags_rank(self.version_hidden, self.weak)
                    .cmp(&export_flags_rank(other.version_hidden, other.weak)),
            )
    }
}

impl PartialOrd for ExportRecord {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl ExportRecord {
    fn into_value(self) -> Value {
        let mut object = Map::new();
        object.insert("name".to_string(), Value::String(self.name));
        object.insert("target".to_string(), Value::String(self.target.to_string()));
        if let Some(address) = self.address {
            object.insert("address".to_string(), Value::from(address));
        }
        if let Some(value) = self.value {
            object.insert("value".to_string(), Value::from(value));
        }
        if let Some(offset) = self.offset {
            object.insert("offset".to_string(), Value::from(offset));
        }
        if let Some(resolver) = self.resolver {
            object.insert("resolver".to_string(), Value::from(resolver));
        }
        if let Some(stub) = self.stub {
            object.insert("stub".to_string(), Value::from(stub));
        }
        if let Some(library) = self.library {
            object.insert("library".to_string(), Value::String(library));
        }
        if let Some(reexport) = self.reexport {
            object.insert("reexport".to_string(), Value::String(reexport));
        }
        if let Some(ordinal) = self.reexport_ordinal {
            object.insert("reexport_ordinal".to_string(), Value::from(ordinal));
        }
        if let Some(ordinal) = self.ordinal {
            object.insert("ordinal".to_string(), Value::from(ordinal));
        }
        if let Some(version) = self.version {
            object.insert("version".to_string(), Value::String(version));
        }
        if self.version_hidden {
            object.insert("version_hidden".to_string(), Value::Bool(true));
        }
        if self.weak {
            object.insert("weak".to_string(), Value::Bool(true));
        }
        Value::Object(object)
    }
}

fn parse_thin_executable(bytes: &[u8]) -> Result<Value, String> {
    let file = object::File::parse(bytes).map_err(|error| error.to_string())?;
    let format = format!("{:?}", file.format()).to_ascii_lowercase();

    let architecture = format!("{:?}", file.architecture());
    let mut root = Map::new();
    root.insert("format".to_string(), Value::String(format.clone()));
    root.insert(
        "architecture".to_string(),
        Value::String(architecture.clone()),
    );
    root.insert(
        "endianness".to_string(),
        Value::String(
            if file.is_little_endian() {
                "little"
            } else {
                "big"
            }
            .to_string(),
        ),
    );
    root.insert(
        "kind".to_string(),
        Value::String(format!("{:?}", file.kind())),
    );
    root.insert("entry".to_string(), Value::from(file.entry()));
    root.insert("is_64".to_string(), Value::Bool(file.is_64()));
    if let Some(sub_architecture) = file.sub_architecture() {
        root.insert(
            "sub_architecture".to_string(),
            Value::String(format!("{sub_architecture:?}")),
        );
    }
    if let Ok(Some(build_id)) = file.build_id() {
        root.insert("build_id".to_string(), Value::String(hex_bytes(build_id)));
    }
    if let Ok(Some((name, crc32))) = file.gnu_debuglink() {
        root.insert(
            "debuglink".to_string(),
            json!({
                "name": String::from_utf8_lossy(name),
                "crc32": crc32,
            }),
        );
    }
    if let Ok(Some((name, build_id))) = file.gnu_debugaltlink() {
        root.insert(
            "debugaltlink".to_string(),
            json!({
                "name": String::from_utf8_lossy(name),
                "build_id": hex_bytes(build_id),
            }),
        );
    }
    if let Ok(Some(uuid)) = file.mach_uuid() {
        root.insert("uuid".to_string(), Value::String(format_uuid(&uuid)));
    }
    if let Ok(Some(pdb)) = file.pdb_info() {
        root.insert(
            "pdb".to_string(),
            json!({
                "path": String::from_utf8_lossy(pdb.path()),
                "guid": hex_bytes(&pdb.guid()),
                "age": pdb.age(),
            }),
        );
    }

    let mut sections: Vec<Value> = file
        .sections()
        .map(|section| {
            let name = section.name().unwrap_or("<invalid>").to_string();
            let data = section.data().unwrap_or_default();
            let (offset, file_size) = section.file_range().unwrap_or((0, 0));
            let mut object = Map::new();
            object.insert("name".to_string(), Value::String(name));
            object.insert("address".to_string(), Value::from(section.address()));
            object.insert("offset".to_string(), Value::from(offset));
            object.insert("file_size".to_string(), Value::from(file_size));
            object.insert("size".to_string(), Value::from(section.size()));
            object.insert("align".to_string(), Value::from(section.align()));
            object.insert(
                "kind".to_string(),
                Value::String(format!("{:?}", section.kind())),
            );
            object.insert("flags".to_string(), section_flags_value(section.flags()));
            object.insert(
                "digest".to_string(),
                Value::String(format!("{:016x}", digest64(data))),
            );
            if let Some(segment) = section.segment_name().ok().flatten() {
                object.insert("segment".to_string(), Value::String(segment.to_string()));
            }
            Value::Object(object)
        })
        .collect();
    sections.sort_by(|left, right| {
        left["name"]
            .as_str()
            .cmp(&right["name"].as_str())
            .then(left["address"].as_u64().cmp(&right["address"].as_u64()))
            .then(left["offset"].as_u64().cmp(&right["offset"].as_u64()))
            .then(left["size"].as_u64().cmp(&right["size"].as_u64()))
            .then(left["kind"].as_str().cmp(&right["kind"].as_str()))
            .then(left["digest"].as_str().cmp(&right["digest"].as_str()))
    });
    let sections_truncated = sections.len() > MAX_SECTIONS;
    sections.truncate(MAX_SECTIONS);
    root.insert("sections".to_string(), Value::Array(sections));
    root.insert(
        "sections_truncated".to_string(),
        Value::Bool(sections_truncated),
    );

    if format == "elf" || format == "macho" {
        let mut segments: Vec<Value> = file
            .segments()
            .map(|segment| {
                let data = segment.data().unwrap_or_default();
                let (offset, file_size) = segment.file_range();
                let permissions = segment.permissions();
                let mut object = Map::new();
                object.insert(
                    "name".to_string(),
                    Value::String(segment.name().ok().flatten().unwrap_or("").to_string()),
                );
                object.insert("address".to_string(), Value::from(segment.address()));
                object.insert("size".to_string(), Value::from(segment.size()));
                object.insert("align".to_string(), Value::from(segment.align()));
                object.insert("offset".to_string(), Value::from(offset));
                object.insert("file_size".to_string(), Value::from(file_size));
                object.insert(
                    "permissions".to_string(),
                    Value::String(permissions_text(
                        permissions.readable(),
                        permissions.writable(),
                        permissions.executable(),
                    )),
                );
                object.insert("flags".to_string(), segment_flags_value(segment.flags()));
                object.insert(
                    "digest".to_string(),
                    Value::String(format!("{:016x}", digest64(data))),
                );
                Value::Object(object)
            })
            .collect();
        segments.sort_by(|left, right| {
            left["name"]
                .as_str()
                .cmp(&right["name"].as_str())
                .then(left["address"].as_u64().cmp(&right["address"].as_u64()))
                .then(left["offset"].as_u64().cmp(&right["offset"].as_u64()))
                .then(left["size"].as_u64().cmp(&right["size"].as_u64()))
                .then(left["digest"].as_str().cmp(&right["digest"].as_str()))
        });
        let segments_truncated = segments.len() > MAX_SEGMENTS;
        segments.truncate(MAX_SEGMENTS);
        root.insert("segments".to_string(), Value::Array(segments));
        root.insert(
            "segments_truncated".to_string(),
            Value::Bool(segments_truncated),
        );
    }

    let mut symbols: Vec<Value> = file
        .symbols()
        .filter_map(|symbol| {
            let name = symbol.name().unwrap_or("").to_string();
            if name.is_empty() && symbol.address() == 0 {
                return None;
            }
            Some(json!({
                "name": name,
                "architecture": architecture.clone(),
                "address": symbol.address(),
                "size": symbol.size(),
                "kind": symbol_kind_label(symbol.kind()),
                "scope": symbol_scope_label(symbol.scope()),
                "undefined": symbol.is_undefined(),
                "weak": symbol.is_weak(),
            }))
        })
        .collect();
    symbols.sort_by(|left, right| {
        left["name"]
            .as_str()
            .cmp(&right["name"].as_str())
            .then(left["address"].as_u64().cmp(&right["address"].as_u64()))
            .then(left["size"].as_u64().cmp(&right["size"].as_u64()))
            .then(left["kind"].as_str().cmp(&right["kind"].as_str()))
            .then(left["scope"].as_str().cmp(&right["scope"].as_str()))
            .then(
                left["undefined"]
                    .as_bool()
                    .cmp(&right["undefined"].as_bool()),
            )
            .then(left["weak"].as_bool().cmp(&right["weak"].as_bool()))
    });
    let symbols_truncated = symbols.len() > MAX_SYMBOLS;
    symbols.truncate(MAX_SYMBOLS);
    root.insert("symbols".to_string(), Value::Array(symbols));
    root.insert(
        "symbols_truncated".to_string(),
        Value::Bool(symbols_truncated),
    );

    let mut imports: Vec<Value> = Vec::new();
    if let Ok(iterator) = file.imports() {
        for import in iterator.flatten() {
            let mut object = Map::new();
            object.insert(
                "library".to_string(),
                Value::String(String::from_utf8_lossy(import.library()).into_owned()),
            );
            object.insert("name".to_string(), Value::String(import_name(&import)));
            if import.is_weak() {
                object.insert("weak".to_string(), Value::Bool(true));
            }
            match import.flags() {
                ImportFlags::Elf {
                    version: Some(version),
                    ..
                } => {
                    object.insert(
                        "version".to_string(),
                        Value::String(String::from_utf8_lossy(version).into_owned()),
                    );
                }
                ImportFlags::Pe { delay: true } => {
                    object.insert("delay".to_string(), Value::Bool(true));
                }
                _ => {}
            }
            imports.push(Value::Object(object));
        }
    }
    imports.sort_by(|left, right| {
        left["library"]
            .as_str()
            .cmp(&right["library"].as_str())
            .then(left["name"].as_str().cmp(&right["name"].as_str()))
            .then(left["version"].as_str().cmp(&right["version"].as_str()))
            .then(left["weak"].as_bool().cmp(&right["weak"].as_bool()))
            .then(left["delay"].as_bool().cmp(&right["delay"].as_bool()))
    });
    imports.dedup();
    let imports_truncated = imports.len() > MAX_IMPORTS;
    imports.truncate(MAX_IMPORTS);
    root.insert("imports".to_string(), Value::Array(imports));
    root.insert(
        "imports_truncated".to_string(),
        Value::Bool(imports_truncated),
    );

    let mut exports: Vec<ExportRecord> = Vec::new();
    if let Ok(iterator) = file.exports() {
        for export in iterator.flatten() {
            let mut record = ExportRecord {
                name: match export.name() {
                    NameOrOrdinal::Name(name) => String::from_utf8_lossy(name).into_owned(),
                    NameOrOrdinal::Ordinal(ordinal) => format!("#{ordinal}"),
                },
                target: "other",
                address: None,
                value: None,
                offset: None,
                resolver: None,
                stub: None,
                library: None,
                reexport: None,
                reexport_ordinal: None,
                ordinal: None,
                version: None,
                version_hidden: false,
                weak: false,
            };
            match export.target() {
                ExportTarget::Address { address } => {
                    record.target = "address";
                    record.address = Some(address);
                }
                ExportTarget::Absolute { value } => {
                    record.target = "absolute";
                    record.value = Some(value);
                }
                ExportTarget::Tls { offset } => {
                    record.target = "tls";
                    record.offset = Some(offset);
                }
                ExportTarget::TlvDescriptor { address } => {
                    record.target = "tlv_descriptor";
                    record.address = Some(address);
                }
                ExportTarget::Resolver { resolver, stub } => {
                    record.target = "resolver";
                    record.resolver = Some(resolver);
                    record.stub = stub;
                }
                ExportTarget::Reexport { library, name } => {
                    record.target = "reexport";
                    if !library.is_empty() {
                        record.library = Some(String::from_utf8_lossy(library).into_owned());
                    }
                    match name {
                        NameOrOrdinal::Name(name) => {
                            record.reexport = Some(String::from_utf8_lossy(name).into_owned());
                        }
                        NameOrOrdinal::Ordinal(ordinal) => {
                            record.reexport_ordinal = Some(u64::from(ordinal));
                        }
                    }
                }
                _ => {}
            }
            if export.is_weak() {
                record.weak = true;
            }
            match export.flags() {
                ExportFlags::Elf {
                    version,
                    version_hidden,
                    ..
                } => {
                    if let Some(version) = version {
                        record.version = Some(String::from_utf8_lossy(version).into_owned());
                    }
                    if version_hidden {
                        record.version_hidden = true;
                    }
                }
                ExportFlags::Pe { ordinal } => {
                    record.ordinal = Some(u64::from(ordinal.0));
                }
                _ => {}
            }
            exports.push(record);
        }
    }
    exports.sort_unstable();
    exports.dedup();
    let exports_truncated = exports.len() > MAX_EXPORTS;
    exports.truncate(MAX_EXPORTS);
    root.insert(
        "exports".to_string(),
        Value::Array(exports.into_iter().map(ExportRecord::into_value).collect()),
    );
    root.insert(
        "exports_truncated".to_string(),
        Value::Bool(exports_truncated),
    );
    let mut libraries: Vec<String> = Vec::new();
    if let Ok(iterator) = file.import_libraries() {
        for library in iterator.flatten() {
            libraries.push(String::from_utf8_lossy(library.name()).into_owned());
        }
    }
    libraries.sort();
    libraries.dedup();
    root.insert(
        "libraries".to_string(),
        Value::Array(libraries.into_iter().map(Value::String).collect()),
    );

    match &file {
        object::File::Pe32(pe) => {
            root.insert("pe".to_string(), pe_metadata(pe, bytes));
        }
        object::File::Pe64(pe) => {
            root.insert("pe".to_string(), pe_metadata(pe, bytes));
        }
        object::File::Coff(coff) => {
            let header = coff.coff_header();
            root.insert(
                "coff".to_string(),
                coff_metadata(header, header.time_date_stamp.get(LE)),
            );
        }
        object::File::CoffBig(coff) => {
            let header = coff.coff_header();
            root.insert(
                "coff".to_string(),
                coff_metadata(header, header.time_date_stamp.get(LE)),
            );
        }
        object::File::MachO32(macho) => {
            let metadata = macho_metadata(
                macho.macho_header().flags(macho.endian()).0,
                macho.macho_load_commands().ok(),
                macho.endian(),
                bytes,
            );
            root.insert("macho".to_string(), metadata);
        }
        object::File::MachO64(macho) => {
            let metadata = macho_metadata(
                macho.macho_header().flags(macho.endian()).0,
                macho.macho_load_commands().ok(),
                macho.endian(),
                bytes,
            );
            root.insert("macho".to_string(), metadata);
        }
        _ => {}
    }
    if format == "elf"
        && let Some(metadata) = elf_metadata(bytes, &file)
    {
        root.insert("elf".to_string(), metadata);
    }

    Ok(Value::Object(root))
}

fn pe_metadata<'data, Pe: ImageNtHeaders>(
    pe: &object::read::pe::PeFile<'data, Pe>,
    bytes: &'data [u8],
) -> Value {
    let nt_headers = pe.nt_headers();
    let file_header = nt_headers.file_header();
    let optional = nt_headers.optional_header();

    let mut optional_header = Map::new();
    optional_header.insert("magic".to_string(), json!(optional.magic()));
    optional_header.insert(
        "linker_version".to_string(),
        json!(format!(
            "{}.{}",
            optional.major_linker_version(),
            optional.minor_linker_version()
        )),
    );
    optional_header.insert(
        "operating_system_version".to_string(),
        json!(format!(
            "{}.{}",
            optional.major_operating_system_version(),
            optional.minor_operating_system_version()
        )),
    );
    optional_header.insert(
        "image_version".to_string(),
        json!(format!(
            "{}.{}",
            optional.major_image_version(),
            optional.minor_image_version()
        )),
    );
    optional_header.insert(
        "subsystem_version".to_string(),
        json!(format!(
            "{}.{}",
            optional.major_subsystem_version(),
            optional.minor_subsystem_version()
        )),
    );
    optional_header.insert("size_of_code".to_string(), json!(optional.size_of_code()));
    optional_header.insert(
        "size_of_initialized_data".to_string(),
        json!(optional.size_of_initialized_data()),
    );
    optional_header.insert(
        "size_of_uninitialized_data".to_string(),
        json!(optional.size_of_uninitialized_data()),
    );
    optional_header.insert(
        "entry_point_rva".to_string(),
        json!(optional.address_of_entry_point()),
    );
    optional_header.insert("base_of_code".to_string(), json!(optional.base_of_code()));
    if let Some(base_of_data) = optional.base_of_data() {
        optional_header.insert("base_of_data".to_string(), json!(base_of_data));
    }
    optional_header.insert("image_base".to_string(), json!(optional.image_base()));
    optional_header.insert(
        "section_alignment".to_string(),
        json!(optional.section_alignment()),
    );
    optional_header.insert(
        "file_alignment".to_string(),
        json!(optional.file_alignment()),
    );
    optional_header.insert(
        "win32_version_value".to_string(),
        json!(optional.win32_version_value()),
    );
    optional_header.insert("size_of_image".to_string(), json!(optional.size_of_image()));
    optional_header.insert(
        "size_of_headers".to_string(),
        json!(optional.size_of_headers()),
    );
    optional_header.insert("checksum".to_string(), json!(optional.check_sum()));
    optional_header.insert(
        "subsystem".to_string(),
        Value::String(subsystem_label(optional.subsystem().0).to_string()),
    );
    optional_header.insert(
        "dll_characteristics".to_string(),
        json!(optional.dll_characteristics().0),
    );
    optional_header.insert(
        "stack_reserve".to_string(),
        json!(optional.size_of_stack_reserve()),
    );
    optional_header.insert(
        "stack_commit".to_string(),
        json!(optional.size_of_stack_commit()),
    );
    optional_header.insert(
        "heap_reserve".to_string(),
        json!(optional.size_of_heap_reserve()),
    );
    optional_header.insert(
        "heap_commit".to_string(),
        json!(optional.size_of_heap_commit()),
    );
    optional_header.insert("loader_flags".to_string(), json!(optional.loader_flags()));
    optional_header.insert(
        "number_of_rva_and_sizes".to_string(),
        json!(optional.number_of_rva_and_sizes()),
    );

    let mut data_directories = Vec::new();
    for (index, directory) in pe.data_directories().enumerate() {
        data_directories.push(json!({
            "index": index,
            "name": pe_data_directory_name(index),
            "virtual_address": directory.virtual_address.get(LE),
            "size": directory.size.get(LE),
        }));
    }

    let mut metadata = Map::new();
    metadata.insert("machine".to_string(), json!(file_header.machine.get(LE).0));
    metadata.insert(
        "time_date_stamp".to_string(),
        json!(file_header.time_date_stamp.get(LE)),
    );
    metadata.insert(
        "characteristics".to_string(),
        json!(file_header.characteristics.get(LE).0),
    );
    metadata.insert(
        "section_count".to_string(),
        json!(file_header.number_of_sections.get(LE)),
    );
    metadata.insert(
        "optional_header_size".to_string(),
        json!(file_header.size_of_optional_header.get(LE)),
    );
    metadata.insert(
        "optional_header".to_string(),
        Value::Object(optional_header),
    );
    metadata.insert(
        "data_directories".to_string(),
        Value::Array(data_directories),
    );

    if let Some(directory) = pe.data_directory(object::pe::IMAGE_DIRECTORY_ENTRY_SECURITY) {
        let offset = directory.virtual_address.get(LE);
        let size = directory.size.get(LE);
        if size > 0 {
            let data = usize::try_from(offset)
                .ok()
                .and_then(|start| {
                    let end = start.checked_add(size as usize)?;
                    bytes.get(start..end)
                })
                .unwrap_or_default();
            metadata.insert(
                "certificate".to_string(),
                json!({
                    "offset": offset,
                    "size": size,
                    "digest": format!("{:016x}", digest64(data)),
                }),
            );
        }
    }

    let sections = pe.section_table();
    let (resources, resources_truncated) = collect_pe_resources(pe, bytes, &sections);
    metadata.insert("resources".to_string(), Value::Array(resources));
    metadata.insert(
        "resources_truncated".to_string(),
        Value::Bool(resources_truncated),
    );

    Value::Object(metadata)
}

fn collect_pe_resources<'data, Pe: ImageNtHeaders>(
    pe: &object::read::pe::PeFile<'data, Pe>,
    bytes: &'data [u8],
    sections: &SectionTable<'data>,
) -> (Vec<Value>, bool) {
    let Ok(Some(directory)) = pe.data_directories().resource_directory(bytes, sections) else {
        return (Vec::new(), false);
    };
    let Ok(root) = directory.root() else {
        return (Vec::new(), false);
    };
    let mut resources = Vec::new();
    let mut path = Vec::new();
    let mut state = ResourceState::default();
    collect_resource_entries(
        directory,
        &root,
        &mut path,
        &mut resources,
        &mut state,
        sections,
        bytes,
    );
    resources.sort_by(compare_resource_values);
    let truncated = state.truncated || resources.len() > MAX_RESOURCES;
    resources.truncate(MAX_RESOURCES);
    (resources, truncated)
}

#[derive(Default)]
struct ResourceState {
    nodes: usize,
    truncated: bool,
}

fn collect_resource_entries<'data>(
    directory: ResourceDirectory<'data>,
    table: &ResourceDirectoryTable<'data>,
    path: &mut Vec<String>,
    out: &mut Vec<Value>,
    state: &mut ResourceState,
    sections: &SectionTable<'data>,
    bytes: &'data [u8],
) {
    for entry in table.entries {
        if state.nodes >= MAX_RESOURCE_NODES {
            state.truncated = true;
            return;
        }
        state.nodes += 1;
        let label = match entry.name_or_id() {
            ResourceNameOrId::Id(id) => {
                if path.is_empty() {
                    resource_type_label(id)
                } else {
                    format!("#{id}")
                }
            }
            ResourceNameOrId::Name(name) => name
                .to_string_lossy(directory)
                .unwrap_or_else(|_| "<invalid>".to_string()),
        };
        path.push(label);
        match entry.data(directory) {
            Ok(ResourceDirectoryEntryData::Table(subtable)) => {
                if path.len() < MAX_RESOURCE_DEPTH {
                    collect_resource_entries(
                        directory, &subtable, path, out, state, sections, bytes,
                    );
                } else {
                    state.truncated = true;
                }
            }
            Ok(ResourceDirectoryEntryData::Data(data_entry)) => {
                let rva = data_entry.offset_to_data.get(LE);
                let size = data_entry.size.get(LE);
                let (file_offset, data) = match sections.pe_file_range_at(rva) {
                    Some((offset, available)) => {
                        let start = offset as usize;
                        let length = (size as usize).min(available as usize);
                        let data = start
                            .checked_add(length)
                            .and_then(|end| bytes.get(start..end))
                            .unwrap_or_default();
                        (u64::from(offset), data)
                    }
                    None => (u64::from(rva), &[][..]),
                };
                let mut resource = Map::new();
                resource.insert(
                    "path".to_string(),
                    Value::Array(path.iter().cloned().map(Value::String).collect()),
                );
                resource.insert("offset".to_string(), json!(file_offset));
                resource.insert("size".to_string(), json!(size));
                resource.insert(
                    "digest".to_string(),
                    Value::String(format!("{:016x}", digest64(data))),
                );
                let code_page = data_entry.code_page.get(LE);
                if code_page != 0 {
                    resource.insert("code_page".to_string(), json!(code_page));
                }
                if path
                    .first()
                    .is_some_and(|label| label.as_str() == "version")
                    && let Some(version_info) = parse_version_info(data)
                {
                    resource.insert("version_info".to_string(), version_info);
                }
                out.push(Value::Object(resource));
            }
            Err(_) => {
                state.truncated = true;
            }
        }
        path.pop();
    }
}

#[derive(Debug)]
struct VersionBlock<'a> {
    key: String,
    value_type: u16,
    value: &'a [u8],
    children_start: usize,
    end: usize,
}

fn parse_version_block<'a>(
    data: &'a [u8],
    offset: usize,
    limit: usize,
) -> Option<VersionBlock<'a>> {
    if offset.checked_add(6)? > limit || limit > data.len() {
        return None;
    }
    let header = data.get(offset..offset + 6)?;
    let length = usize::from(u16::from_le_bytes([header[0], header[1]]));
    let value_length = usize::from(u16::from_le_bytes([header[2], header[3]]));
    let value_type = u16::from_le_bytes([header[4], header[5]]);
    if length < 6 {
        return None;
    }
    let end = offset.checked_add(length)?;
    if end > limit {
        return None;
    }
    let key_start = offset + 6;
    let mut key_end = None;
    let mut position = key_start;
    while position.checked_add(2)? <= end {
        if data[position] == 0 && data[position + 1] == 0 {
            key_end = Some(position);
            break;
        }
        position += 2;
    }
    let key_end = key_end?;
    let key = decode_utf16le(&data[key_start..key_end]);
    let after_key = key_end.checked_add(2)?;
    let value_start = align4(after_key).min(end);
    let value_bytes = if value_type == 1 {
        value_length.checked_mul(2)?
    } else {
        value_length
    };
    let value_end = value_start.checked_add(value_bytes)?;
    if value_end > end {
        return None;
    }
    let value = data.get(value_start..value_end)?;
    let children_start = align4(value_end).min(end);
    Some(VersionBlock {
        key,
        value_type,
        value,
        children_start,
        end,
    })
}

fn version_children<'a>(data: &'a [u8], start: usize, end: usize) -> Vec<VersionBlock<'a>> {
    let mut children = Vec::new();
    let mut offset = start;
    while offset < end {
        let Some(block) = parse_version_block(data, offset, end) else {
            break;
        };
        let next = align4(block.end);
        children.push(block);
        if next <= offset {
            break;
        }
        offset = next;
    }
    children
}

fn parse_version_info(data: &[u8]) -> Option<Value> {
    let root = parse_version_block(data, 0, data.len())?;
    if root.key != "VS_VERSION_INFO" {
        return None;
    }

    let mut info = Map::new();
    if root.value_type == 0 && root.value.len() >= 52 {
        let word = |offset: usize| -> Option<u32> {
            let bytes = root.value.get(offset..offset + 4)?;
            Some(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
        };
        if word(0) == Some(0xfeef_04bd) {
            let file_ms = word(8)?;
            let file_ls = word(12)?;
            let product_ms = word(16)?;
            let product_ls = word(20)?;
            info.insert(
                "fixed_file_info".to_string(),
                json!({
                    "signature": "0xfeef04bd",
                    "struct_version": word(4)?,
                    "file_version": format_file_version(file_ms, file_ls),
                    "product_version": format_file_version(product_ms, product_ls),
                    "flags_mask": word(24)?,
                    "flags": word(28)?,
                    "os": word(32)?,
                    "file_type": word(36)?,
                    "file_subtype": word(40)?,
                    "date_ms": word(44)?,
                    "date_ls": word(48)?,
                }),
            );
        }
    }

    let mut string_tables: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    let mut translations: Vec<(u16, u16)> = Vec::new();
    for child in version_children(data, root.children_start, root.end) {
        match child.key.as_str() {
            "StringFileInfo" => {
                for table in version_children(data, child.children_start, child.end) {
                    let entries = string_tables.entry(table.key).or_default();
                    for string in version_children(data, table.children_start, table.end) {
                        if string.value_type == 1 {
                            entries.insert(
                                string.key,
                                decode_utf16le(string.value)
                                    .trim_end_matches('\0')
                                    .to_string(),
                            );
                        }
                    }
                }
            }
            "VarFileInfo" => {
                for variable in version_children(data, child.children_start, child.end) {
                    for chunk in variable.value.as_chunks::<4>().0 {
                        translations.push((
                            u16::from_le_bytes([chunk[0], chunk[1]]),
                            u16::from_le_bytes([chunk[2], chunk[3]]),
                        ));
                    }
                }
            }
            _ => {}
        }
    }
    if !string_tables.is_empty() {
        let mut tables = Map::new();
        for (name, entries) in string_tables {
            let mut object = Map::new();
            for (key, value) in entries {
                object.insert(key, Value::String(value));
            }
            tables.insert(name, Value::Object(object));
        }
        info.insert("string_tables".to_string(), Value::Object(tables));
    }
    if !translations.is_empty() {
        translations.sort_unstable();
        translations.dedup();
        info.insert(
            "translations".to_string(),
            Value::Array(
                translations
                    .into_iter()
                    .map(|(language_id, code_page)| {
                        json!({
                            "language_id": language_id,
                            "code_page": code_page,
                        })
                    })
                    .collect(),
            ),
        );
    }

    Some(Value::Object(info))
}

fn elf_metadata<'data>(bytes: &'data [u8], file: &object::File<'data>) -> Option<Value> {
    let FileFlags::Elf {
        os_abi,
        abi_version,
        e_flags,
    } = file.flags()
    else {
        return None;
    };
    let mut metadata = Map::new();
    metadata.insert("os_abi".to_string(), json!(os_abi.0));
    metadata.insert("abi_version".to_string(), json!(abi_version));
    metadata.insert("flags".to_string(), json!(e_flags.0));

    let mut interpreter = None;
    if let Some(program_headers) = parse_elf_program_headers(bytes) {
        metadata.insert(
            "program_headers".to_string(),
            Value::Array(program_headers.entries),
        );
        metadata.insert(
            "program_headers_truncated".to_string(),
            Value::Bool(program_headers.truncated),
        );
        interpreter = program_headers.interpreter;
    }
    if interpreter.is_none()
        && let Some(section) = file.section_by_name(".interp")
        && let Ok(data) = section.data()
    {
        let end = data
            .iter()
            .position(|&byte| byte == 0)
            .unwrap_or(data.len());
        if end > 0 {
            interpreter = Some(String::from_utf8_lossy(&data[..end]).into_owned());
        }
    }
    if let Some(interpreter) = interpreter {
        metadata.insert("interpreter".to_string(), Value::String(interpreter));
    }

    if let Some(dynamic) = elf_dynamic_metadata(file) {
        for (key, value) in dynamic {
            metadata.insert(key, value);
        }
    }
    Some(Value::Object(metadata))
}

fn elf_dynamic_metadata(file: &object::File<'_>) -> Option<Map<String, Value>> {
    let dynamic = file.section_by_name(".dynamic")?.data().ok()?;
    let strings = file
        .section_by_name(".dynstr")
        .and_then(|section| section.data().ok())
        .unwrap_or(&[]);
    let is_64 = file.is_64();
    let little_endian = file.is_little_endian();
    let entry_size = if is_64 { 16 } else { 8 };
    let word_size = if is_64 { 8 } else { 4 };
    let mut metadata = Map::new();
    let mut soname = None;
    let mut rpaths = Vec::new();
    let mut runpaths = Vec::new();
    let mut flags = None;
    let mut flags_1 = None;
    let mut offset = 0usize;
    while offset.checked_add(entry_size)? <= dynamic.len() {
        let tag = read_uint(&dynamic[offset..offset + word_size], little_endian);
        let value = read_uint(
            &dynamic[offset + word_size..offset + word_size * 2],
            little_endian,
        );
        offset += entry_size;
        if tag == 0 {
            break;
        }
        if tag == object::elf::DT_SONAME.0 as u64 {
            soname = dynamic_string(strings, value);
        } else if tag == object::elf::DT_RPATH.0 as u64 {
            if let Some(path) = dynamic_string(strings, value) {
                rpaths.push(path);
            }
        } else if tag == object::elf::DT_RUNPATH.0 as u64 {
            if let Some(path) = dynamic_string(strings, value) {
                runpaths.push(path);
            }
        } else if tag == object::elf::DT_FLAGS.0 as u64 {
            flags = Some(value);
        } else if tag == object::elf::DT_FLAGS_1.0 as u64 {
            flags_1 = Some(value);
        }
    }
    if let Some(soname) = soname {
        metadata.insert("soname".to_string(), Value::String(soname));
    }
    if !rpaths.is_empty() {
        metadata.insert(
            "rpath".to_string(),
            Value::Array(rpaths.into_iter().map(Value::String).collect()),
        );
    }
    if !runpaths.is_empty() {
        metadata.insert(
            "runpath".to_string(),
            Value::Array(runpaths.into_iter().map(Value::String).collect()),
        );
    }
    if let Some(flags) = flags {
        metadata.insert("dynamic_flags".to_string(), json!(flags));
    }
    if let Some(flags_1) = flags_1 {
        metadata.insert("dynamic_flags_1".to_string(), json!(flags_1));
    }
    if metadata.is_empty() {
        None
    } else {
        Some(metadata)
    }
}

struct ElfProgramHeaders {
    entries: Vec<Value>,
    interpreter: Option<String>,
    truncated: bool,
}

fn parse_elf_program_headers(bytes: &[u8]) -> Option<ElfProgramHeaders> {
    if bytes.get(0..4)? != b"\x7fELF" {
        return None;
    }
    let is_64 = match *bytes.get(4)? {
        1 => false,
        2 => true,
        _ => return None,
    };
    let little_endian = match *bytes.get(5)? {
        1 => true,
        2 => false,
        _ => return None,
    };
    let header_size = if is_64 { 64 } else { 52 };
    let header = bytes.get(0..header_size)?;
    let (phoff, phentsize, phnum) = if is_64 {
        (
            read_u64_at(header, 32, little_endian)?,
            usize::from(read_u16_at(header, 54, little_endian)?),
            usize::from(read_u16_at(header, 56, little_endian)?),
        )
    } else {
        (
            u64::from(read_u32_at(header, 28, little_endian)?),
            usize::from(read_u16_at(header, 42, little_endian)?),
            usize::from(read_u16_at(header, 44, little_endian)?),
        )
    };
    if phoff == 0 || phnum == 0 {
        return Some(ElfProgramHeaders {
            entries: Vec::new(),
            interpreter: None,
            truncated: false,
        });
    }
    let expected_size = if is_64 { 56 } else { 32 };
    if phentsize < expected_size {
        return None;
    }
    let truncated = phnum > MAX_PROGRAM_HEADERS;
    let count = phnum.min(MAX_PROGRAM_HEADERS);
    let mut entries = Vec::with_capacity(count);
    let mut interpreter = None;
    for index in 0..count {
        let offset = phoff.checked_add((index as u64).checked_mul(phentsize as u64)?)?;
        let offset = usize::try_from(offset).ok()?;
        let slice = bytes.get(offset..offset.checked_add(expected_size)?)?;
        let (
            program_type,
            flags,
            file_offset,
            address,
            physical_address,
            file_size,
            memory_size,
            align,
        ) = if is_64 {
            (
                read_u32_at(slice, 0, little_endian)?,
                read_u32_at(slice, 4, little_endian)?,
                read_u64_at(slice, 8, little_endian)?,
                read_u64_at(slice, 16, little_endian)?,
                read_u64_at(slice, 24, little_endian)?,
                read_u64_at(slice, 32, little_endian)?,
                read_u64_at(slice, 40, little_endian)?,
                read_u64_at(slice, 48, little_endian)?,
            )
        } else {
            (
                read_u32_at(slice, 0, little_endian)?,
                read_u32_at(slice, 24, little_endian)?,
                u64::from(read_u32_at(slice, 4, little_endian)?),
                u64::from(read_u32_at(slice, 8, little_endian)?),
                u64::from(read_u32_at(slice, 12, little_endian)?),
                u64::from(read_u32_at(slice, 16, little_endian)?),
                u64::from(read_u32_at(slice, 20, little_endian)?),
                u64::from(read_u32_at(slice, 28, little_endian)?),
            )
        };
        entries.push(json!({
            "type": elf_program_type_label(program_type),
            "flags": flags,
            "permissions": permissions_text(
                flags & 4 != 0,
                flags & 2 != 0,
                flags & 1 != 0,
            ),
            "offset": file_offset,
            "address": address,
            "physical_address": physical_address,
            "file_size": file_size,
            "memory_size": memory_size,
            "align": align,
        }));
        if program_type == object::elf::PT_INTERP.0
            && interpreter.is_none()
            && let (Ok(start), Ok(length)) =
                (usize::try_from(file_offset), usize::try_from(file_size))
            && let Some(data) = start
                .checked_add(length)
                .and_then(|end| bytes.get(start..end))
        {
            let end = data
                .iter()
                .position(|&byte| byte == 0)
                .unwrap_or(data.len());
            if end > 0 {
                interpreter = Some(String::from_utf8_lossy(&data[..end]).into_owned());
            }
        }
    }
    Some(ElfProgramHeaders {
        entries,
        interpreter,
        truncated,
    })
}

fn coff_metadata<C: CoffHeader>(header: &C, time_date_stamp: u32) -> Value {
    json!({
        "machine": header.machine().0,
        "time_date_stamp": time_date_stamp,
        "characteristics": header.characteristics().0,
        "section_count": header.number_of_sections(),
        "symbol_count": header.number_of_symbols(),
    })
}

fn macho_metadata(
    header_flags: u32,
    mut commands: Option<LoadCommandIterator<'_, Endianness>>,
    endian: Endianness,
    bytes: &[u8],
) -> Value {
    let mut metadata = Map::new();
    metadata.insert("header_flags".to_string(), json!(header_flags));
    let mut dylibs = Vec::new();
    let mut rpaths = Vec::new();
    if let Some(commands) = commands.as_mut() {
        let mut dylib_ordinal = 0u32;
        while let Ok(Some(command)) = commands.next() {
            let Ok(variant) = command.variant() else {
                continue;
            };
            match variant {
                LoadCommandVariant::BuildVersion(build_version, tool_data) => {
                    metadata.insert(
                        "platform".to_string(),
                        Value::String(
                            platform_label(build_version.platform.get(endian).0).to_string(),
                        ),
                    );
                    metadata.insert(
                        "minimum_os".to_string(),
                        Value::String(build_version.minos.get(endian).to_string()),
                    );
                    metadata.insert(
                        "sdk".to_string(),
                        Value::String(build_version.sdk.get(endian).to_string()),
                    );
                    let mut tools = Vec::new();
                    if let Ok(entries) = build_version.tools(endian, tool_data) {
                        for entry in entries {
                            tools.push(json!({
                                "tool": tool_label(entry.tool.get(endian).0),
                                "version": entry.version.get(endian).to_string(),
                            }));
                        }
                    }
                    tools.sort_by(|left, right| {
                        left["tool"]
                            .as_str()
                            .cmp(&right["tool"].as_str())
                            .then(left["version"].as_str().cmp(&right["version"].as_str()))
                    });
                    metadata.insert("tools".to_string(), Value::Array(tools));
                }
                LoadCommandVariant::VersionMin(version_min) => {
                    let platform = if command.cmd() == object::macho::LC_VERSION_MIN_MACOSX {
                        "macos"
                    } else if command.cmd() == object::macho::LC_VERSION_MIN_IPHONEOS {
                        "ios"
                    } else if command.cmd() == object::macho::LC_VERSION_MIN_TVOS {
                        "tvos"
                    } else if command.cmd() == object::macho::LC_VERSION_MIN_WATCHOS {
                        "watchos"
                    } else {
                        "unknown"
                    };
                    metadata.insert("platform".to_string(), Value::String(platform.to_string()));
                    metadata.insert(
                        "minimum_os".to_string(),
                        Value::String(version_min.version.get(endian).to_string()),
                    );
                    metadata.insert(
                        "sdk".to_string(),
                        Value::String(version_min.sdk.get(endian).to_string()),
                    );
                }
                LoadCommandVariant::Rpath(rpath) => {
                    if let Ok(path) = command.string(endian, rpath.path) {
                        rpaths.push(String::from_utf8_lossy(path).into_owned());
                    }
                }
                LoadCommandVariant::IdDylib(dylib) => {
                    if let Ok(name) = command.string(endian, dylib.dylib.name) {
                        metadata.insert(
                            "install_name".to_string(),
                            Value::String(String::from_utf8_lossy(name).into_owned()),
                        );
                    }
                }
                LoadCommandVariant::Dylib(dylib) => {
                    dylib_ordinal += 1;
                    let name = command
                        .string(endian, dylib.dylib.name)
                        .map(|name| String::from_utf8_lossy(name).into_owned())
                        .unwrap_or_default();
                    dylibs.push(json!({
                        "name": name,
                        "kind": dylib_kind_label(command.cmd()),
                        "ordinal": dylib_ordinal,
                        "current_version": dylib.dylib.current_version.get(endian).to_string(),
                        "compatibility_version": dylib.dylib.compatibility_version.get(endian).to_string(),
                    }));
                }
                LoadCommandVariant::LoadDylinker(dylinker) => {
                    if let Ok(name) = command.string(endian, dylinker.name) {
                        metadata.insert(
                            "dylinker".to_string(),
                            Value::String(String::from_utf8_lossy(name).into_owned()),
                        );
                    }
                }
                LoadCommandVariant::IdDylinker(dylinker) => {
                    if let Ok(name) = command.string(endian, dylinker.name) {
                        metadata.insert(
                            "id_dylinker".to_string(),
                            Value::String(String::from_utf8_lossy(name).into_owned()),
                        );
                    }
                }
                LoadCommandVariant::EntryPoint(entry_point) => {
                    metadata.insert(
                        "entry_point".to_string(),
                        json!({
                            "offset": entry_point.entryoff.get(endian),
                            "stack_size": entry_point.stacksize.get(endian),
                        }),
                    );
                }
                LoadCommandVariant::SourceVersion(source_version) => {
                    metadata.insert(
                        "source_version".to_string(),
                        Value::String(source_version_label(source_version.version.get(endian))),
                    );
                }
                LoadCommandVariant::TargetTriple(triple) => {
                    if let Ok(value) = command.string(endian, triple.triple) {
                        metadata.insert(
                            "target_triple".to_string(),
                            Value::String(String::from_utf8_lossy(value).into_owned()),
                        );
                    }
                }
                LoadCommandVariant::LinkeditData(linkedit)
                    if command.cmd() == object::macho::LC_CODE_SIGNATURE =>
                {
                    let offset = linkedit.dataoff.get(endian);
                    let size = linkedit.datasize.get(endian);
                    let data = usize::try_from(offset)
                        .ok()
                        .and_then(|start| {
                            let end = start.checked_add(size as usize)?;
                            bytes.get(start..end)
                        })
                        .unwrap_or_default();
                    metadata.insert(
                        "code_signature".to_string(),
                        json!({
                            "offset": offset,
                            "size": size,
                            "digest": format!("{:016x}", digest64(data)),
                        }),
                    );
                }
                _ => {}
            }
        }
    }
    if !rpaths.is_empty() {
        rpaths.sort();
        rpaths.dedup();
        metadata.insert(
            "rpaths".to_string(),
            Value::Array(rpaths.into_iter().map(Value::String).collect()),
        );
    }
    if !dylibs.is_empty() {
        dylibs.sort_by(compare_dylib_values);
        dylibs.dedup();
        metadata.insert("dylibs".to_string(), Value::Array(dylibs));
    }
    Value::Object(metadata)
}

fn compare_dylib_values(left: &Value, right: &Value) -> Ordering {
    left["name"]
        .as_str()
        .cmp(&right["name"].as_str())
        .then(left["kind"].as_str().cmp(&right["kind"].as_str()))
        .then(
            left["current_version"]
                .as_str()
                .cmp(&right["current_version"].as_str()),
        )
        .then(
            left["compatibility_version"]
                .as_str()
                .cmp(&right["compatibility_version"].as_str()),
        )
        .then(left["ordinal"].as_u64().cmp(&right["ordinal"].as_u64()))
}

fn compare_resource_values(left: &Value, right: &Value) -> Ordering {
    compare_string_arrays(&left["path"], &right["path"])
        .then(left["size"].as_u64().cmp(&right["size"].as_u64()))
        .then(left["offset"].as_u64().cmp(&right["offset"].as_u64()))
        .then(left["digest"].as_str().cmp(&right["digest"].as_str()))
        .then_with(|| left.to_string().cmp(&right.to_string()))
}

fn compare_string_arrays(left: &Value, right: &Value) -> Ordering {
    let left = left.as_array();
    let right = right.as_array();
    match (left, right) {
        (Some(left), Some(right)) => {
            for (left, right) in left.iter().zip(right.iter()) {
                let ordering = left.as_str().cmp(&right.as_str());
                if ordering != Ordering::Equal {
                    return ordering;
                }
            }
            left.len().cmp(&right.len())
        }
        _ => Ordering::Equal,
    }
}

fn import_name(import: &object::Import<'_>) -> String {
    match import.name() {
        object::NameOrOrdinal::Name(name) => String::from_utf8_lossy(name).into_owned(),
        object::NameOrOrdinal::Ordinal(ordinal) => format!("#{ordinal}"),
    }
}

fn symbol_kind_label(kind: SymbolKind) -> &'static str {
    match kind {
        SymbolKind::Unknown => "unknown",
        SymbolKind::Text => "text",
        SymbolKind::Data => "data",
        SymbolKind::Section => "section",
        SymbolKind::File => "file",
        SymbolKind::Label => "label",
        SymbolKind::Tls => "tls",
        _ => "unknown",
    }
}

fn symbol_scope_label(scope: SymbolScope) -> &'static str {
    match scope {
        SymbolScope::Unknown => "unknown",
        SymbolScope::Compilation => "compilation",
        SymbolScope::Linkage => "linkage",
        SymbolScope::Dynamic => "dynamic",
    }
}

fn section_flags_value(flags: SectionFlags) -> Value {
    match flags {
        SectionFlags::Elf { sh_type, sh_flags } => {
            json!({"type": sh_type.0, "flags": sh_flags.0})
        }
        SectionFlags::MachO { flags, reserved2 } => {
            json!({"flags": flags.0, "reserved2": reserved2})
        }
        SectionFlags::Coff { characteristics } => {
            json!({"characteristics": characteristics.0})
        }
        other => Value::String(format!("{other:?}")),
    }
}

fn segment_flags_value(flags: SegmentFlags) -> Value {
    match flags {
        SegmentFlags::Elf { p_type, p_flags } => {
            json!({"type": p_type.0, "flags": p_flags.0})
        }
        SegmentFlags::MachO {
            flags,
            maxprot,
            initprot,
        } => json!({
            "flags": flags.0,
            "max_prot": maxprot.0,
            "init_prot": initprot.0,
        }),
        SegmentFlags::Coff { characteristics } => {
            json!({"characteristics": characteristics.0})
        }
        other => Value::String(format!("{other:?}")),
    }
}

fn permissions_text(readable: bool, writable: bool, executable: bool) -> String {
    format!(
        "{}{}{}",
        if readable { 'R' } else { '-' },
        if writable { 'W' } else { '-' },
        if executable { 'X' } else { '-' }
    )
}

fn pe_data_directory_name(index: usize) -> &'static str {
    match index {
        0 => "export",
        1 => "import",
        2 => "resource",
        3 => "exception",
        4 => "certificate",
        5 => "base_relocation",
        6 => "debug",
        7 => "architecture",
        8 => "global_ptr",
        9 => "tls",
        10 => "load_config",
        11 => "bound_import",
        12 => "iat",
        13 => "delay_import",
        14 => "clr_runtime",
        15 => "reserved",
        _ => "unknown",
    }
}

fn subsystem_label(subsystem: u16) -> &'static str {
    match subsystem {
        0 => "unknown",
        1 => "native",
        2 => "windows_gui",
        3 => "windows_cui",
        5 => "os2_cui",
        7 => "posix_cui",
        8 => "native_windows",
        9 => "windows_ce_gui",
        10 => "efi_application",
        11 => "efi_boot_service_driver",
        12 => "efi_runtime_driver",
        13 => "efi_rom",
        14 => "xbox",
        16 => "windows_boot_application",
        _ => "other",
    }
}

fn resource_type_label(resource_type: u16) -> String {
    match resource_type {
        1 => "cursor",
        2 => "bitmap",
        3 => "icon",
        4 => "menu",
        5 => "dialog",
        6 => "string",
        7 => "fontdir",
        8 => "font",
        9 => "accelerator",
        10 => "rcdata",
        11 => "messagetable",
        12 => "group_cursor",
        14 => "group_icon",
        16 => "version",
        17 => "dlginclude",
        19 => "plugplay",
        20 => "vxd",
        21 => "animated_cursor",
        22 => "animated_icon",
        23 => "html",
        24 => "manifest",
        other => return format!("#{other}"),
    }
    .to_string()
}

fn elf_program_type_label(program_type: u32) -> &'static str {
    match program_type {
        x if x == object::elf::PT_NULL.0 => "null",
        x if x == object::elf::PT_LOAD.0 => "load",
        x if x == object::elf::PT_DYNAMIC.0 => "dynamic",
        x if x == object::elf::PT_INTERP.0 => "interp",
        x if x == object::elf::PT_NOTE.0 => "note",
        x if x == object::elf::PT_SHLIB.0 => "shlib",
        x if x == object::elf::PT_PHDR.0 => "phdr",
        x if x == object::elf::PT_TLS.0 => "tls",
        x if x == object::elf::PT_GNU_EH_FRAME.0 => "gnu_eh_frame",
        x if x == object::elf::PT_GNU_STACK.0 => "gnu_stack",
        x if x == object::elf::PT_GNU_RELRO.0 => "gnu_relro",
        x if x == object::elf::PT_GNU_PROPERTY.0 => "gnu_property",
        x if x == object::elf::PT_GNU_SFRAME.0 => "gnu_sframe",
        _ => "other",
    }
}

fn platform_label(platform: u32) -> &'static str {
    match platform {
        x if x == object::macho::PLATFORM_MACOS.0 => "macos",
        x if x == object::macho::PLATFORM_IOS.0 => "ios",
        x if x == object::macho::PLATFORM_TVOS.0 => "tvos",
        x if x == object::macho::PLATFORM_WATCHOS.0 => "watchos",
        x if x == object::macho::PLATFORM_BRIDGEOS.0 => "bridgeos",
        x if x == object::macho::PLATFORM_MACCATALYST.0 => "maccatalyst",
        x if x == object::macho::PLATFORM_IOSSIMULATOR.0 => "iossimulator",
        x if x == object::macho::PLATFORM_TVOSSIMULATOR.0 => "tvossimulator",
        x if x == object::macho::PLATFORM_WATCHOSSIMULATOR.0 => "watchossimulator",
        x if x == object::macho::PLATFORM_DRIVERKIT.0 => "driverkit",
        x if x == object::macho::PLATFORM_VISIONOS.0 => "visionos",
        x if x == object::macho::PLATFORM_VISIONOSSIMULATOR.0 => "visionossimulator",
        x if x == object::macho::PLATFORM_FIRMWARE.0 => "firmware",
        x if x == object::macho::PLATFORM_SEPOS.0 => "sepos",
        _ => "unknown",
    }
}

fn tool_label(tool: u32) -> &'static str {
    match tool {
        x if x == object::macho::TOOL_CLANG.0 => "clang",
        x if x == object::macho::TOOL_SWIFT.0 => "swift",
        x if x == object::macho::TOOL_LD.0 => "ld",
        x if x == object::macho::TOOL_METAL.0 => "metal",
        x if x == object::macho::TOOL_AIRLLD.0 => "airlld",
        x if x == object::macho::TOOL_AIRNT.0 => "airnt",
        x if x == object::macho::TOOL_AIRNT_PLUGIN.0 => "airnt_plugin",
        x if x == object::macho::TOOL_AIRPACK.0 => "airpack",
        x if x == object::macho::TOOL_GPUARCHIVER.0 => "gpuarchiver",
        x if x == object::macho::TOOL_METAL_FRAMEWORK.0 => "metal_framework",
        _ => "unknown",
    }
}

fn dylib_kind_label(command: object::macho::LoadCommandType) -> &'static str {
    if command == object::macho::LC_LOAD_DYLIB {
        "load"
    } else if command == object::macho::LC_LOAD_WEAK_DYLIB {
        "weak"
    } else if command == object::macho::LC_REEXPORT_DYLIB {
        "reexport"
    } else if command == object::macho::LC_LAZY_LOAD_DYLIB {
        "lazy"
    } else if command == object::macho::LC_LOAD_UPWARD_DYLIB {
        "upward"
    } else {
        "other"
    }
}

fn source_version_label(version: u64) -> String {
    format!(
        "{}.{}.{}.{}.{}",
        version >> 40,
        (version >> 30) & 0x3ff,
        (version >> 20) & 0x3ff,
        (version >> 10) & 0x3ff,
        version & 0x3ff
    )
}

fn format_file_version(ms: u32, ls: u32) -> String {
    format!("{}.{}.{}.{}", ms >> 16, ms & 0xffff, ls >> 16, ls & 0xffff)
}

fn hex_bytes(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(output, "{byte:02x}");
    }
    output
}

fn format_uuid(uuid: &[u8; 16]) -> String {
    format!(
        "{}-{}-{}-{}-{}",
        hex_bytes(&uuid[0..4]),
        hex_bytes(&uuid[4..6]),
        hex_bytes(&uuid[6..8]),
        hex_bytes(&uuid[8..10]),
        hex_bytes(&uuid[10..16])
    )
}

fn decode_utf16le(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes(*pair))
        .collect();
    char::decode_utf16(units)
        .map(|character| character.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect()
}

fn dynamic_string(strings: &[u8], offset: u64) -> Option<String> {
    let start = usize::try_from(offset).ok()?;
    if start >= strings.len() {
        return None;
    }
    let end = strings[start..]
        .iter()
        .position(|&byte| byte == 0)
        .map(|length| start + length)
        .unwrap_or(strings.len());
    Some(String::from_utf8_lossy(&strings[start..end]).into_owned())
}

fn align4(value: usize) -> usize {
    (value + 3) & !3
}

fn read_uint(bytes: &[u8], little_endian: bool) -> u64 {
    if little_endian {
        bytes
            .iter()
            .rev()
            .fold(0u64, |value, byte| (value << 8) | u64::from(*byte))
    } else {
        bytes
            .iter()
            .fold(0u64, |value, byte| (value << 8) | u64::from(*byte))
    }
}

fn read_u32_from(bytes: &[u8], little_endian: bool) -> u32 {
    read_uint(bytes, little_endian) as u32
}

fn read_u64_from(bytes: &[u8], little_endian: bool) -> u64 {
    read_uint(bytes, little_endian)
}

fn read_u16_at(bytes: &[u8], offset: usize, little_endian: bool) -> Option<u16> {
    let end = offset.checked_add(2)?;
    let value: [u8; 2] = bytes.get(offset..end)?.try_into().ok()?;
    Some(if little_endian {
        u16::from_le_bytes(value)
    } else {
        u16::from_be_bytes(value)
    })
}

fn read_u32_at(bytes: &[u8], offset: usize, little_endian: bool) -> Option<u32> {
    let end = offset.checked_add(4)?;
    let value: [u8; 4] = bytes.get(offset..end)?.try_into().ok()?;
    Some(if little_endian {
        u32::from_le_bytes(value)
    } else {
        u32::from_be_bytes(value)
    })
}

fn read_u64_at(bytes: &[u8], offset: usize, little_endian: bool) -> Option<u64> {
    let end = offset.checked_add(8)?;
    let value: [u8; 8] = bytes.get(offset..end)?.try_into().ok()?;
    Some(if little_endian {
        u64::from_le_bytes(value)
    } else {
        u64::from_be_bytes(value)
    })
}

fn digest64(bytes: &[u8]) -> u64 {
    const P1: u64 = 0x9E37_79B1_85EB_CA87;
    const P2: u64 = 0xC2B2_AE3D_27D4_EB4F;
    const P3: u64 = 0x1656_67B1_9E37_79F9;
    const P4: u64 = 0x85EB_CA77_C2B2_AE63;
    const P5: u64 = 0x27D4_EB2F_1656_67C5;

    fn round(mut accumulator: u64, input: u64) -> u64 {
        accumulator = accumulator.wrapping_add(input.wrapping_mul(P2));
        accumulator = accumulator.rotate_left(31);
        accumulator.wrapping_mul(P1)
    }

    fn merge_round(mut accumulator: u64, value: u64) -> u64 {
        accumulator ^= round(0, value);
        accumulator = accumulator.wrapping_mul(P1);
        accumulator.wrapping_add(P4)
    }

    let mut hash;
    let mut remaining = bytes;
    if remaining.len() >= 32 {
        let mut v1 = P1.wrapping_add(P2);
        let mut v2 = P2;
        let mut v3 = 0u64;
        let mut v4 = 0u64.wrapping_sub(P1);
        while remaining.len() >= 32 {
            v1 = round(
                v1,
                u64::from_le_bytes([
                    remaining[0],
                    remaining[1],
                    remaining[2],
                    remaining[3],
                    remaining[4],
                    remaining[5],
                    remaining[6],
                    remaining[7],
                ]),
            );
            v2 = round(
                v2,
                u64::from_le_bytes([
                    remaining[8],
                    remaining[9],
                    remaining[10],
                    remaining[11],
                    remaining[12],
                    remaining[13],
                    remaining[14],
                    remaining[15],
                ]),
            );
            v3 = round(
                v3,
                u64::from_le_bytes([
                    remaining[16],
                    remaining[17],
                    remaining[18],
                    remaining[19],
                    remaining[20],
                    remaining[21],
                    remaining[22],
                    remaining[23],
                ]),
            );
            v4 = round(
                v4,
                u64::from_le_bytes([
                    remaining[24],
                    remaining[25],
                    remaining[26],
                    remaining[27],
                    remaining[28],
                    remaining[29],
                    remaining[30],
                    remaining[31],
                ]),
            );
            remaining = &remaining[32..];
        }
        hash = v1
            .rotate_left(1)
            .wrapping_add(v2.rotate_left(7))
            .wrapping_add(v3.rotate_left(12))
            .wrapping_add(v4.rotate_left(18));
        hash = merge_round(hash, v1);
        hash = merge_round(hash, v2);
        hash = merge_round(hash, v3);
        hash = merge_round(hash, v4);
    } else {
        hash = P5;
    }
    hash = hash.wrapping_add(bytes.len() as u64);
    while remaining.len() >= 8 {
        let value = u64::from_le_bytes([
            remaining[0],
            remaining[1],
            remaining[2],
            remaining[3],
            remaining[4],
            remaining[5],
            remaining[6],
            remaining[7],
        ]);
        hash ^= round(0, value);
        hash = hash.rotate_left(27).wrapping_mul(P1).wrapping_add(P4);
        remaining = &remaining[8..];
    }
    if remaining.len() >= 4 {
        let value = u32::from_le_bytes([remaining[0], remaining[1], remaining[2], remaining[3]]);
        hash ^= u64::from(value).wrapping_mul(P1);
        hash = hash.rotate_left(23).wrapping_mul(P2).wrapping_add(P3);
        remaining = &remaining[4..];
    }
    for byte in remaining {
        hash ^= u64::from(*byte).wrapping_mul(P5);
        hash = hash.rotate_left(11).wrapping_mul(P1);
    }
    hash ^= hash >> 33;
    hash = hash.wrapping_mul(P2);
    hash ^= hash >> 29;
    hash = hash.wrapping_mul(P3);
    hash ^ (hash >> 32)
}
#[cfg(test)]
#[path = "../../tests/unit/diff/executable.rs"]
mod tests;
