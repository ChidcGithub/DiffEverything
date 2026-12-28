use crate::engine::ResourceBudget;
use crate::model::{FileKind, StructuredChange, StructuredChangeKind, StructuredDiff};
use quick_xml::events::Event;
use quick_xml::{Reader, XmlVersion};
use serde::Deserialize;
use serde_json::{Map, Value};
use similar::{Algorithm, DiffOp, capture_diff_slices_deadline};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub fn format_label(kind: FileKind) -> &'static str {
    match kind {
        FileKind::Json => "json",
        FileKind::Yaml => "yaml",
        FileKind::Toml => "toml",
        FileKind::Ini => "ini",
        FileKind::Xml => "xml",
        FileKind::Html => "html",
        FileKind::Plist => "plist",
        FileKind::Pickle => "pickle",
        FileKind::Mo => "gettext",
        FileKind::Wasm => "wasm",
        FileKind::JavaClass => "java-class",
        FileKind::Pyc => "pyc",
        FileKind::LuaBytecode => "lua-bytecode",
        FileKind::DotNetMetadata => "dotnet-metadata",
        FileKind::AndroidXml => "android-xml",
        FileKind::GitIndex => "git-index",
        FileKind::Ico => "ico",
        FileKind::Psd => "psd",
        FileKind::Ora => "ora",
        FileKind::Xps => "xps",
        FileKind::Visio => "visio",
        FileKind::Exr => "exr",
        FileKind::SshPublicKey => "openssh-key",
        FileKind::Sqlite => "sqlite",
        FileKind::Executable => "executable",
        FileKind::Font => "font",
        FileKind::Notebook => "notebook",
        FileKind::Parquet => "parquet",
        FileKind::Avro => "avro",
        FileKind::Orc => "orc",
        FileKind::ArrowIpc => "arrow-ipc",
        FileKind::Hdf5 => "hdf5",
        FileKind::DuckDb => "duckdb",
        FileKind::RedisRdb => "redis-rdb",
        FileKind::Lmdb => "lmdb",
        FileKind::BerkeleyDb => "berkeley-db",
        FileKind::RocksDbSstable => "rocksdb-sstable",
        FileKind::Cbor => "cbor",
        FileKind::MessagePack => "messagepack",
        FileKind::Protobuf => "protobuf",
        FileKind::Rtf => "rtf",
        FileKind::Eml => "eml",
        FileKind::Msg => "msg",
        FileKind::Msi => "msi",
        FileKind::LegacyDoc => "doc",
        FileKind::LegacyPpt => "ppt",
        FileKind::Odt => "odt",
        FileKind::Odp => "odp",
        FileKind::Epub => "epub",
        FileKind::Squashfs => "squashfs",
        FileKind::Snap => "snap",
        FileKind::AppImage => "appimage",
        FileKind::Flatpak => "flatpak",
        FileKind::Dmg => "dmg",
        FileKind::Msix => "msix",
        FileKind::Aab => "aab",
        FileKind::Ext4 => "ext4",
        FileKind::Wim => "wim",
        FileKind::Vhd => "vhd",
        FileKind::Vhdx => "vhdx",
        FileKind::Vmdk => "vmdk",
        FileKind::Qcow2 => "qcow2",
        FileKind::AndroidSparse => "android-sparse",
        FileKind::Erofs => "erofs",
        FileKind::JsonLines => "jsonl",
        FileKind::Properties => "properties",
        FileKind::Subtitle => "subtitle",
        FileKind::Markdown => "markdown",
        FileKind::Bson => "bson",
        FileKind::Hcl => "hcl",
        FileKind::Midi => "midi",
        FileKind::Numpy => "numpy",
        FileKind::Safetensors => "safetensors",
        FileKind::Gguf => "gguf",
        FileKind::Onnx => "onnx",
        FileKind::PyTorch => "pytorch",
        FileKind::Tflite => "tflite",
        FileKind::FlatBuffers => "flatbuffers",
        FileKind::Glb => "glb",
        FileKind::Dicom => "dicom",
        FileKind::Fits => "fits",
        FileKind::Matlab => "matlab",
        FileKind::Certificate => "certificate",
        FileKind::Pdb => "pdb",
        FileKind::Regf => "regf",
        FileKind::Lnk => "lnk",
        FileKind::Evtx => "evtx",
        FileKind::Rar => "rar",
        FileKind::Fat => "fat",
        FileKind::Ntfs => "ntfs",
        FileKind::Hfs => "hfs",
        FileKind::Udf => "udf",
        FileKind::Exfat => "exfat",
        FileKind::AndroidLp => "android-lp",
        _ => "structured",
    }
}

fn parse_json(bytes: &[u8]) -> std::result::Result<Value, String> {
    match serde_json::from_slice(bytes) {
        Ok(value) => Ok(value),
        Err(json_error) => {
            let text = std::str::from_utf8(bytes).map_err(|_| json_error.to_string())?;
            json5::from_str(text)
                .map_err(|json5_error| format!("JSON: {json_error}; JSON5: {json5_error}"))
        }
    }
}

/// Structured formats are decoded into a `serde_json::Value` and then walked
/// recursively. Cap the nesting while building so an untrusted input cannot
/// exhaust the stack in either phase.
const MAX_STRUCTURED_DEPTH: usize = 256;
const MAX_YAML_DOCUMENTS: usize = 10_000;

fn parse_html(bytes: &[u8]) -> std::result::Result<Value, String> {
    let text = std::str::from_utf8(bytes).map_err(|error| error.to_string())?;
    let document = scraper::Html::parse_document(text);
    let root = document.root_element();
    element_to_value(root, 0)
}

fn element_to_value(
    element: scraper::ElementRef<'_>,
    depth: usize,
) -> std::result::Result<Value, String> {
    if depth > MAX_STRUCTURED_DEPTH {
        return Err(format!(
            "HTML: nesting exceeds {MAX_STRUCTURED_DEPTH} levels"
        ));
    }
    let tag = element.value().name();
    let preserve_whitespace = matches!(tag, "pre" | "textarea" | "script" | "style");
    let mut map = Map::new();
    map.insert("tag".to_string(), Value::String(tag.to_string()));

    let mut attributes = Map::new();
    for (key, value) in element.value().attrs() {
        attributes.insert(key.to_string(), Value::String(value.to_string()));
    }
    if !attributes.is_empty() {
        map.insert("attributes".to_string(), Value::Object(attributes));
    }

    let mut text = String::new();
    let mut children = Vec::new();
    for child in element.children() {
        match child.value() {
            scraper::node::Node::Text(value) => {
                if preserve_whitespace {
                    text.push_str(value);
                } else {
                    append_normalized_text(&mut text, value);
                }
            }
            scraper::node::Node::Element(_) => {
                if let Some(element) = scraper::ElementRef::wrap(child) {
                    children.push(element_to_value(element, depth + 1)?);
                }
            }
            _ => {}
        }
    }
    map.insert("text".to_string(), Value::String(text));
    map.insert("children".to_string(), Value::Array(children));
    Ok(Value::Object(map))
}

fn append_normalized_text(text: &mut String, value: &str) {
    let mut normalized = String::new();
    let mut in_whitespace = false;
    for ch in value.trim().chars() {
        if ch.is_whitespace() {
            if !in_whitespace {
                normalized.push(' ');
                in_whitespace = true;
            }
        } else {
            in_whitespace = false;
            normalized.push(ch);
        }
    }
    if normalized.is_empty() {
        return;
    }
    if !text.is_empty() {
        text.push(' ');
    }
    text.push_str(&normalized);
}

fn parse_ini(bytes: &[u8]) -> std::result::Result<Value, String> {
    let text = std::str::from_utf8(bytes).map_err(|error| error.to_string())?;
    let mut root = Map::new();
    let mut sections: std::collections::BTreeMap<String, Map<String, Value>> =
        std::collections::BTreeMap::new();
    let mut current_section: Option<String> = None;

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with(';') || line.starts_with('#') {
            continue;
        }
        if let Some(header) = line.strip_prefix('[')
            && let Some((name, rest)) = header.split_once(']')
        {
            let rest = rest.trim();
            if rest.is_empty() || rest.starts_with(';') || rest.starts_with('#') {
                let name = name.trim().to_string();
                sections.entry(name.clone()).or_default();
                current_section = Some(name);
                continue;
            }
        }
        let split = match (line.find('='), line.find(':')) {
            (Some(equals), Some(colon)) => Some(equals.min(colon)),
            (Some(equals), None) => Some(equals),
            (None, Some(colon)) => Some(colon),
            (None, None) => None,
        };
        let Some(split) = split else {
            continue;
        };
        let key = line[..split].trim();
        if key.is_empty() {
            continue;
        }
        let value = parse_ini_scalar(line[split + 1..].trim());
        if let Some(section) = &current_section {
            sections
                .entry(section.clone())
                .or_default()
                .insert(key.to_string(), value);
        } else {
            root.insert(key.to_string(), value);
        }
    }

    for (name, values) in sections {
        root.insert(name, Value::Object(values));
    }
    Ok(Value::Object(root))
}

fn parse_ini_scalar(raw: &str) -> Value {
    let raw = strip_ini_comment(raw).trim();
    if let Some(value) = unquote_ini_value(raw) {
        return Value::String(value);
    }
    if raw.is_empty() {
        return Value::String(String::new());
    }
    let lowercase = raw.to_ascii_lowercase();
    match lowercase.as_str() {
        "true" | "yes" | "on" => Value::Bool(true),
        "false" | "no" | "off" => Value::Bool(false),
        _ => {
            if let Ok(value) = raw.parse::<i64>() {
                Value::Number(value.into())
            } else if let Ok(value) = raw.parse::<f64>() {
                serde_json::Number::from_f64(value)
                    .map(Value::Number)
                    .unwrap_or_else(|| Value::String(raw.to_string()))
            } else {
                Value::String(raw.to_string())
            }
        }
    }
}

fn strip_ini_comment(raw: &str) -> &str {
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut seen_value = false;
    for (index, ch) in raw.char_indices() {
        if let Some(active_quote) = quote {
            if active_quote == '"' && escaped {
                escaped = false;
                continue;
            }
            if active_quote == '"' && ch == '\\' {
                escaped = true;
                continue;
            }
            if ch == active_quote {
                quote = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' => {
                quote = Some(ch);
                seen_value = true;
            }
            ';' => return &raw[..index],
            '#' if seen_value
                && raw[..index]
                    .chars()
                    .next_back()
                    .is_some_and(char::is_whitespace) =>
            {
                return &raw[..index];
            }
            _ => {
                if !ch.is_whitespace() {
                    seen_value = true;
                }
            }
        }
    }
    raw
}

fn unquote_ini_value(raw: &str) -> Option<String> {
    let mut chars = raw.chars();
    let quote = chars.next()?;
    if quote != '"' && quote != '\'' {
        return None;
    }
    let mut value = String::new();
    while let Some(ch) = chars.next() {
        if ch == quote {
            return chars.next().is_none().then_some(value);
        }
        if quote == '"' && ch == '\\' {
            match chars.next() {
                Some('n') => value.push('\n'),
                Some('r') => value.push('\r'),
                Some('t') => value.push('\t'),
                Some('\\') => value.push('\\'),
                Some('"') => value.push('"'),
                Some(';') => value.push(';'),
                Some('#') => value.push('#'),
                Some(other) => {
                    value.push('\\');
                    value.push(other);
                }
                None => return None,
            }
        } else {
            value.push(ch);
        }
    }
    None
}

/// Parse a structured format with an explicit tabular row bound and shared
/// expanded-byte budget. Parquet/Avro rows are charged as they are decoded so
/// large files cannot bypass the engine's resource bounds.
pub(crate) fn parse_structured_with_budget(
    kind: FileKind,
    bytes: &[u8],
    tabular_max_rows: usize,
    budget: Option<Arc<ResourceBudget>>,
) -> std::result::Result<Value, String> {
    match kind {
        FileKind::Parquet => {
            crate::diff::tabular::parse_parquet_with_limits(bytes, tabular_max_rows, budget)
        }
        FileKind::Avro => {
            crate::diff::tabular::parse_avro_with_limits(bytes, tabular_max_rows, budget)
        }
        FileKind::Orc => {
            crate::diff::tabular::parse_orc_with_limits(bytes, tabular_max_rows, budget)
        }
        _ => parse_structured(kind, bytes),
    }
}

pub fn parse_structured(kind: FileKind, bytes: &[u8]) -> std::result::Result<Value, String> {
    match kind {
        FileKind::Json => parse_json(bytes),
        FileKind::Yaml => parse_yaml(bytes),
        FileKind::Toml => parse_toml(bytes),
        FileKind::Ini => parse_ini(bytes),
        FileKind::Xml => parse_xml(bytes),
        FileKind::Html => parse_html(bytes),
        FileKind::Plist => parse_plist(bytes),
        FileKind::Pickle => parse_pickle(bytes),
        FileKind::Sqlite => crate::diff::sqlite::parse_sqlite(bytes),
        FileKind::Executable => crate::diff::executable::parse_executable(bytes),
        FileKind::Mo => crate::diff::gettext::parse_mo(bytes),
        FileKind::Wasm => crate::diff::wasm::parse_wasm(bytes),
        FileKind::JavaClass => crate::diff::java_class::parse_class(bytes),
        FileKind::Pyc => crate::diff::pyc::parse_pyc(bytes),
        FileKind::LuaBytecode => crate::diff::lua_bytecode::parse_lua_bytecode(bytes),
        FileKind::DotNetMetadata => crate::diff::dotnet::parse_dotnet_metadata(bytes),
        FileKind::AndroidXml => crate::diff::android_xml::parse_android_xml(bytes),
        FileKind::GitIndex => crate::diff::git_index::parse_git_index(bytes),
        FileKind::Ico => crate::diff::ico::parse_ico(bytes),
        FileKind::Psd => crate::diff::psd::parse_psd(bytes),
        FileKind::Ora => crate::diff::ora::parse_ora(bytes),
        FileKind::Xps => crate::diff::xps::parse_xps(bytes),
        FileKind::Visio => crate::diff::visio::parse_visio(bytes),
        FileKind::Exr => crate::diff::exr::parse_exr(bytes),
        FileKind::SshPublicKey => crate::diff::openssh_key::parse_public_key(bytes),
        FileKind::Font => crate::diff::font::parse_font(bytes),
        FileKind::Notebook => serde_json::from_slice(bytes).map_err(|error| error.to_string()),
        FileKind::Cbor => crate::diff::serialization::parse_cbor(bytes),
        FileKind::MessagePack => crate::diff::serialization::parse_messagepack(bytes),
        FileKind::Protobuf => crate::diff::serialization::parse_protobuf(bytes),
        FileKind::Parquet => crate::diff::tabular::parse_parquet(bytes),
        FileKind::Avro => crate::diff::tabular::parse_avro(bytes),
        FileKind::Orc => crate::diff::tabular::parse_orc(bytes),
        FileKind::ArrowIpc => crate::diff::arrow_ipc::parse_arrow_ipc(bytes),
        FileKind::Hdf5 => crate::diff::hdf5::parse_hdf5(bytes),
        FileKind::DuckDb => crate::diff::duckdb::parse_duckdb(bytes),
        FileKind::RedisRdb => crate::diff::redis_rdb::parse_redis_rdb(bytes),
        FileKind::Lmdb => crate::diff::lmdb::parse_lmdb(bytes),
        FileKind::BerkeleyDb => crate::diff::berkeley_db::parse_berkeley_db(bytes),
        FileKind::RocksDbSstable => crate::diff::rocksdb::parse_rocksdb_sstable(bytes),
        FileKind::Rtf => crate::diff::documents_extra::parse_rtf(bytes),
        FileKind::Eml => crate::diff::documents_extra::parse_eml(bytes),
        FileKind::Msg => crate::diff::msg::parse_msg(bytes),
        FileKind::Msi => crate::diff::msi::parse_msi(bytes),
        FileKind::LegacyDoc => crate::diff::legacy_doc::parse_legacy_doc(bytes),
        FileKind::LegacyPpt => crate::diff::legacy_ppt::parse_legacy_ppt(bytes),
        FileKind::Odt => crate::diff::documents_extra::parse_odt(bytes),
        FileKind::Odp => crate::diff::documents_extra::parse_odp(bytes),
        FileKind::Epub => crate::diff::documents_extra::parse_epub(bytes),
        FileKind::Squashfs => crate::diff::packages::parse_squashfs(bytes),
        FileKind::Snap => crate::diff::packages::parse_snap(bytes),
        FileKind::AppImage => crate::diff::packages::parse_appimage(bytes),
        FileKind::Flatpak => crate::diff::packages::parse_flatpak(bytes),
        FileKind::Dmg => crate::diff::packages::parse_dmg(bytes),
        FileKind::Msix => crate::diff::packages::parse_msix(bytes),
        FileKind::Aab => crate::diff::packages::parse_aab(bytes),
        FileKind::Ext4 => crate::diff::packages::parse_ext4(bytes),
        FileKind::Wim => crate::diff::disk_images::parse_wim(bytes),
        FileKind::Vhd => crate::diff::disk_images::parse_vhd(bytes),
        FileKind::Vhdx => crate::diff::disk_images::parse_vhdx(bytes),
        FileKind::Vmdk => crate::diff::disk_images::parse_vmdk(bytes),
        FileKind::Qcow2 => crate::diff::disk_images::parse_qcow2(bytes),
        FileKind::AndroidSparse => crate::diff::disk_images::parse_android_sparse(bytes),
        FileKind::Erofs => crate::diff::disk_images::parse_erofs(bytes),
        FileKind::JsonLines => crate::diff::text_formats::parse_json_lines(bytes),
        FileKind::Properties => crate::diff::text_formats::parse_properties(bytes),
        FileKind::Subtitle => crate::diff::text_formats::parse_subtitles(bytes),
        FileKind::Markdown => crate::diff::text_formats::parse_markdown(bytes),
        FileKind::Bson => crate::diff::bson::parse_bson(bytes),
        FileKind::Hcl => crate::diff::config_formats::parse_hcl(bytes),
        FileKind::Midi => crate::diff::midi::parse_midi(bytes),
        FileKind::Numpy => crate::diff::numpy::parse_npy(bytes),
        FileKind::Safetensors => crate::diff::safetensors::parse_safetensors(bytes),
        FileKind::Gguf => crate::diff::gguf::parse_gguf(bytes),
        FileKind::Onnx => crate::diff::onnx::parse_onnx(bytes),
        FileKind::PyTorch => crate::diff::pytorch::parse_pytorch(bytes),
        FileKind::Tflite => crate::diff::tflite::parse_tflite(bytes),
        FileKind::FlatBuffers => crate::diff::flatbuffers::parse_flatbuffers(bytes),
        FileKind::Glb => crate::diff::glb::parse_glb(bytes),
        FileKind::Dicom => crate::diff::dicom::parse_dicom(bytes),
        FileKind::Fits => crate::diff::fits::parse_fits(bytes),
        FileKind::Matlab => crate::diff::mat::parse_mat(bytes),
        FileKind::Certificate => crate::diff::certificate::parse_certificate(bytes),
        FileKind::Pdb => crate::diff::pdb::parse_pdb(bytes),
        FileKind::Regf => crate::diff::regf::parse_regf_hive(bytes),
        FileKind::Lnk => crate::diff::lnk::parse_lnk_file(bytes),
        FileKind::Evtx => crate::diff::evtx::parse_evtx_file(bytes),
        FileKind::Rar => crate::diff::rar::parse_rar(bytes),
        FileKind::Fat => crate::diff::filesystems::parse_fat(bytes),
        FileKind::Ntfs => crate::diff::filesystems::parse_ntfs(bytes),
        FileKind::Hfs => crate::diff::filesystems::parse_hfs(bytes),
        FileKind::Udf => crate::diff::udf::parse_udf(bytes),
        FileKind::Exfat => crate::diff::exfat::parse_exfat(bytes),
        FileKind::AndroidLp => crate::diff::android_lp::parse_android_lp(bytes),
        _ => Err(format!("{} is not a structured format", kind.label())),
    }
}

fn parse_yaml(bytes: &[u8]) -> std::result::Result<Value, String> {
    let mut documents = Vec::new();
    for document in serde_yaml::Deserializer::from_slice(bytes) {
        if documents.len() >= MAX_YAML_DOCUMENTS {
            return Err(format!(
                "YAML: document count exceeds the {MAX_YAML_DOCUMENTS} document limit"
            ));
        }
        let mut value =
            serde_yaml::Value::deserialize(document).map_err(|error| error.to_string())?;
        value.apply_merge().map_err(|error| error.to_string())?;
        documents.push(yaml_to_json(&value, 0)?);
    }
    match documents.len() {
        0 => Err("YAML: empty document".to_string()),
        1 => documents
            .pop()
            .ok_or_else(|| "YAML: missing document".to_string()),
        _ => Ok(Value::Array(documents)),
    }
}

fn yaml_to_json(value: &serde_yaml::Value, depth: usize) -> std::result::Result<Value, String> {
    if depth > MAX_STRUCTURED_DEPTH {
        return Err(format!(
            "YAML: nesting exceeds {MAX_STRUCTURED_DEPTH} levels"
        ));
    }
    match value {
        serde_yaml::Value::Null => Ok(Value::Null),
        serde_yaml::Value::Bool(value) => Ok(Value::Bool(*value)),
        serde_yaml::Value::Number(value) => yaml_number_to_json(value),
        serde_yaml::Value::String(value) => Ok(Value::String(value.clone())),
        serde_yaml::Value::Sequence(values) => Ok(Value::Array(
            values
                .iter()
                .map(|value| yaml_to_json(value, depth + 1))
                .collect::<std::result::Result<_, _>>()?,
        )),
        serde_yaml::Value::Mapping(mapping) => {
            let mut object = Map::new();
            for (key, value) in mapping {
                let key = yaml_key_to_string(key, depth + 1)?;
                object.insert(key, yaml_to_json(value, depth + 1)?);
            }
            Ok(Value::Object(object))
        }
        serde_yaml::Value::Tagged(tagged) => {
            // Match serde_json's serialization of serde_yaml::TaggedValue while
            // avoiding serde_json's string-only map key restriction elsewhere.
            let mut object = Map::new();
            object.insert(
                tagged.tag.to_string(),
                yaml_to_json(&tagged.value, depth + 1)?,
            );
            Ok(Value::Object(object))
        }
    }
}

fn yaml_number_to_json(number: &serde_yaml::Number) -> std::result::Result<Value, String> {
    if let Some(value) = number.as_i64() {
        Ok(Value::Number(value.into()))
    } else if let Some(value) = number.as_u64() {
        Ok(Value::Number(value.into()))
    } else if let Some(value) = number.as_f64() {
        if value.is_finite() {
            serde_json::Number::from_f64(value)
                .map(Value::Number)
                .ok_or_else(|| "YAML: unsupported floating-point value".to_string())
        } else {
            Ok(non_finite_float(value))
        }
    } else {
        Err("YAML: unsupported number".to_string())
    }
}

fn yaml_key_to_string(
    key: &serde_yaml::Value,
    depth: usize,
) -> std::result::Result<String, String> {
    match key {
        serde_yaml::Value::String(value) => Ok(value.clone()),
        serde_yaml::Value::Number(value) => Ok(value.to_string()),
        serde_yaml::Value::Bool(value) => Ok(value.to_string()),
        serde_yaml::Value::Null => Ok("null".to_string()),
        other => {
            let converted = yaml_to_json(other, depth + 1)?;
            serde_json::to_string(&converted).map_err(|error| error.to_string())
        }
    }
}

fn non_finite_float(value: f64) -> Value {
    let label = if value.is_nan() {
        "nan"
    } else if value.is_sign_negative() {
        "-inf"
    } else {
        "inf"
    };
    let mut object = Map::new();
    object.insert("$float".to_string(), Value::String(label.to_string()));
    Value::Object(object)
}

fn parse_plist(bytes: &[u8]) -> std::result::Result<Value, String> {
    let cursor = std::io::Cursor::new(bytes);
    let value = plist::Value::from_reader(cursor).map_err(|error| error.to_string())?;
    serde_json::to_value(value).map_err(|error| error.to_string())
}

fn parse_pickle(bytes: &[u8]) -> std::result::Result<Value, String> {
    match serde_pickle::from_slice::<serde_pickle::Value>(bytes, serde_pickle::DeOptions::new()) {
        Ok(value) => {
            let mut value = pickle_to_json(&value, 0)?;
            append_pickle_global_strings(&mut value, bytes);
            Ok(value)
        }
        Err(error) => Ok(pickle_error_value(bytes, &error.to_string())),
    }
}

fn pickle_error_value(bytes: &[u8], error: &str) -> Value {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut hasher);
    let mut object = Map::new();
    object.insert(
        "$pickle_error".to_string(),
        Value::String(error.to_string()),
    );
    object.insert(
        "$bytes_hash".to_string(),
        Value::String(format!("{:016x}", hasher.finish())),
    );
    object.insert("$size".to_string(), Value::Number(bytes.len().into()));
    let strings = pickle_readable_strings(bytes);
    if !strings.is_empty() {
        object.insert("$readable_strings".to_string(), Value::Array(strings));
    }
    Value::Object(object)
}

fn pickle_to_json(value: &serde_pickle::Value, depth: usize) -> std::result::Result<Value, String> {
    use serde_pickle::Value as Pickle;
    if depth > MAX_STRUCTURED_DEPTH {
        return Err(format!(
            "Pickle: nesting exceeds {MAX_STRUCTURED_DEPTH} levels"
        ));
    }
    Ok(match value {
        Pickle::None => Value::Null,
        Pickle::Bool(value) => Value::Bool(*value),
        Pickle::I64(value) => Value::Number((*value).into()),
        Pickle::Int(value) => Value::String(value.to_string()),
        Pickle::F64(value) => {
            if value.is_finite() {
                serde_json::Number::from_f64(*value)
                    .map(Value::Number)
                    .unwrap_or(Value::Null)
            } else {
                non_finite_float(*value)
            }
        }
        Pickle::Bytes(bytes) => {
            let mut hex = String::with_capacity(bytes.len() * 2);
            for byte in bytes {
                use std::fmt::Write as _;
                let _ = write!(hex, "{byte:02x}");
            }
            let mut object = Map::new();
            object.insert("$bytes".to_string(), Value::String(hex));
            Value::Object(object)
        }
        Pickle::String(value) => Value::String(value.clone()),
        Pickle::List(values) | Pickle::Tuple(values) => Value::Array(
            values
                .iter()
                .map(|value| pickle_to_json(value, depth + 1))
                .collect::<std::result::Result<_, _>>()?,
        ),
        Pickle::Set(values) => Value::Array(
            values
                .iter()
                .map(|value| pickle_hashable_to_json(value, depth + 1))
                .collect::<std::result::Result<_, _>>()?,
        ),
        Pickle::FrozenSet(values) => Value::Array(
            values
                .iter()
                .map(|value| pickle_hashable_to_json(value, depth + 1))
                .collect::<std::result::Result<_, _>>()?,
        ),
        Pickle::Dict(values) => {
            if values
                .keys()
                .all(|key| matches!(key, serde_pickle::HashableValue::String(_)))
            {
                let mut object = Map::new();
                for (key, value) in values {
                    if let serde_pickle::HashableValue::String(key) = key {
                        object.insert(key.clone(), pickle_to_json(value, depth + 1)?);
                    }
                }
                Value::Object(object)
            } else {
                Value::Array(
                    values
                        .iter()
                        .map(|(key, value)| {
                            Ok(Value::Array(vec![
                                pickle_hashable_to_json(key, depth + 1)?,
                                pickle_to_json(value, depth + 1)?,
                            ]))
                        })
                        .collect::<std::result::Result<_, String>>()?,
                )
            }
        }
    })
}

fn append_pickle_global_strings(value: &mut Value, bytes: &[u8]) {
    // serde-pickle decodes unknown global references to an empty object. Add
    // the printable strings from the pickle stream so class/module names such
    // as __main__.Widget still appear in the readable diff.
    if !bytes.contains(&0x93) {
        return;
    }
    let Value::Object(object) = value else {
        return;
    };
    let strings = pickle_readable_strings(bytes);
    if !strings.is_empty() {
        object.insert("$readable_strings".to_string(), Value::Array(strings));
    }
}

fn pickle_readable_strings(bytes: &[u8]) -> Vec<Value> {
    let mut strings = Vec::new();
    let mut start = None;
    for (index, byte) in bytes.iter().enumerate() {
        if byte.is_ascii_graphic() || *byte == b' ' {
            start.get_or_insert(index);
        } else if let Some(start) = start.take()
            && index - start >= 3
        {
            strings.push(Value::String(
                String::from_utf8_lossy(&bytes[start..index]).to_string(),
            ));
        }
    }
    if let Some(start) = start
        && bytes.len() - start >= 3
    {
        strings.push(Value::String(
            String::from_utf8_lossy(&bytes[start..]).to_string(),
        ));
    }
    strings.sort_by(|left, right| left.as_str().cmp(&right.as_str()));
    strings.dedup();
    strings
}

fn pickle_hashable_to_json(
    value: &serde_pickle::HashableValue,
    depth: usize,
) -> std::result::Result<Value, String> {
    use serde_pickle::HashableValue as Pickle;
    if depth > MAX_STRUCTURED_DEPTH {
        return Err(format!(
            "Pickle: nesting exceeds {MAX_STRUCTURED_DEPTH} levels"
        ));
    }
    Ok(match value {
        Pickle::None => Value::Null,
        Pickle::Bool(value) => Value::Bool(*value),
        Pickle::I64(value) => Value::Number((*value).into()),
        Pickle::Int(value) => Value::String(value.to_string()),
        Pickle::F64(value) => {
            if value.is_finite() {
                serde_json::Number::from_f64(*value)
                    .map(Value::Number)
                    .unwrap_or(Value::Null)
            } else {
                non_finite_float(*value)
            }
        }
        Pickle::Bytes(bytes) => {
            let mut hex = String::with_capacity(bytes.len() * 2);
            for byte in bytes {
                use std::fmt::Write as _;
                let _ = write!(hex, "{byte:02x}");
            }
            let mut object = Map::new();
            object.insert("$bytes".to_string(), Value::String(hex));
            Value::Object(object)
        }
        Pickle::String(value) => Value::String(value.clone()),
        Pickle::Tuple(values) => Value::Array(
            values
                .iter()
                .map(|value| pickle_hashable_to_json(value, depth + 1))
                .collect::<std::result::Result<_, _>>()?,
        ),
        Pickle::FrozenSet(values) => Value::Array(
            values
                .iter()
                .map(|value| pickle_hashable_to_json(value, depth + 1))
                .collect::<std::result::Result<_, _>>()?,
        ),
    })
}

fn parse_toml(bytes: &[u8]) -> std::result::Result<Value, String> {
    let text = std::str::from_utf8(bytes).map_err(|error| error.to_string())?;
    let value: toml::Value = toml::from_str(text).map_err(|error| error.to_string())?;
    toml_to_json(&value, 0)
}

fn toml_to_json(value: &toml::Value, depth: usize) -> std::result::Result<Value, String> {
    if depth > MAX_STRUCTURED_DEPTH {
        return Err(format!(
            "TOML: nesting exceeds {MAX_STRUCTURED_DEPTH} levels"
        ));
    }
    match value {
        toml::Value::String(value) => Ok(Value::String(value.clone())),
        toml::Value::Integer(value) => Ok(Value::Number((*value).into())),
        toml::Value::Float(value) => {
            if value.is_finite() {
                serde_json::Number::from_f64(*value)
                    .map(Value::Number)
                    .ok_or_else(|| "TOML: unsupported floating-point value".to_string())
            } else {
                Ok(non_finite_float(*value))
            }
        }
        toml::Value::Boolean(value) => Ok(Value::Bool(*value)),
        toml::Value::Datetime(value) => Ok(Value::String(canonical_toml_datetime(value))),
        toml::Value::Array(values) => Ok(Value::Array(
            values
                .iter()
                .map(|value| toml_to_json(value, depth + 1))
                .collect::<std::result::Result<_, _>>()?,
        )),
        toml::Value::Table(table) => {
            let mut object = Map::new();
            for (key, value) in table {
                object.insert(key.clone(), toml_to_json(value, depth + 1)?);
            }
            Ok(Value::Object(object))
        }
    }
}

fn canonical_toml_datetime(datetime: &toml::value::Datetime) -> String {
    match (datetime.date, datetime.time, datetime.offset) {
        (Some(date), Some(time), Some(offset)) => {
            let offset_minutes = match offset {
                toml::value::Offset::Z => 0,
                toml::value::Offset::Custom { minutes } => i64::from(minutes),
            };
            let total_seconds = i64::from(time.hour) * 3_600
                + i64::from(time.minute) * 60
                + i64::from(time.second.unwrap_or(0))
                - offset_minutes * 60;
            let day_delta = total_seconds.div_euclid(86_400);
            let seconds = total_seconds.rem_euclid(86_400);
            let days = days_from_civil(
                i64::from(date.year),
                i64::from(date.month),
                i64::from(date.day),
            ) + day_delta;
            let (year, month, day) = civil_from_days(days);
            format!(
                "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}{}Z",
                seconds / 3_600,
                (seconds % 3_600) / 60,
                seconds % 60,
                format_fraction(time.nanosecond.unwrap_or(0))
            )
        }
        (Some(date), Some(time), None) => format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}{}",
            date.year,
            date.month,
            date.day,
            time.hour,
            time.minute,
            time.second.unwrap_or(0),
            format_fraction(time.nanosecond.unwrap_or(0))
        ),
        (Some(date), None, _) => format!("{:04}-{:02}-{:02}", date.year, date.month, date.day),
        (None, Some(time), _) => format!(
            "{:02}:{:02}:{:02}{}",
            time.hour,
            time.minute,
            time.second.unwrap_or(0),
            format_fraction(time.nanosecond.unwrap_or(0))
        ),
        (None, None, _) => String::new(),
    }
}

fn format_fraction(nanosecond: u32) -> String {
    if nanosecond == 0 {
        return String::new();
    }
    let digits = format!("{nanosecond:09}");
    format!(".{}", digits.trim_end_matches('0'))
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let month = if month > 2 { month - 3 } else { month + 9 };
    let day_of_year = (153 * month + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let days = days + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month + 2) / 5 + 1;
    let month = if month < 10 { month + 3 } else { month - 9 };
    (if month <= 2 { year + 1 } else { year }, month, day)
}

enum XmlSegment {
    Text(String),
    Child(usize),
}

struct XmlFrame {
    node: Value,
    pending: String,
    /// Only allocated when an element actually contains both children and
    /// direct text; element-only trees avoid the allocation entirely.
    segments: Option<Vec<XmlSegment>>,
    has_child: bool,
}

fn parse_xml(bytes: &[u8]) -> std::result::Result<Value, String> {
    let text = std::str::from_utf8(bytes).map_err(|error| error.to_string())?;
    let mut reader = Reader::from_str(text);
    let config = reader.config_mut();
    config.trim_text(false);
    config.check_end_names = true;

    let mut stack: Vec<XmlFrame> = Vec::new();
    let mut root: Option<Value> = None;

    loop {
        match reader.read_event() {
            Ok(Event::Start(start)) => {
                if stack.len() >= MAX_STRUCTURED_DEPTH {
                    return Err(format!(
                        "XML: nesting exceeds {MAX_STRUCTURED_DEPTH} levels"
                    ));
                }
                stack.push(XmlFrame {
                    node: element_value(&start)?,
                    pending: String::new(),
                    segments: None,
                    has_child: false,
                });
            }
            Ok(Event::Empty(start)) => {
                let node = element_value(&start)?;
                attach(node, &mut stack, &mut root)?;
            }
            Ok(Event::Text(event)) => {
                let text = event.xml_content(XmlVersion::Implicit1_0);
                if let Some(frame) = stack.last_mut() {
                    frame.pending.push_str(&text);
                }
            }
            Ok(Event::CData(event)) => {
                if let Some(frame) = stack.last_mut() {
                    frame.pending.push_str(event.as_ref());
                }
            }
            Ok(Event::GeneralRef(event)) => {
                let resolved = resolve_xml_reference(&event)?;
                if let Some(frame) = stack.last_mut() {
                    frame.pending.push_str(&resolved);
                }
            }
            Ok(Event::End(_)) => {
                if let Some(frame) = stack.pop() {
                    let node = finalize_xml_frame(frame);
                    attach(node, &mut stack, &mut root)?;
                }
            }
            Ok(Event::Eof) => break,
            Ok(_) => {}
            Err(error) => return Err(error.to_string()),
        }
    }

    if !stack.is_empty() {
        return Err("unclosed XML elements".to_string());
    }
    root.ok_or_else(|| "no XML root element".to_string())
}

fn finalize_xml_frame(mut frame: XmlFrame) -> Value {
    let mut node = frame.node;
    if !frame.has_child {
        // Fast path for leaf elements: move the single text buffer directly
        // into the node without allocating text segments.
        if let Some(object) = node.as_object_mut() {
            object.insert(
                "text".to_string(),
                Value::String(std::mem::take(&mut frame.pending)),
            );
        }
        return node;
    }
    if !frame.pending.is_empty() {
        let child_count = node
            .get("children")
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        let segments = frame
            .segments
            .get_or_insert_with(|| (0..child_count).map(XmlSegment::Child).collect::<Vec<_>>());
        segments.push(XmlSegment::Text(std::mem::take(&mut frame.pending)));
    }
    let Some(segments) = frame.segments else {
        // Pure element content: `text` is already empty and there is no
        // mixed-content ordering to materialize.
        return node;
    };
    let mut text = String::new();
    for segment in &segments {
        if let XmlSegment::Text(value) = segment {
            text.push_str(value);
        }
    }
    if let Some(object) = node.as_object_mut() {
        object.insert("text".to_string(), Value::String(text));
        // Mixed content must preserve the order of text runs and child
        // elements. Children remain in `children`; `content` references them
        // by index so child data is not duplicated in the tree.
        let content = segments
            .into_iter()
            .map(|segment| match segment {
                XmlSegment::Text(value) => Value::String(value),
                XmlSegment::Child(index) => Value::from(index as u64),
            })
            .collect();
        object.insert("content".to_string(), Value::Array(content));
    }
    node
}

fn resolve_xml_reference(
    reference: &quick_xml::events::BytesRef<'_>,
) -> std::result::Result<String, String> {
    if let Some(character) = reference
        .resolve_char_ref()
        .map_err(|error| error.to_string())?
    {
        return Ok(character.to_string());
    }
    quick_xml::escape::resolve_predefined_entity(reference.as_ref())
        .map(str::to_string)
        .ok_or_else(|| {
            format!(
                "unrecognized XML entity reference: &{};",
                reference.as_ref()
            )
        })
}

fn element_value(start: &quick_xml::events::BytesStart<'_>) -> std::result::Result<Value, String> {
    let name = start.name().as_ref().to_string();
    let mut attributes = Map::new();
    for attribute in start.attributes().with_checks(false) {
        let attribute = attribute.map_err(|error| error.to_string())?;
        let key = attribute.key.as_ref().to_string();
        let value = attribute
            .normalized_value(XmlVersion::Implicit1_0)
            .map_err(|error| error.to_string())?
            .into_owned();
        if attributes
            .insert(key.clone(), Value::String(value))
            .is_some()
        {
            return Err(format!("duplicate XML attribute '{key}'"));
        }
    }

    let mut map = Map::new();
    map.insert("name".to_string(), Value::String(name));
    if !attributes.is_empty() {
        map.insert("attributes".to_string(), Value::Object(attributes));
    }
    map.insert("text".to_string(), Value::String(String::new()));
    map.insert("children".to_string(), Value::Array(Vec::new()));
    Ok(Value::Object(map))
}

fn attach(
    node: Value,
    stack: &mut [XmlFrame],
    root: &mut Option<Value>,
) -> std::result::Result<(), String> {
    if let Some(parent) = stack.last_mut() {
        if let Some(children) = parent
            .node
            .as_object_mut()
            .and_then(|object| object.get_mut("children"))
            .and_then(Value::as_array_mut)
        {
            let index = children.len();
            children.push(node);
            if !parent.pending.is_empty() {
                let segments = parent
                    .segments
                    .get_or_insert_with(|| (0..index).map(XmlSegment::Child).collect::<Vec<_>>());
                segments.push(XmlSegment::Text(std::mem::take(&mut parent.pending)));
                segments.push(XmlSegment::Child(index));
            } else if let Some(segments) = parent.segments.as_mut() {
                segments.push(XmlSegment::Child(index));
            }
            parent.has_child = true;
        }
    } else if root.is_none() {
        *root = Some(node);
    } else {
        return Err("multiple XML root elements".to_string());
    }
    Ok(())
}

pub fn compare_values(
    format: &str,
    left: &Value,
    right: &Value,
    max_changes: usize,
) -> StructuredDiff {
    let mut changes = Vec::new();
    let mut truncated = false;
    diff_value(
        "$",
        left,
        right,
        &mut ChangeSink {
            changes: &mut changes,
            max_changes,
            truncated: &mut truncated,
        },
    );
    StructuredDiff {
        format: format.to_string(),
        changes,
        truncated,
        difference_ratio: None,
        numeric_comparisons: Vec::new(),
    }
}

/// Large top-level JSON arrays with only a few raw element changes can be
/// compared without materializing both `serde_json::Value` trees. The raw
/// element slices are validated/scanned in place; only the differing elements
/// are parsed, then diffed through the normal structured path. Any ambiguous
/// pattern (length changes, many differing elements, duplicate/moved changed
/// values, JSON5, invalid JSON) returns `None` so the caller uses the full
/// parser.
pub fn try_compare_large_json_arrays(
    left: &[u8],
    right: &[u8],
    max_changes: usize,
) -> Option<StructuredDiff> {
    const MIN_TOTAL_BYTES: usize = 256 * 1024;
    const MIN_ELEMENTS: usize = 1_024;
    const MAX_DIFFERING_POSITIONS: usize = 1_024;

    if left.len().saturating_add(right.len()) < MIN_TOTAL_BYTES {
        return None;
    }
    if !valid_standard_json(left) || !valid_standard_json(right) {
        return None;
    }
    let left_ranges = json_array_element_ranges(left)?;
    let right_ranges = json_array_element_ranges(right)?;
    if left_ranges.len() != right_ranges.len() || left_ranges.len() < MIN_ELEMENTS {
        return None;
    }
    let mut differing = Vec::new();
    for index in 0..left_ranges.len() {
        let (left_start, left_end) = left_ranges[index];
        let (right_start, right_end) = right_ranges[index];
        if left[left_start..left_end] != right[right_start..right_end] {
            differing.push(index);
            if differing.len() > MAX_DIFFERING_POSITIONS {
                return None;
            }
        }
    }
    if differing.is_empty() {
        return Some(StructuredDiff {
            format: "json".to_string(),
            changes: Vec::new(),
            truncated: false,
            difference_ratio: None,
            numeric_comparisons: Vec::new(),
        });
    }

    // Track duplicate raw values only for hashes that occur at changed
    // positions, avoiding full per-element hash maps for the common case.
    let mut changed_hashes: HashMap<u64, (u32, u32)> =
        HashMap::with_capacity(differing.len().saturating_mul(2));
    for &index in &differing {
        let (left_start, left_end) = left_ranges[index];
        let (right_start, right_end) = right_ranges[index];
        changed_hashes
            .entry(raw_hash(&left[left_start..left_end]))
            .or_insert((0, 0));
        changed_hashes
            .entry(raw_hash(&right[right_start..right_end]))
            .or_insert((0, 0));
    }
    for &(start, end) in &left_ranges {
        if let Some(counts) = changed_hashes.get_mut(&raw_hash(&left[start..end])) {
            counts.0 += 1;
        }
    }
    for &(start, end) in &right_ranges {
        if let Some(counts) = changed_hashes.get_mut(&raw_hash(&right[start..end])) {
            counts.1 += 1;
        }
    }
    for &index in &differing {
        let (left_start, left_end) = left_ranges[index];
        let (right_start, right_end) = right_ranges[index];
        let left_counts = changed_hashes
            .get(&raw_hash(&left[left_start..left_end]))
            .copied()
            .unwrap_or_default();
        let right_counts = changed_hashes
            .get(&raw_hash(&right[right_start..right_end]))
            .copied()
            .unwrap_or_default();
        if left_counts != (1, 0) || right_counts != (0, 1) {
            return None;
        }
    }

    let mut changed: Vec<(usize, Value, Value, u128, u128)> = Vec::with_capacity(differing.len());
    for &index in &differing {
        let (left_start, left_end) = left_ranges[index];
        let (right_start, right_end) = right_ranges[index];
        let left_value: Value = serde_json::from_slice(&left[left_start..left_end]).ok()?;
        let right_value: Value = serde_json::from_slice(&right[right_start..right_end]).ok()?;
        let left_fingerprint = value_fingerprint(&left_value);
        let right_fingerprint = value_fingerprint(&right_value);
        changed.push((
            index,
            left_value,
            right_value,
            left_fingerprint,
            right_fingerprint,
        ));
    }
    // If changed values collide with each other (within one side or across
    // different positions), Myers alignment could pair a different index than
    // the fast positional path. Defer those cases to the full diff.
    let mut left_fingerprints: HashMap<u128, usize> = HashMap::with_capacity(changed.len());
    let mut right_fingerprints: HashMap<u128, usize> = HashMap::with_capacity(changed.len());
    for (position, (_, left_value, right_value, left_fp, right_fp)) in changed.iter().enumerate() {
        if left_fingerprints.insert(*left_fp, position).is_some()
            || right_fingerprints.insert(*right_fp, position).is_some()
        {
            return None;
        }
        if left_fp == right_fp && left_value != right_value {
            // Fingerprint collision between unequal values; use the full path.
            return None;
        }
    }
    for (position, (_, left_value, right_value, left_fp, right_fp)) in changed.iter().enumerate() {
        if let Some(&other) = right_fingerprints.get(left_fp)
            && other != position
            && changed[other].2 == *left_value
        {
            return None;
        }
        if let Some(&other) = left_fingerprints.get(right_fp)
            && other != position
            && changed[other].1 == *right_value
        {
            return None;
        }
    }

    let mut changes = Vec::new();
    let mut truncated = false;
    {
        let mut sink = ChangeSink {
            changes: &mut changes,
            max_changes,
            truncated: &mut truncated,
        };
        for (index, left_value, right_value, _, _) in changed {
            diff_value(&format!("$[{index}]"), &left_value, &right_value, &mut sink);
            if *sink.truncated {
                break;
            }
        }
    }
    Some(StructuredDiff {
        format: "json".to_string(),
        changes,
        truncated,
        difference_ratio: None,
        numeric_comparisons: Vec::new(),
    })
}

fn valid_standard_json(bytes: &[u8]) -> bool {
    serde_json::from_slice::<serde::de::IgnoredAny>(bytes).is_ok()
}

fn skip_json_whitespace(bytes: &[u8], mut index: usize) -> usize {
    while index < bytes.len() && matches!(bytes[index], b' ' | b'\t' | b'\r' | b'\n') {
        index += 1;
    }
    index
}

fn json_value_end(bytes: &[u8], start: usize) -> Option<usize> {
    let first = *bytes.get(start)?;
    match first {
        b'{' | b'[' => {
            let mut depth = 0usize;
            let mut index = start;
            let mut in_string = false;
            let mut escaped = false;
            while index < bytes.len() {
                let byte = bytes[index];
                if in_string {
                    if escaped {
                        escaped = false;
                    } else if byte == b'\\' {
                        escaped = true;
                    } else if byte == b'"' {
                        in_string = false;
                    }
                } else {
                    match byte {
                        b'"' => in_string = true,
                        b'{' | b'[' => depth += 1,
                        b'}' | b']' => {
                            depth = depth.checked_sub(1)?;
                            if depth == 0 {
                                return Some(index + 1);
                            }
                        }
                        _ => {}
                    }
                }
                index += 1;
            }
            None
        }
        b'"' => {
            let mut index = start + 1;
            let mut escaped = false;
            while index < bytes.len() {
                let byte = bytes[index];
                if escaped {
                    escaped = false;
                } else if byte == b'\\' {
                    escaped = true;
                } else if byte == b'"' {
                    return Some(index + 1);
                }
                index += 1;
            }
            None
        }
        _ => {
            let mut index = start;
            while index < bytes.len()
                && !matches!(
                    bytes[index],
                    b' ' | b'\t' | b'\r' | b'\n' | b',' | b']' | b'}'
                )
            {
                index += 1;
            }
            (index > start).then_some(index)
        }
    }
}

fn json_array_element_ranges(bytes: &[u8]) -> Option<Vec<(usize, usize)>> {
    let mut index = skip_json_whitespace(bytes, 0);
    if bytes.get(index) != Some(&b'[') {
        return None;
    }
    index += 1;
    let mut ranges = Vec::new();
    loop {
        index = skip_json_whitespace(bytes, index);
        if bytes.get(index)? == &b']' {
            index += 1;
            break;
        }
        let start = index;
        let end = json_value_end(bytes, start)?;
        ranges.push((start, end));
        index = skip_json_whitespace(bytes, end);
        match bytes.get(index)? {
            b',' => index += 1,
            b']' => {
                index += 1;
                break;
            }
            _ => return None,
        }
    }
    if skip_json_whitespace(bytes, index) != bytes.len() {
        return None;
    }
    Some(ranges)
}

fn raw_hash(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64 ^ bytes.len() as u64;
    let (chunks, remainder) = bytes.as_chunks::<8>();
    for chunk in chunks {
        let word = u64::from_le_bytes(*chunk);
        hash = (hash.rotate_left(5) ^ word).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
    for &byte in remainder {
        hash = (hash.rotate_left(5) ^ u64::from(byte)).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
    hash
}
pub fn looks_like_openapi(value: &Value) -> bool {
    let Some(object) = value.as_object() else {
        return false;
    };
    (object.contains_key("openapi") || object.contains_key("swagger"))
        && object.get("paths").is_some_and(Value::is_object)
}

pub fn compare_openapi(left: &Value, right: &Value, max_changes: usize) -> StructuredDiff {
    let mut diff = compare_values("openapi", left, right, max_changes);
    for change in &mut diff.changes {
        change.breaking = openapi_breaking(change);
    }
    diff
}

fn openapi_breaking(change: &StructuredChange) -> bool {
    let in_paths = change.path == "$.paths"
        || change.path.starts_with("$.paths.")
        || change.path.starts_with("$.paths[");
    let in_schema = has_path_segment(&change.path, "schemas")
        || has_path_segment(&change.path, "schema")
        || has_path_segment(&change.path, "properties");
    let in_components = change.path == "$.components"
        || change.path.starts_with("$.components.")
        || change.path.starts_with("$.components[");
    if !in_paths && !in_schema && !in_components {
        return false;
    }
    let operation_path = change.path.rsplit('.').next().is_some_and(|segment| {
        matches!(
            segment,
            "get" | "put" | "post" | "delete" | "options" | "head" | "patch" | "trace"
        )
    });
    let required_member = has_path_segment(&change.path, "required")
        && (change.path.contains(".required[") || change.path.ends_with(".required"));
    let property = has_path_segment(&change.path, "properties");
    let in_parameters = has_path_segment(&change.path, "parameters");
    let in_responses = has_path_segment(&change.path, "responses");
    let in_request_body = has_path_segment(&change.path, "requestBody");
    let in_enum = has_path_segment(&change.path, "enum");
    let type_change = change.path.ends_with(".type")
        && change.left.is_some()
        && change.right.is_some()
        && change.left != change.right;

    match change.kind {
        StructuredChangeKind::Removed => {
            if operation_path
                || change.path == "$.paths"
                || in_responses
                || required_member
                || (in_schema && property)
                || (in_request_body && has_path_segment(&change.path, "content"))
                || (in_parameters && removed_required_parameter(change.left.as_ref()))
                || (in_enum && in_schema)
                || (change.path.ends_with(".nullable")
                    && change.left.as_ref().and_then(Value::as_bool) == Some(true))
            {
                return true;
            }
            change.left.as_ref().is_some_and(|value| {
                value
                    .as_object()
                    .is_some_and(|object| object.keys().any(|key| is_http_method(key)))
            })
        }
        StructuredChangeKind::Added => {
            if required_member || (in_enum && in_schema) {
                return true;
            }
            if (in_schema || in_components) && openapi_added_tightens(change) {
                return true;
            }
            change.right.as_ref().is_some_and(|value| {
                let required = value.get("required").and_then(Value::as_bool) == Some(true);
                let required_parameter = value.as_array().is_some_and(|items| {
                    items.iter().any(|item| {
                        item.get("required").and_then(Value::as_bool) == Some(true)
                            || item.get("in").and_then(Value::as_str) == Some("path")
                    })
                });
                (required
                    && (in_parameters
                        || change.path.ends_with(".required")
                        || change.path.ends_with(".requestBody")))
                    || (required_parameter && in_parameters)
            })
        }
        StructuredChangeKind::Changed => {
            type_change
                || (change.path.ends_with(".required")
                    && change.right.as_ref().and_then(Value::as_bool) == Some(true))
                || (in_parameters
                    && (change.path.ends_with(".in") || change.path.ends_with(".name")))
                || (in_schema && openapi_changed_tightens(change))
                || (in_enum && in_schema)
        }
    }
}

fn is_http_method(value: &str) -> bool {
    matches!(
        value,
        "get" | "put" | "post" | "delete" | "options" | "head" | "patch" | "trace"
    )
}

fn has_path_segment(path: &str, segment: &str) -> bool {
    let bytes = path.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'.' => {
                let start = index + 1;
                let mut end = start;
                while end < bytes.len() && bytes[end] != b'.' && bytes[end] != b'[' {
                    end += 1;
                }
                if &path[start..end] == segment {
                    return true;
                }
                index = end;
            }
            b'[' => {
                index += 1;
                if index < bytes.len() && bytes[index] == b'"' {
                    index += 1;
                    while index < bytes.len() {
                        match bytes[index] {
                            b'\\' => index = (index + 2).min(bytes.len()),
                            b'"' => {
                                index += 1;
                                break;
                            }
                            _ => index += 1,
                        }
                    }
                    if index < bytes.len() && bytes[index] == b']' {
                        index += 1;
                    }
                } else {
                    while index < bytes.len() && bytes[index] != b']' {
                        index += 1;
                    }
                    if index < bytes.len() {
                        index += 1;
                    }
                }
            }
            _ => index += 1,
        }
    }
    false
}

fn removed_required_parameter(value: Option<&Value>) -> bool {
    let is_required = |value: &Value| {
        value.get("required").and_then(Value::as_bool) == Some(true)
            || value.get("in").and_then(Value::as_str) == Some("path")
    };
    match value {
        Some(Value::Array(items)) => items.iter().any(is_required),
        Some(value) => is_required(value),
        None => false,
    }
}

fn openapi_added_tightens(change: &StructuredChange) -> bool {
    let Some(right) = change.right.as_ref() else {
        return false;
    };
    let last = change.path.rsplit('.').next().unwrap_or("");
    match last {
        "minimum" | "exclusiveMinimum" | "minLength" | "minItems" | "minProperties"
        | "minContains" | "maximum" | "exclusiveMaximum" | "maxLength" | "maxItems"
        | "maxProperties" | "maxContains" => right.is_number(),
        "pattern" => right.as_str().is_some(),
        "multipleOf" => right.is_number(),
        "format" => right.as_str().is_some(),
        "type" => right.is_string() || right.is_array(),
        "enum" => right.is_array(),
        "const" | "oneOf" | "anyOf" | "allOf" | "not" => true,
        "additionalProperties" => right.as_bool() == Some(false) || right.is_object(),
        "uniqueItems" => right.as_bool() == Some(true),
        "nullable" => right.as_bool() == Some(false),
        _ => false,
    }
}

fn openapi_changed_tightens(change: &StructuredChange) -> bool {
    let Some(left) = change.left.as_ref() else {
        return false;
    };
    let Some(right) = change.right.as_ref() else {
        return false;
    };
    let last = change.path.rsplit('.').next().unwrap_or("");
    match last {
        "minimum" | "minLength" | "minItems" | "minProperties" | "minContains" => left
            .as_f64()
            .zip(right.as_f64())
            .is_some_and(|(left, right)| right > left),
        "maximum" | "maxLength" | "maxItems" | "maxProperties" | "maxContains" => left
            .as_f64()
            .zip(right.as_f64())
            .is_some_and(|(left, right)| right < left),
        "exclusiveMinimum" | "exclusiveMaximum" => match (left, right) {
            (Value::Bool(left), Value::Bool(right)) => !*left && *right,
            (Value::Number(_), Value::Number(_)) => {
                let narrowing = last == "exclusiveMinimum";
                left.as_f64()
                    .zip(right.as_f64())
                    .is_some_and(|(left, right)| {
                        if narrowing {
                            right > left
                        } else {
                            right < left
                        }
                    })
            }
            // A type/representation change for a constraint is uncertain;
            // report it conservatively as potentially breaking.
            _ => left != right,
        },
        // A changed regex/pattern, multipleOf, format or const cannot be
        // proven to be a strict relaxation, so treat the change as potentially
        // breaking instead of silently classifying it as safe.
        "pattern" | "multipleOf" | "format" | "const" => left != right,
        "additionalProperties" => match (left.as_bool(), right.as_bool()) {
            (Some(true), Some(false)) => true,
            (Some(_), Some(_)) => false,
            _ => left != right,
        },
        "uniqueItems" => left.as_bool() == Some(false) && right.as_bool() == Some(true),
        "nullable" => left.as_bool() == Some(true) && right.as_bool() == Some(false),
        _ => false,
    }
}

struct ChangeSink<'a> {
    changes: &'a mut Vec<StructuredChange>,
    max_changes: usize,
    truncated: &'a mut bool,
}

fn diff_value(path: &str, left: &Value, right: &Value, sink: &mut ChangeSink<'_>) {
    if sink.changes.len() >= sink.max_changes {
        if left != right {
            *sink.truncated = true;
        }
        return;
    }

    match (left, right) {
        (Value::Object(left_map), Value::Object(right_map)) => {
            let mut left_iter = left_map.iter().peekable();
            let mut right_iter = right_map.iter().peekable();
            loop {
                if *sink.truncated {
                    break;
                }
                match (left_iter.peek().copied(), right_iter.peek().copied()) {
                    (Some((left_key, left_value)), Some((right_key, right_value))) => {
                        match left_key.cmp(right_key) {
                            std::cmp::Ordering::Less => {
                                let _ = left_iter.next();
                                let child_path = join_object_path(path, left_key);
                                sink.push(StructuredChange {
                                    path: child_path,
                                    kind: StructuredChangeKind::Removed,
                                    left: Some(left_value.clone()),
                                    right: None,
                                    breaking: false,
                                });
                            }
                            std::cmp::Ordering::Greater => {
                                let _ = right_iter.next();
                                let child_path = join_object_path(path, right_key);
                                sink.push(StructuredChange {
                                    path: child_path,
                                    kind: StructuredChangeKind::Added,
                                    left: None,
                                    right: Some(right_value.clone()),
                                    breaking: false,
                                });
                            }
                            std::cmp::Ordering::Equal => {
                                let _ = left_iter.next();
                                let _ = right_iter.next();
                                let containers = matches!(
                                    (left_value, right_value),
                                    (Value::Object(_), Value::Object(_))
                                        | (Value::Array(_), Value::Array(_))
                                );
                                if !containers && left_value == right_value {
                                    continue;
                                }
                                let child_path = join_object_path(path, left_key);
                                diff_value(&child_path, left_value, right_value, sink);
                            }
                        }
                    }
                    (Some((left_key, left_value)), None) => {
                        let _ = left_iter.next();
                        let child_path = join_object_path(path, left_key);
                        sink.push(StructuredChange {
                            path: child_path,
                            kind: StructuredChangeKind::Removed,
                            left: Some(left_value.clone()),
                            right: None,
                            breaking: false,
                        });
                    }
                    (None, Some((right_key, right_value))) => {
                        let _ = right_iter.next();
                        let child_path = join_object_path(path, right_key);
                        sink.push(StructuredChange {
                            path: child_path,
                            kind: StructuredChangeKind::Added,
                            left: None,
                            right: Some(right_value.clone()),
                            breaking: false,
                        });
                    }
                    (None, None) => break,
                }
            }
        }
        (Value::Array(left_array), Value::Array(right_array)) => {
            diff_array(path, left_array, right_array, sink);
        }
        _ if left == right => {}
        _ => sink.push(StructuredChange {
            path: path.to_string(),
            kind: StructuredChangeKind::Changed,
            left: Some(left.clone()),
            right: Some(right.clone()),
            breaking: false,
        }),
    }
}

fn join_object_path(path: &str, key: &str) -> String {
    if !key.is_empty()
        && key.chars().all(|ch| {
            ch.is_alphanumeric() || matches!(ch, '_' | '-' | '$' | '@' | ':' | '/' | '{' | '}')
        })
    {
        format!("{path}.{key}")
    } else {
        let quoted = serde_json::to_string(key).unwrap_or_else(|_| format!("{key:?}"));
        format!("{path}[{quoted}]")
    }
}

fn diff_array(path: &str, left: &[Value], right: &[Value], sink: &mut ChangeSink<'_>) {
    if left.is_empty() && right.is_empty() {
        return;
    }
    let mut prefix = 0usize;
    while prefix < left.len() && prefix < right.len() && left[prefix] == right[prefix] {
        prefix += 1;
    }
    let mut suffix = 0usize;
    while suffix < left.len().saturating_sub(prefix)
        && suffix < right.len().saturating_sub(prefix)
        && left[left.len() - 1 - suffix] == right[right.len() - 1 - suffix]
    {
        suffix += 1;
    }
    diff_array_window(
        path,
        &left[prefix..left.len() - suffix],
        &right[prefix..right.len() - suffix],
        prefix,
        prefix,
        sink,
    );
}

fn diff_array_window(
    path: &str,
    left: &[Value],
    right: &[Value],
    left_offset: usize,
    right_offset: usize,
    sink: &mut ChangeSink<'_>,
) {
    if left.is_empty() && right.is_empty() {
        return;
    }
    if sink.changes.len() >= sink.max_changes {
        *sink.truncated = true;
        return;
    }
    if left.is_empty() {
        for (index, value) in right.iter().enumerate() {
            sink.push(StructuredChange {
                path: format!("{path}[{}]", right_offset + index),
                kind: StructuredChangeKind::Added,
                left: None,
                right: Some(value.clone()),
                breaking: false,
            });
            if *sink.truncated {
                break;
            }
        }
        return;
    }
    if right.is_empty() {
        for (index, value) in left.iter().enumerate() {
            sink.push(StructuredChange {
                path: format!("{path}[{}]", left_offset + index),
                kind: StructuredChangeKind::Removed,
                left: Some(value.clone()),
                right: None,
                breaking: false,
            });
            if *sink.truncated {
                break;
            }
        }
        return;
    }
    if left.len().saturating_mul(right.len()) > 10_000 {
        diff_array_myers(path, left, right, left_offset, right_offset, sink);
        return;
    }

    for (left_index, right_index) in align_values(left, right) {
        if *sink.truncated {
            break;
        }
        match (left_index, right_index) {
            (Some(left_index), Some(right_index)) => {
                if left[left_index] == right[right_index] {
                    continue;
                }
                diff_value(
                    &format!("{path}[{}]", right_offset + right_index),
                    &left[left_index],
                    &right[right_index],
                    sink,
                );
            }
            (Some(left_index), None) => sink.push(StructuredChange {
                path: format!("{path}[{}]", left_offset + left_index),
                kind: StructuredChangeKind::Removed,
                left: Some(left[left_index].clone()),
                right: None,
                breaking: false,
            }),
            (None, Some(right_index)) => sink.push(StructuredChange {
                path: format!("{path}[{}]", right_offset + right_index),
                kind: StructuredChangeKind::Added,
                left: None,
                right: Some(right[right_index].clone()),
                breaking: false,
            }),
            (None, None) => {}
        }
    }
}

fn align_values(left: &[Value], right: &[Value]) -> Vec<(Option<usize>, Option<usize>)> {
    const GAP: i32 = -200;
    // Similarity tokens are expensive to collect for container values. Build
    // them once per element instead of once per DP cell (the old O(n*m) token
    // extraction made nested XML/JSON arrays quadratic even under the 10k
    // cell cap). Tokens borrow strings from the values where possible.
    let left_info: Vec<Option<MatchInfo<'_>>> = left.iter().map(match_tokens).collect();
    let right_info: Vec<Option<MatchInfo<'_>>> = right.iter().map(match_tokens).collect();
    let width = right.len() + 1;
    let mut scores = vec![0i32; (left.len() + 1) * width];
    for left_index in 1..=left.len() {
        scores[left_index * width] = left_index as i32 * GAP;
    }
    for (right_index, score) in scores.iter_mut().enumerate().take(right.len() + 1).skip(1) {
        *score = right_index as i32 * GAP;
    }
    for left_index in 1..=left.len() {
        for right_index in 1..=right.len() {
            let mut best = (scores[(left_index - 1) * width + right_index] + GAP)
                .max(scores[left_index * width + right_index - 1] + GAP);
            if let Some(score) = value_match_score(
                &left[left_index - 1],
                &right[right_index - 1],
                left_info[left_index - 1].as_ref(),
                right_info[right_index - 1].as_ref(),
            ) {
                best = best.max(scores[(left_index - 1) * width + right_index - 1] + score);
            }
            scores[left_index * width + right_index] = best;
        }
    }

    let mut pairs = Vec::new();
    let mut left_index = left.len();
    let mut right_index = right.len();
    while left_index > 0 || right_index > 0 {
        if left_index > 0
            && right_index > 0
            && let Some(score) = value_match_score(
                &left[left_index - 1],
                &right[right_index - 1],
                left_info[left_index - 1].as_ref(),
                right_info[right_index - 1].as_ref(),
            )
            && scores[left_index * width + right_index]
                == scores[(left_index - 1) * width + right_index - 1] + score
        {
            pairs.push((Some(left_index - 1), Some(right_index - 1)));
            left_index -= 1;
            right_index -= 1;
            continue;
        }
        if left_index > 0
            && scores[left_index * width + right_index]
                == scores[(left_index - 1) * width + right_index] + GAP
        {
            pairs.push((Some(left_index - 1), None));
            left_index -= 1;
        } else if right_index > 0 {
            pairs.push((None, Some(right_index - 1)));
            right_index -= 1;
        } else {
            break;
        }
    }
    pairs.reverse();
    pairs
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum SimilarityToken<'a> {
    Null,
    Bool(bool),
    Number(String),
    String(&'a str),
    Key(&'a str),
}

struct MatchInfo<'a> {
    tokens: Vec<SimilarityToken<'a>>,
    fingerprint: u128,
}

fn match_tokens(value: &Value) -> Option<MatchInfo<'_>> {
    match value {
        Value::Object(_) | Value::Array(_) => {
            let mut tokens = Vec::new();
            collect_similarity_tokens(value, &mut tokens);
            tokens.truncate(1_024);
            tokens.sort_unstable();
            Some(MatchInfo {
                tokens,
                fingerprint: value_fingerprint(value),
            })
        }
        _ => None,
    }
}

fn value_match_score(
    left: &Value,
    right: &Value,
    left_info: Option<&MatchInfo<'_>>,
    right_info: Option<&MatchInfo<'_>>,
) -> Option<i32> {
    match (left, right) {
        (Value::Object(_), Value::Object(_)) | (Value::Array(_), Value::Array(_)) => {
            let left_info = left_info?;
            let right_info = right_info?;
            if left_info.fingerprint == right_info.fingerprint && left == right {
                return Some(1_000);
            }
            let max_len = left_info.tokens.len().max(right_info.tokens.len()).max(1);
            let shared = shared_token_count(&left_info.tokens, &right_info.tokens);
            Some(50 + (shared * 900 / max_len) as i32)
        }
        (Value::String(_), Value::String(_))
        | (Value::Number(_), Value::Number(_))
        | (Value::Bool(_), Value::Bool(_))
        | (Value::Null, Value::Null) => {
            if left == right {
                Some(1_000)
            } else {
                Some(30)
            }
        }
        _ => None,
    }
}

fn collect_similarity_tokens<'a>(value: &'a Value, tokens: &mut Vec<SimilarityToken<'a>>) {
    if tokens.len() >= 1_024 {
        return;
    }
    match value {
        Value::Null => tokens.push(SimilarityToken::Null),
        Value::Bool(value) => tokens.push(SimilarityToken::Bool(*value)),
        Value::Number(value) => tokens.push(SimilarityToken::Number(value.to_string())),
        Value::String(value) => tokens.push(SimilarityToken::String(value)),
        Value::Array(values) => {
            for value in values {
                collect_similarity_tokens(value, tokens);
            }
        }
        Value::Object(map) => {
            for (key, value) in map {
                tokens.push(SimilarityToken::Key(key));
                collect_similarity_tokens(value, tokens);
            }
        }
    }
}

/// `left` and `right` are pre-sorted token lists (the same multiset semantics
/// as sorting each side per comparison, without repeated allocations).
fn shared_token_count(left: &[SimilarityToken<'_>], right: &[SimilarityToken<'_>]) -> usize {
    let mut left_index = 0;
    let mut right_index = 0;
    let mut shared = 0;
    while left_index < left.len() && right_index < right.len() {
        match left[left_index].cmp(&right[right_index]) {
            std::cmp::Ordering::Less => left_index += 1,
            std::cmp::Ordering::Greater => right_index += 1,
            std::cmp::Ordering::Equal => {
                shared += 1;
                left_index += 1;
                right_index += 1;
            }
        }
    }
    shared
}
fn value_fingerprint(value: &Value) -> u128 {
    let mut first = 0xcbf2_9ce4_8422_2325u64;
    let mut second = 0x9e37_79b9_7f4a_7c15u64;
    fingerprint_value(value, &mut first, &mut second);
    ((first as u128) << 64) | second as u128
}

fn fingerprint_bytes(bytes: &[u8], first: &mut u64, second: &mut u64) {
    for byte in bytes {
        *first ^= u64::from(*byte);
        *first = first.wrapping_mul(0x0000_0100_0000_01b3);
        *second = second.rotate_left(7) ^ u64::from(*byte);
        *second = second.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    }
}

fn fingerprint_value(value: &Value, first: &mut u64, second: &mut u64) {
    match value {
        Value::Null => fingerprint_bytes(b"z", first, second),
        Value::Bool(value) => {
            fingerprint_bytes(b"b", first, second);
            fingerprint_bytes(if *value { b"1" } else { b"0" }, first, second);
        }
        Value::Number(value) => {
            fingerprint_bytes(b"n", first, second);
            if let Some(value) = value.as_i64() {
                fingerprint_bytes(&value.to_le_bytes(), first, second);
            } else if let Some(value) = value.as_u64() {
                fingerprint_bytes(&value.to_le_bytes(), first, second);
            } else if let Some(value) = value.as_f64() {
                fingerprint_bytes(&value.to_bits().to_le_bytes(), first, second);
            }
        }
        Value::String(value) => {
            fingerprint_bytes(b"s", first, second);
            fingerprint_bytes(&(value.len() as u64).to_le_bytes(), first, second);
            fingerprint_bytes(value.as_bytes(), first, second);
        }
        Value::Array(values) => {
            fingerprint_bytes(b"a", first, second);
            fingerprint_bytes(&(values.len() as u64).to_le_bytes(), first, second);
            for value in values {
                fingerprint_value(value, first, second);
            }
        }
        Value::Object(map) => {
            fingerprint_bytes(b"o", first, second);
            fingerprint_bytes(&(map.len() as u64).to_le_bytes(), first, second);
            for (key, value) in map {
                fingerprint_bytes(&(key.len() as u64).to_le_bytes(), first, second);
                fingerprint_bytes(key.as_bytes(), first, second);
                fingerprint_value(value, first, second);
            }
        }
    }
}

fn diff_array_myers(
    path: &str,
    left: &[Value],
    right: &[Value],
    left_offset: usize,
    right_offset: usize,
    sink: &mut ChangeSink<'_>,
) {
    diff_array_myers_with_deadline(
        path,
        left,
        right,
        left_offset,
        right_offset,
        sink,
        Some(Instant::now() + Duration::from_millis(100)),
    );
}

fn diff_array_myers_with_deadline(
    path: &str,
    left: &[Value],
    right: &[Value],
    left_offset: usize,
    right_offset: usize,
    sink: &mut ChangeSink<'_>,
    deadline: Option<Instant>,
) {
    // Large arrays are aligned on stable 128-bit content fingerprints instead
    // of serialising every value to a string. Actual values are still compared
    // before any change is reported.
    let left_keys: Vec<u128> = left.iter().map(value_fingerprint).collect();
    let right_keys: Vec<u128> = right.iter().map(value_fingerprint).collect();
    let right_key_set: HashSet<u128> = right_keys.iter().copied().collect();
    let ops = if left_keys.iter().all(|key| !right_key_set.contains(key)) {
        // Disjoint fingerprints: Myers would spend O(N*M) proving there is no
        // common element. The result is exactly a single Replace range.
        vec![DiffOp::Replace {
            old_index: 0,
            old_len: left.len(),
            new_index: 0,
            new_len: right.len(),
        }]
    } else {
        // If the deadline expires, `similar` falls back to deleting the
        // remaining old range and inserting the remaining new range. Our
        // Replace handling emits every unequal pair plus both tails, so the
        // fallback is coarser but never omits a difference; `truncated` is
        // reserved for changes actually dropped by the report cap.
        capture_diff_slices_deadline(Algorithm::Myers, &left_keys, &right_keys, deadline)
    };
    for op in ops {
        if *sink.truncated {
            break;
        }
        match op {
            DiffOp::Equal {
                old_index,
                new_index,
                len,
            } => {
                if left[old_index..old_index + len] != right[new_index..new_index + len] {
                    for offset in 0..len {
                        if left[old_index + offset] == right[new_index + offset] {
                            continue;
                        }
                        diff_value(
                            &format!("{path}[{}]", right_offset + new_index + offset),
                            &left[old_index + offset],
                            &right[new_index + offset],
                            sink,
                        );
                    }
                }
            }
            DiffOp::Delete {
                old_index, old_len, ..
            } => {
                for offset in 0..old_len {
                    sink.push(StructuredChange {
                        path: format!("{path}[{}]", left_offset + old_index + offset),
                        kind: StructuredChangeKind::Removed,
                        left: Some(left[old_index + offset].clone()),
                        right: None,
                        breaking: false,
                    });
                    if *sink.truncated {
                        break;
                    }
                }
            }
            DiffOp::Insert {
                new_index, new_len, ..
            } => {
                for offset in 0..new_len {
                    sink.push(StructuredChange {
                        path: format!("{path}[{}]", right_offset + new_index + offset),
                        kind: StructuredChangeKind::Added,
                        left: None,
                        right: Some(right[new_index + offset].clone()),
                        breaking: false,
                    });
                    if *sink.truncated {
                        break;
                    }
                }
            }
            DiffOp::Replace {
                old_index,
                old_len,
                new_index,
                new_len,
            } => {
                let paired = old_len.min(new_len);
                for offset in 0..paired {
                    if left[old_index + offset] == right[new_index + offset] {
                        continue;
                    }
                    diff_value(
                        &format!("{path}[{}]", right_offset + new_index + offset),
                        &left[old_index + offset],
                        &right[new_index + offset],
                        sink,
                    );
                    if *sink.truncated {
                        break;
                    }
                }
                for offset in paired..old_len {
                    sink.push(StructuredChange {
                        path: format!("{path}[{}]", left_offset + old_index + offset),
                        kind: StructuredChangeKind::Removed,
                        left: Some(left[old_index + offset].clone()),
                        right: None,
                        breaking: false,
                    });
                }
                for offset in paired..new_len {
                    sink.push(StructuredChange {
                        path: format!("{path}[{}]", right_offset + new_index + offset),
                        kind: StructuredChangeKind::Added,
                        left: None,
                        right: Some(right[new_index + offset].clone()),
                        breaking: false,
                    });
                }
            }
        }
    }
}

impl ChangeSink<'_> {
    fn push(&mut self, change: StructuredChange) {
        if self.changes.len() < self.max_changes {
            self.changes.push(change);
        } else {
            *self.truncated = true;
        }
    }
}

#[cfg(test)]
#[path = "../../tests/unit/diff/structured.rs"]
mod tests;
