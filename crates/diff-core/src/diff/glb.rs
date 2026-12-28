//! Bounded parser for glTF Binary 2.0 (`.glb`) containers.
//!
//! A GLB file is a 12-byte little-endian header (`glTF` magic, version 2 and
//! the total byte length) followed by 4-byte aligned chunks: exactly one JSON
//! chunk first and an optional single BIN chunk after it. The JSON chunk is
//! parsed as the glTF 2.x JSON document (trailing space/NUL padding is
//! stripped before parsing) and returned under `document` so every glTF field
//! remains semantically diffable. Derived `container` and `summary` sections
//! add deterministic container/chunk metadata, scene/node hierarchy,
//! mesh/accessor validation, animation summaries and bounded SHA-256 digests
//! for the BIN chunk, bufferView slices and embedded data URIs.
//!
//! All container parsing uses checked arithmetic and explicit caps. Hashing is
//! bounded per resource and in total, and truncated digests are marked with
//! `hash_truncated: true` and the number of digested bytes. Malformed
//! containers, invalid JSON, unsupported glTF versions and invalid
//! buffer/bufferView/accessor references return an error so the engine can
//! fall back to binary comparison.

use crate::panic_guard::catch_silent;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

const GLB_MAGIC: &[u8; 4] = b"glTF";
const CHUNK_TYPE_JSON: u32 = 0x4E4F_534A;
const CHUNK_TYPE_BIN: u32 = 0x004E_4942;
const MAX_CHUNKS: usize = 1024;
const MAX_JSON_CHUNK_BYTES: usize = 64 * 1024 * 1024;
const MAX_DATA_URI_DECODED_BYTES: usize = 64 * 1024 * 1024;
const MAX_HASHED_BYTES_TOTAL: u64 = 64 * 1024 * 1024;
const MAX_HASH_BYTES_PER_RESOURCE: u64 = 16 * 1024 * 1024;
const MAX_GLTF_ITEMS: usize = 1_000_000;

const KNOWN_COLLECTIONS: [&str; 13] = [
    "scenes",
    "nodes",
    "meshes",
    "materials",
    "accessors",
    "bufferViews",
    "buffers",
    "images",
    "textures",
    "samplers",
    "animations",
    "skins",
    "cameras",
];

/// Detection helper: GLB files begin with the `glTF` magic.
pub(crate) fn looks_like_glb(bytes: &[u8]) -> bool {
    bytes.starts_with(GLB_MAGIC)
}

/// Parse a glTF Binary 2.0 (`.glb`) file into a deterministic semantic JSON
/// value.
pub fn parse_glb(bytes: &[u8]) -> Result<Value, String> {
    match catch_silent(|| parse_glb_inner(bytes)) {
        Ok(result) => result,
        Err(()) => Err("glb: parser panicked".to_string()),
    }
}

fn parse_glb_inner(bytes: &[u8]) -> Result<Value, String> {
    let ParsedContainer {
        version,
        declared_length,
        json_chunk_offset,
        json_data_offset,
        json_chunk_length,
        json_padding,
        json_bytes,
        bin_chunk,
        chunks,
    } = parse_container(bytes)?;

    let (document, asset_version) = parse_document(json_bytes)?;
    let root = document
        .as_object()
        .ok_or_else(|| "glb: glTF JSON root must be an object".to_string())?;

    // Bound the total number of entries in the collections we summarize.
    let mut total_items = 0usize;
    for key in KNOWN_COLLECTIONS {
        let len = collection(root, key)?.len();
        total_items = total_items
            .checked_add(len)
            .ok_or_else(|| "glb: glTF item count overflow".to_string())?;
        if total_items > MAX_GLTF_ITEMS {
            return Err(format!(
                "glb: glTF document exceeds the limit of {MAX_GLTF_ITEMS} items across core collections"
            ));
        }
    }

    let mut hash_budget = HashBudget::new();
    let bin_hash = bin_chunk
        .as_ref()
        .map(|chunk| bounded_hash(chunk.bytes, &mut hash_budget));
    let unknown_chunk_hashes = chunks
        .iter()
        .map(|chunk| {
            chunk
                .ignored
                .then(|| bounded_hash(chunk.bytes, &mut hash_budget))
        })
        .collect::<Vec<_>>();
    let bin_bytes = bin_chunk.as_ref().map(|chunk| chunk.bytes);

    let (buffers, buffer_summaries) = parse_buffers(root, bin_bytes)?;
    let (views, buffer_view_summaries) = parse_buffer_views(root, &buffers, &mut hash_budget)?;
    let (accessor_counts, accessor_summaries) = parse_accessors(root, &views)?;
    let (node_summaries, node_hierarchy) = parse_nodes(root)?;
    let scene_summaries = parse_scenes(root)?;
    let mesh_summaries = parse_meshes(root, &accessor_counts)?;
    let material_summaries = parse_materials(root)?;
    let image_summaries = parse_images(root, &buffer_view_summaries, &mut hash_budget)?;
    let texture_summaries = parse_textures(root)?;
    let sampler_summaries = parse_samplers(root)?;
    let animation_summaries = parse_animations(root)?;
    let skin_summaries = parse_skins(root)?;
    let camera_summaries = parse_cameras(root)?;

    let mut counts = Map::new();
    for key in KNOWN_COLLECTIONS {
        let summary_key = match key {
            "bufferViews" => "buffer_views",
            other => other,
        };
        counts.insert(
            summary_key.to_string(),
            Value::from(collection(root, key)?.len() as u64),
        );
    }

    let mut summary = Map::new();
    summary.insert("counts".to_string(), Value::Object(counts));
    summary.insert("scenes".to_string(), Value::Array(scene_summaries));
    summary.insert("nodes".to_string(), Value::Array(node_summaries));
    summary.insert("node_hierarchy".to_string(), node_hierarchy);
    summary.insert("meshes".to_string(), Value::Array(mesh_summaries));
    summary.insert("materials".to_string(), Value::Array(material_summaries));
    summary.insert("accessors".to_string(), Value::Array(accessor_summaries));
    summary.insert(
        "buffer_views".to_string(),
        Value::Array(buffer_view_summaries),
    );
    summary.insert("buffers".to_string(), Value::Array(buffer_summaries));
    summary.insert("images".to_string(), Value::Array(image_summaries));
    summary.insert("textures".to_string(), Value::Array(texture_summaries));
    summary.insert("samplers".to_string(), Value::Array(sampler_summaries));
    summary.insert("animations".to_string(), Value::Array(animation_summaries));
    summary.insert("skins".to_string(), Value::Array(skin_summaries));
    summary.insert("cameras".to_string(), Value::Array(camera_summaries));

    let mut container = Map::new();
    container.insert("magic".to_string(), Value::String("glTF".to_string()));
    container.insert("version".to_string(), Value::from(version));
    container.insert("asset_version".to_string(), Value::String(asset_version));
    container.insert(
        "declared_length".to_string(),
        Value::from(declared_length as u64),
    );
    container.insert("actual_length".to_string(), Value::from(bytes.len() as u64));
    let chunk_layout = chunks
        .iter()
        .zip(unknown_chunk_hashes.iter())
        .map(|(chunk, unknown_hash)| {
            let mut object = Map::new();
            object.insert(
                "type".to_string(),
                Value::String(chunk.type_name.to_string()),
            );
            object.insert(
                "type_code".to_string(),
                Value::String(format!("0x{:08x}", chunk.chunk_type)),
            );
            object.insert("offset".to_string(), Value::from(chunk.offset as u64));
            object.insert(
                "data_offset".to_string(),
                Value::from(chunk.data_offset as u64),
            );
            object.insert("length".to_string(), Value::from(chunk.length as u64));
            if let Some(hash) = unknown_hash {
                object.insert("ignored".to_string(), Value::Bool(true));
                insert_hash_values(&mut object, hash);
            }
            Value::Object(object)
        })
        .collect();
    container.insert("chunks".to_string(), Value::Array(chunk_layout));

    let mut json_chunk = Map::new();
    json_chunk.insert("offset".to_string(), Value::from(json_chunk_offset as u64));
    json_chunk.insert(
        "data_offset".to_string(),
        Value::from(json_data_offset as u64),
    );
    json_chunk.insert("length".to_string(), Value::from(json_chunk_length as u64));
    json_chunk.insert(
        "trailing_padding_bytes".to_string(),
        Value::from(json_padding as u64),
    );
    container.insert("json_chunk".to_string(), Value::Object(json_chunk));

    let bin_chunk_value = match (&bin_chunk, &bin_hash) {
        (Some(chunk), Some(hash)) => {
            let mut object = Map::new();
            object.insert("offset".to_string(), Value::from(chunk.offset as u64));
            object.insert(
                "data_offset".to_string(),
                Value::from(chunk.data_offset as u64),
            );
            object.insert("length".to_string(), Value::from(chunk.length as u64));
            insert_hash_values(&mut object, hash);
            Value::Object(object)
        }
        _ => Value::Null,
    };
    container.insert("bin_chunk".to_string(), bin_chunk_value);

    let mut out = Map::new();
    out.insert("format".to_string(), Value::String("glb".to_string()));
    out.insert("container".to_string(), Value::Object(container));
    out.insert("document".to_string(), document);
    out.insert("summary".to_string(), Value::Object(summary));
    Ok(Value::Object(out))
}

struct ChunkLayout<'a> {
    chunk_type: u32,
    type_name: &'static str,
    ignored: bool,
    offset: usize,
    data_offset: usize,
    length: usize,
    bytes: &'a [u8],
}

struct BinChunk<'a> {
    offset: usize,
    data_offset: usize,
    length: usize,
    bytes: &'a [u8],
}

struct ParsedContainer<'a> {
    version: u32,
    declared_length: usize,
    json_chunk_offset: usize,
    json_data_offset: usize,
    json_chunk_length: usize,
    json_padding: usize,
    json_bytes: &'a [u8],
    bin_chunk: Option<BinChunk<'a>>,
    chunks: Vec<ChunkLayout<'a>>,
}

fn read_u32_le(bytes: &[u8], offset: usize, context: &str) -> Result<u32, String> {
    let end = offset
        .checked_add(4)
        .ok_or_else(|| format!("glb: {context} offset overflow"))?;
    let slice = bytes
        .get(offset..end)
        .ok_or_else(|| format!("glb: truncated {context}"))?;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn parse_container(bytes: &[u8]) -> Result<ParsedContainer<'_>, String> {
    if bytes.len() < 12 {
        return Err(format!(
            "glb: truncated header ({} bytes, need 12)",
            bytes.len()
        ));
    }
    if &bytes[..4] != GLB_MAGIC {
        return Err("glb: invalid magic (expected 'glTF')".to_string());
    }
    let version = read_u32_le(bytes, 4, "header version")?;
    if version != 2 {
        return Err(format!(
            "glb: unsupported container version {version} (expected 2)"
        ));
    }
    let declared_u32 = read_u32_le(bytes, 8, "declared length")?;
    let declared_length = usize::try_from(declared_u32)
        .map_err(|_| "glb: declared length does not fit in address space".to_string())?;
    if declared_length < 12 {
        return Err(format!(
            "glb: declared length {declared_length} is smaller than the 12-byte header"
        ));
    }
    if declared_length != bytes.len() {
        return Err(format!(
            "glb: declared length {declared_length} does not match actual input length {}",
            bytes.len()
        ));
    }

    let mut offset = 12usize;
    let mut chunks = Vec::new();
    // (chunk offset, data offset, chunk length, payload)
    let mut json_payload: Option<(usize, usize, usize, &[u8])> = None;
    let mut bin_payload: Option<BinChunk<'_>> = None;

    while offset < declared_length {
        if chunks.len() >= MAX_CHUNKS {
            return Err(format!(
                "glb: container exceeds the {MAX_CHUNKS}-chunk limit"
            ));
        }
        let remaining = declared_length.saturating_sub(offset);
        if remaining < 8 {
            return Err(format!("glb: truncated chunk header at offset {offset}"));
        }
        let chunk_offset = offset;
        let chunk_length_u32 = read_u32_le(bytes, offset, "chunk length")?;
        let chunk_type = read_u32_le(bytes, offset + 4, "chunk type")?;
        let data_offset = offset
            .checked_add(8)
            .ok_or_else(|| "glb: chunk offset overflow".to_string())?;
        let chunk_length = usize::try_from(chunk_length_u32)
            .map_err(|_| "glb: chunk length does not fit in address space".to_string())?;
        if chunk_length == 0 {
            return Err(format!("glb: zero-length chunk at offset {chunk_offset}"));
        }
        if !chunk_length.is_multiple_of(4) {
            return Err(format!(
                "glb: chunk at offset {chunk_offset} has length {chunk_length}, which is not 4-byte aligned"
            ));
        }
        let chunk_end = data_offset
            .checked_add(chunk_length)
            .ok_or_else(|| "glb: chunk range overflow".to_string())?;
        if chunk_end > declared_length || chunk_end > bytes.len() {
            return Err(format!(
                "glb: chunk at offset {chunk_offset} extends beyond the declared length"
            ));
        }
        let payload = &bytes[data_offset..chunk_end];
        let (type_name, ignored) = match chunk_type {
            CHUNK_TYPE_JSON => {
                if json_payload.is_some() {
                    return Err("glb: duplicate JSON chunk".to_string());
                }
                if !chunks.is_empty() {
                    return Err("glb: JSON chunk must be the first chunk".to_string());
                }
                if chunk_length > MAX_JSON_CHUNK_BYTES {
                    return Err(format!(
                        "glb: JSON chunk length {chunk_length} exceeds the {MAX_JSON_CHUNK_BYTES}-byte limit"
                    ));
                }
                json_payload = Some((chunk_offset, data_offset, chunk_length, payload));
                ("JSON", false)
            }
            CHUNK_TYPE_BIN => {
                if json_payload.is_none() {
                    return Err("glb: BIN chunk must appear after the JSON chunk".to_string());
                }
                if bin_payload.is_some() {
                    return Err("glb: duplicate BIN chunk".to_string());
                }
                if chunks.len() != 1 {
                    return Err("glb: BIN chunk must be the second chunk".to_string());
                }
                bin_payload = Some(BinChunk {
                    offset: chunk_offset,
                    data_offset,
                    length: chunk_length,
                    bytes: payload,
                });
                ("BIN", false)
            }
            other => {
                if json_payload.is_none() {
                    return Err(format!(
                        "glb: unknown chunk type 0x{other:08x} appears before the JSON chunk"
                    ));
                }
                // glTF 2.0 clients must ignore unknown chunks. They are kept
                // in the layout and hashed so payload changes still diff.
                ("UNKNOWN", true)
            }
        };
        chunks.push(ChunkLayout {
            chunk_type,
            type_name,
            ignored,
            offset: chunk_offset,
            data_offset,
            length: chunk_length,
            bytes: payload,
        });
        offset = chunk_end;
    }
    if offset != declared_length {
        return Err("glb: chunk layout does not fill the declared length".to_string());
    }
    let (json_chunk_offset, json_data_offset, json_chunk_length, payload) =
        json_payload.ok_or_else(|| "glb: missing JSON chunk".to_string())?;
    let trimmed = trim_json_padding(payload);
    let json_padding = json_chunk_length
        .checked_sub(trimmed.len())
        .ok_or_else(|| "glb: internal JSON padding error".to_string())?;
    if trimmed.is_empty() {
        return Err("glb: JSON chunk is empty".to_string());
    }

    Ok(ParsedContainer {
        version,
        declared_length,
        json_chunk_offset,
        json_data_offset,
        json_chunk_length,
        json_padding,
        json_bytes: trimmed,
        bin_chunk: bin_payload,
        chunks,
    })
}

fn trim_json_padding(bytes: &[u8]) -> &[u8] {
    let mut end = bytes.len();
    while end > 0 && matches!(bytes[end - 1], b' ' | 0) {
        end -= 1;
    }
    &bytes[..end]
}

fn parse_document(trimmed: &[u8]) -> Result<(Value, String), String> {
    let value: Value = serde_json::from_slice(trimmed)
        .map_err(|error| format!("glb: invalid JSON chunk: {error}"))?;
    let asset_version = {
        let root = value
            .as_object()
            .ok_or_else(|| "glb: glTF JSON root must be an object".to_string())?;
        let asset = root
            .get("asset")
            .and_then(Value::as_object)
            .ok_or_else(|| "glb: glTF document is missing the asset object".to_string())?;
        let version = asset
            .get("version")
            .and_then(Value::as_str)
            .ok_or_else(|| "glb: glTF asset.version must be a string".to_string())?;
        validate_gltf_version(version)?;
        version.to_string()
    };
    Ok((value, asset_version))
}

fn validate_gltf_version(version: &str) -> Result<(), String> {
    let mut parts = version.split('.');
    let major = parts.next().unwrap_or("");
    if major != "2" {
        return Err(format!(
            "glb: unsupported glTF asset.version '{version}' (expected 2.x)"
        ));
    }
    for part in parts {
        if part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(format!("glb: invalid glTF asset.version '{version}'"));
        }
    }
    Ok(())
}

fn collection<'a>(root: &'a Map<String, Value>, key: &str) -> Result<&'a [Value], String> {
    match root.get(key) {
        None => Ok(&[]),
        Some(Value::Array(items)) => Ok(items.as_slice()),
        Some(_) => Err(format!("glb: '{key}' must be a JSON array")),
    }
}

fn entry_object<'a>(
    items: &'a [Value],
    collection: &str,
    index: usize,
) -> Result<&'a Map<String, Value>, String> {
    items
        .get(index)
        .and_then(Value::as_object)
        .ok_or_else(|| format!("glb: {collection}[{index}] must be an object"))
}

fn opt_string<'a>(
    obj: &'a Map<String, Value>,
    key: &str,
    context: &str,
) -> Result<Option<&'a str>, String> {
    match obj.get(key) {
        None => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.as_str())),
        Some(_) => Err(format!("glb: {context}.{key} must be a string")),
    }
}

fn req_string<'a>(
    obj: &'a Map<String, Value>,
    key: &str,
    context: &str,
) -> Result<&'a str, String> {
    opt_string(obj, key, context)?.ok_or_else(|| format!("glb: {context}.{key} is required"))
}

fn opt_u64(obj: &Map<String, Value>, key: &str, context: &str) -> Result<Option<u64>, String> {
    match obj.get(key) {
        None => Ok(None),
        Some(value) => value
            .as_u64()
            .map(Some)
            .ok_or_else(|| format!("glb: {context}.{key} must be a non-negative integer")),
    }
}

fn req_u64(obj: &Map<String, Value>, key: &str, context: &str) -> Result<u64, String> {
    opt_u64(obj, key, context)?.ok_or_else(|| format!("glb: {context}.{key} is required"))
}

fn opt_bool(obj: &Map<String, Value>, key: &str, context: &str) -> Result<Option<bool>, String> {
    match obj.get(key) {
        None => Ok(None),
        Some(Value::Bool(value)) => Ok(Some(*value)),
        Some(_) => Err(format!("glb: {context}.{key} must be a boolean")),
    }
}

fn string_value(value: Option<&str>) -> Value {
    value
        .map(|value| Value::String(value.to_string()))
        .unwrap_or(Value::Null)
}

fn u64_array(value: &Value, context: &str) -> Result<Vec<u64>, String> {
    let items = value
        .as_array()
        .ok_or_else(|| format!("glb: {context} must be an array"))?;
    if items.len() > MAX_GLTF_ITEMS {
        return Err(format!(
            "glb: {context} has {} entries, exceeding the {MAX_GLTF_ITEMS}-item limit",
            items.len()
        ));
    }
    let mut out = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let value = item
            .as_u64()
            .ok_or_else(|| format!("glb: {context}[{index}] must be a non-negative integer"))?;
        out.push(value);
    }
    Ok(out)
}

struct HashBudget {
    remaining_hashed_bytes: u64,
}

impl HashBudget {
    fn new() -> Self {
        Self {
            remaining_hashed_bytes: MAX_HASHED_BYTES_TOTAL,
        }
    }
}

struct BoundedHash {
    byte_length: u64,
    hashed_bytes: u64,
    sha256: Option<String>,
    truncated: bool,
}

fn sha256_hex(data: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let digest = Sha256::digest(data);
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        out.push(HEX[usize::from(byte >> 4)] as char);
        out.push(HEX[usize::from(byte & 0x0f)] as char);
    }
    out
}

fn bounded_hash(bytes: &[u8], budget: &mut HashBudget) -> BoundedHash {
    let byte_length = bytes.len() as u64;
    if bytes.is_empty() {
        return BoundedHash {
            byte_length: 0,
            hashed_bytes: 0,
            sha256: Some(sha256_hex(&[])),
            truncated: false,
        };
    }
    let allowed = byte_length
        .min(MAX_HASH_BYTES_PER_RESOURCE)
        .min(budget.remaining_hashed_bytes);
    if allowed == 0 {
        return BoundedHash {
            byte_length,
            hashed_bytes: 0,
            sha256: None,
            truncated: true,
        };
    }
    let take = match usize::try_from(allowed) {
        Ok(value) if value <= bytes.len() => value,
        _ => bytes.len(),
    };
    let digest = sha256_hex(&bytes[..take]);
    let used = take as u64;
    budget.remaining_hashed_bytes = budget.remaining_hashed_bytes.saturating_sub(used);
    BoundedHash {
        byte_length,
        hashed_bytes: used,
        sha256: Some(digest),
        truncated: used < byte_length,
    }
}

fn insert_hash_values(object: &mut Map<String, Value>, hash: &BoundedHash) {
    object.insert(
        "sha256".to_string(),
        hash.sha256
            .as_ref()
            .map(|value| Value::String(value.clone()))
            .unwrap_or(Value::Null),
    );
    object.insert("hashed_bytes".to_string(), Value::from(hash.hashed_bytes));
    object.insert("hash_truncated".to_string(), Value::Bool(hash.truncated));
}

struct ParsedDataUri {
    media_type: Option<String>,
    base64: bool,
    bytes: Vec<u8>,
}

fn parse_data_uri(uri: &str, context: &str) -> Result<ParsedDataUri, String> {
    let rest = uri
        .strip_prefix("data:")
        .ok_or_else(|| format!("glb: {context} is not a data URI"))?;
    let (metadata, payload) = rest
        .split_once(',')
        .ok_or_else(|| format!("glb: {context} data URI is missing the ',' payload separator"))?;
    let mut media_type: Option<String> = None;
    let mut base64 = false;
    for (index, part) in metadata.split(';').enumerate() {
        if part.eq_ignore_ascii_case("base64") {
            base64 = true;
        } else if index == 0 && !part.is_empty() && media_type.is_none() {
            media_type = Some(part.to_string());
        }
    }
    let bytes = if base64 {
        let estimated = payload.len().saturating_mul(3) / 4;
        if estimated > MAX_DATA_URI_DECODED_BYTES {
            return Err(format!(
                "glb: {context} data URI exceeds the {MAX_DATA_URI_DECODED_BYTES}-byte limit"
            ));
        }
        let decoded = BASE64
            .decode(payload.as_bytes())
            .map_err(|error| format!("glb: {context} has invalid base64 data URI: {error}"))?;
        if decoded.len() > MAX_DATA_URI_DECODED_BYTES {
            return Err(format!(
                "glb: {context} data URI exceeds the {MAX_DATA_URI_DECODED_BYTES}-byte limit"
            ));
        }
        decoded
    } else {
        decode_percent_payload(payload, MAX_DATA_URI_DECODED_BYTES, context)?
    };
    Ok(ParsedDataUri {
        media_type,
        base64,
        bytes,
    })
}

fn decode_percent_payload(payload: &str, limit: usize, context: &str) -> Result<Vec<u8>, String> {
    let bytes = payload.as_bytes();
    let mut out = Vec::with_capacity(bytes.len().min(limit));
    let mut index = 0usize;
    while index < bytes.len() {
        if out.len() >= limit {
            return Err(format!(
                "glb: {context} data URI exceeds the {limit}-byte limit"
            ));
        }
        if bytes[index] == b'%' {
            let high = bytes
                .get(index + 1)
                .copied()
                .and_then(hex_nibble)
                .ok_or_else(|| format!("glb: {context} has an invalid percent escape"))?;
            let low = bytes
                .get(index + 2)
                .copied()
                .and_then(hex_nibble)
                .ok_or_else(|| format!("glb: {context} has an invalid percent escape"))?;
            out.push((high << 4) | low);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    Ok(out)
}

fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

enum BufferPayload<'a> {
    Bin(&'a [u8]),
    DataUri(Vec<u8>),
}

struct ResolvedBuffer<'a> {
    source: &'static str,
    byte_length: u64,
    payload: Option<BufferPayload<'a>>,
}

fn parse_buffers<'a>(
    root: &Map<String, Value>,
    bin_bytes: Option<&'a [u8]>,
) -> Result<(Vec<ResolvedBuffer<'a>>, Vec<Value>), String> {
    let items = collection(root, "buffers")?;
    let mut resolved = Vec::with_capacity(items.len());
    let mut summaries = Vec::with_capacity(items.len());
    for (index, _item) in items.iter().enumerate() {
        let context = format!("buffers[{index}]");
        let obj = entry_object(items, "buffers", index)?;
        let name = opt_string(obj, "name", &context)?;
        let byte_length = req_u64(obj, "byteLength", &context)?;
        if byte_length == 0 {
            return Err(format!("glb: {context}.byteLength must be at least 1"));
        }
        let uri = opt_string(obj, "uri", &context)?;
        let mut summary = Map::new();
        summary.insert("index".to_string(), Value::from(index as u64));
        summary.insert("name".to_string(), string_value(name));
        summary.insert("byte_length".to_string(), Value::from(byte_length));
        let (source, payload) = match uri {
            None => {
                if index != 0 {
                    return Err(format!(
                        "glb: {context} has no uri; only buffers[0] can reference the GLB BIN chunk"
                    ));
                }
                let bin = bin_bytes.ok_or_else(|| {
                    "glb: buffers[0] has no uri but the file has no BIN chunk".to_string()
                })?;
                let bin_len = bin.len() as u64;
                if byte_length > bin_len {
                    return Err(format!(
                        "glb: {context}.byteLength {byte_length} exceeds the BIN chunk length {bin_len}"
                    ));
                }
                let padding = bin_len - byte_length;
                summary.insert("uri_kind".to_string(), Value::String("bin".to_string()));
                summary.insert("uri".to_string(), Value::Null);
                summary.insert("data_uri".to_string(), Value::Null);
                summary.insert("actual_length".to_string(), Value::from(bin_len));
                summary.insert("bin_padding_bytes".to_string(), Value::from(padding));
                ("bin", Some(BufferPayload::Bin(bin)))
            }
            Some(uri) => {
                if uri.starts_with("data:") {
                    let parsed = parse_data_uri(uri, &format!("{context}.uri"))?;
                    let decoded_len = parsed.bytes.len() as u64;
                    if byte_length > decoded_len {
                        return Err(format!(
                            "glb: {context}.byteLength {byte_length} exceeds the decoded data URI length {decoded_len}"
                        ));
                    }
                    let mut data_uri = Map::new();
                    data_uri.insert(
                        "media_type".to_string(),
                        string_value(parsed.media_type.as_deref()),
                    );
                    data_uri.insert("base64".to_string(), Value::Bool(parsed.base64));
                    data_uri.insert("byte_length".to_string(), Value::from(decoded_len));
                    summary.insert(
                        "uri_kind".to_string(),
                        Value::String("data_uri".to_string()),
                    );
                    summary.insert("uri".to_string(), Value::Null);
                    summary.insert("data_uri".to_string(), Value::Object(data_uri));
                    summary.insert("actual_length".to_string(), Value::from(decoded_len));
                    summary.insert("bin_padding_bytes".to_string(), Value::Null);
                    ("data_uri", Some(BufferPayload::DataUri(parsed.bytes)))
                } else {
                    summary.insert(
                        "uri_kind".to_string(),
                        Value::String("external_uri".to_string()),
                    );
                    summary.insert("uri".to_string(), Value::String(uri.to_string()));
                    summary.insert("data_uri".to_string(), Value::Null);
                    summary.insert("actual_length".to_string(), Value::Null);
                    summary.insert("bin_padding_bytes".to_string(), Value::Null);
                    ("external_uri", None)
                }
            }
        };
        resolved.push(ResolvedBuffer {
            source,
            byte_length,
            payload,
        });
        summaries.push(Value::Object(summary));
    }
    Ok((resolved, summaries))
}

struct ViewInfo {
    byte_offset: u64,
    byte_length: u64,
    byte_stride: Option<u64>,
}

fn parse_buffer_views(
    root: &Map<String, Value>,
    buffers: &[ResolvedBuffer<'_>],
    budget: &mut HashBudget,
) -> Result<(Vec<ViewInfo>, Vec<Value>), String> {
    let items = collection(root, "bufferViews")?;
    let mut views = Vec::with_capacity(items.len());
    let mut summaries = Vec::with_capacity(items.len());
    for (index, _item) in items.iter().enumerate() {
        let context = format!("bufferViews[{index}]");
        let obj = entry_object(items, "bufferViews", index)?;
        let name = opt_string(obj, "name", &context)?;
        let buffer_index = req_u64(obj, "buffer", &context)?;
        let buffer_usize = usize::try_from(buffer_index)
            .map_err(|_| format!("glb: {context}.buffer index {buffer_index} is out of range"))?;
        let buffer = buffers.get(buffer_usize).ok_or_else(|| {
            format!(
                "glb: {context}.buffer index {buffer_index} is out of range ({} buffers)",
                buffers.len()
            )
        })?;
        let byte_offset = opt_u64(obj, "byteOffset", &context)?.unwrap_or(0);
        let byte_length = req_u64(obj, "byteLength", &context)?;
        if byte_length == 0 {
            return Err(format!("glb: {context}.byteLength must be at least 1"));
        }
        let end = byte_offset
            .checked_add(byte_length)
            .ok_or_else(|| format!("glb: {context} byte range overflows"))?;
        if end > buffer.byte_length {
            return Err(format!(
                "glb: {context} range {byte_offset}..{end} exceeds buffer[{buffer_usize}].byteLength {}",
                buffer.byte_length
            ));
        }
        let byte_stride = opt_u64(obj, "byteStride", &context)?;
        if let Some(stride) = byte_stride
            && (!(4..=252).contains(&stride) || !stride.is_multiple_of(4))
        {
            return Err(format!(
                "glb: {context}.byteStride {stride} must be a multiple of 4 in 4..=252"
            ));
        }
        let target = opt_u64(obj, "target", &context)?;
        let mut summary = Map::new();
        summary.insert("index".to_string(), Value::from(index as u64));
        summary.insert("name".to_string(), string_value(name));
        summary.insert("buffer".to_string(), Value::from(buffer_index));
        summary.insert("byte_offset".to_string(), Value::from(byte_offset));
        summary.insert("byte_length".to_string(), Value::from(byte_length));
        summary.insert(
            "byte_stride".to_string(),
            byte_stride.map(Value::from).unwrap_or(Value::Null),
        );
        summary.insert(
            "target".to_string(),
            target.map(Value::from).unwrap_or(Value::Null),
        );
        summary.insert(
            "source".to_string(),
            Value::String(buffer.source.to_string()),
        );
        if let Some(payload) = &buffer.payload {
            let data: &[u8] = match payload {
                BufferPayload::Bin(data) => data,
                BufferPayload::DataUri(data) => data.as_slice(),
            };
            let start = usize::try_from(byte_offset)
                .map_err(|_| format!("glb: {context}.byteOffset is too large"))?;
            let length = usize::try_from(byte_length)
                .map_err(|_| format!("glb: {context}.byteLength is too large"))?;
            let slice_end = start
                .checked_add(length)
                .ok_or_else(|| format!("glb: {context} slice range overflows"))?;
            let slice = data.get(start..slice_end).ok_or_else(|| {
                format!(
                    "glb: {context} slice {start}..{slice_end} is out of bounds of resolved buffer data ({} bytes)",
                    data.len()
                )
            })?;
            summary.insert("available".to_string(), Value::Bool(true));
            let hash = bounded_hash(slice, budget);
            insert_hash_values(&mut summary, &hash);
        } else {
            summary.insert("available".to_string(), Value::Bool(false));
            summary.insert("sha256".to_string(), Value::Null);
            summary.insert("hashed_bytes".to_string(), Value::from(0u64));
            summary.insert("hash_truncated".to_string(), Value::Bool(false));
        }
        views.push(ViewInfo {
            byte_offset,
            byte_length,
            byte_stride,
        });
        summaries.push(Value::Object(summary));
    }
    Ok((views, summaries))
}

#[derive(Clone, Copy)]
enum AccessorType {
    Scalar,
    Vec2,
    Vec3,
    Vec4,
    Mat2,
    Mat3,
    Mat4,
}

fn parse_accessor_type(text: &str, context: &str) -> Result<AccessorType, String> {
    match text {
        "SCALAR" => Ok(AccessorType::Scalar),
        "VEC2" => Ok(AccessorType::Vec2),
        "VEC3" => Ok(AccessorType::Vec3),
        "VEC4" => Ok(AccessorType::Vec4),
        "MAT2" => Ok(AccessorType::Mat2),
        "MAT3" => Ok(AccessorType::Mat3),
        "MAT4" => Ok(AccessorType::Mat4),
        other => Err(format!(
            "glb: {context}.type '{other}' is not a valid accessor type"
        )),
    }
}

fn component_byte_size(component_type: u64, context: &str) -> Result<u64, String> {
    match component_type {
        5120 | 5121 => Ok(1),
        5122 | 5123 => Ok(2),
        5125 | 5126 => Ok(4),
        other => Err(format!(
            "glb: {context}.componentType {other} is not a valid glTF componentType"
        )),
    }
}

fn matrix_column_bytes(rows: u64, component_size: u64, context: &str) -> Result<u64, String> {
    let raw = rows
        .checked_mul(component_size)
        .ok_or_else(|| format!("glb: {context} element size overflow"))?;
    let remainder = raw % 4;
    if remainder == 0 {
        Ok(raw)
    } else {
        raw.checked_add(4 - remainder)
            .ok_or_else(|| format!("glb: {context} element size overflow"))
    }
}

fn accessor_element_bytes(
    accessor_type: AccessorType,
    component_size: u64,
    context: &str,
) -> Result<u64, String> {
    match accessor_type {
        AccessorType::Scalar => Ok(component_size),
        AccessorType::Vec2 => component_size
            .checked_mul(2)
            .ok_or_else(|| format!("glb: {context} element size overflow")),
        AccessorType::Vec3 => component_size
            .checked_mul(3)
            .ok_or_else(|| format!("glb: {context} element size overflow")),
        AccessorType::Vec4 => component_size
            .checked_mul(4)
            .ok_or_else(|| format!("glb: {context} element size overflow")),
        AccessorType::Mat2 => matrix_column_bytes(2, component_size, context)?
            .checked_mul(2)
            .ok_or_else(|| format!("glb: {context} element size overflow")),
        AccessorType::Mat3 => matrix_column_bytes(3, component_size, context)?
            .checked_mul(3)
            .ok_or_else(|| format!("glb: {context} element size overflow")),
        AccessorType::Mat4 => matrix_column_bytes(4, component_size, context)?
            .checked_mul(4)
            .ok_or_else(|| format!("glb: {context} element size overflow")),
    }
}

fn resolve_view<'a>(
    views: &'a [ViewInfo],
    index: u64,
    context: &str,
    field: &str,
) -> Result<&'a ViewInfo, String> {
    let view_index = usize::try_from(index)
        .map_err(|_| format!("glb: {context}.{field} index {index} is out of range"))?;
    views.get(view_index).ok_or_else(|| {
        format!(
            "glb: {context}.{field} index {index} is out of range ({} bufferViews)",
            views.len()
        )
    })
}

fn parse_accessors(
    root: &Map<String, Value>,
    views: &[ViewInfo],
) -> Result<(Vec<u64>, Vec<Value>), String> {
    let items = collection(root, "accessors")?;
    let mut counts = Vec::with_capacity(items.len());
    let mut summaries = Vec::with_capacity(items.len());
    for (index, _item) in items.iter().enumerate() {
        let context = format!("accessors[{index}]");
        let obj = entry_object(items, "accessors", index)?;
        let name = opt_string(obj, "name", &context)?;
        let component_type = req_u64(obj, "componentType", &context)?;
        let component_size = component_byte_size(component_type, &context)?;
        let type_name = req_string(obj, "type", &context)?;
        let accessor_type = parse_accessor_type(type_name, &context)?;
        let element_bytes = accessor_element_bytes(accessor_type, component_size, &context)?;
        let count = req_u64(obj, "count", &context)?;
        if count == 0 {
            return Err(format!("glb: {context}.count must be at least 1"));
        }
        let byte_offset = opt_u64(obj, "byteOffset", &context)?.unwrap_or(0);
        if !byte_offset.is_multiple_of(component_size) {
            return Err(format!(
                "glb: {context}.byteOffset {byte_offset} is not aligned to component size {component_size}"
            ));
        }
        let normalized = opt_bool(obj, "normalized", &context)?.unwrap_or(false);
        let buffer_view_index = opt_u64(obj, "bufferView", &context)?;
        let mut effective_stride: Option<u64> = None;
        let mut required_bytes: Option<u64> = None;

        if let Some(view_index) = buffer_view_index {
            let view = resolve_view(views, view_index, &context, "bufferView")?;
            let stride = match view.byte_stride {
                Some(stride) => {
                    if stride < element_bytes {
                        return Err(format!(
                            "glb: {context} element size {element_bytes} exceeds bufferViews[{view_index}].byteStride {stride}"
                        ));
                    }
                    stride
                }
                None => element_bytes,
            };
            let absolute_offset = view
                .byte_offset
                .checked_add(byte_offset)
                .ok_or_else(|| format!("glb: {context} offset overflows"))?;
            if !absolute_offset.is_multiple_of(component_size) {
                return Err(format!(
                    "glb: {context} absolute offset {absolute_offset} is not aligned to component size {component_size}"
                ));
            }
            let last_element_offset = stride
                .checked_mul(count - 1)
                .ok_or_else(|| format!("glb: {context} stride range overflows"))?;
            let range_end = byte_offset
                .checked_add(last_element_offset)
                .and_then(|value| value.checked_add(element_bytes))
                .ok_or_else(|| format!("glb: {context} range overflows"))?;
            if range_end > view.byte_length {
                return Err(format!(
                    "glb: {context} range {byte_offset}..{range_end} exceeds bufferViews[{view_index}].byteLength {}",
                    view.byte_length
                ));
            }
            effective_stride = Some(stride);
            required_bytes = Some(range_end);
        }

        let sparse_summary = match obj.get("sparse") {
            None => Value::Null,
            Some(sparse_value) => {
                let sparse_context = format!("{context}.sparse");
                let sparse = sparse_value
                    .as_object()
                    .ok_or_else(|| format!("glb: {sparse_context} must be an object"))?;
                let sparse_count = req_u64(sparse, "count", &sparse_context)?;
                if sparse_count == 0 || sparse_count > count {
                    return Err(format!(
                        "glb: {sparse_context}.count {sparse_count} must be in 1..={count}"
                    ));
                }
                let indices_obj = sparse
                    .get("indices")
                    .and_then(Value::as_object)
                    .ok_or_else(|| format!("glb: {sparse_context}.indices must be an object"))?;
                let indices_context = format!("{sparse_context}.indices");
                let indices_view_index = req_u64(indices_obj, "bufferView", &indices_context)?;
                let indices_view =
                    resolve_view(views, indices_view_index, &indices_context, "bufferView")?;
                let indices_byte_offset =
                    opt_u64(indices_obj, "byteOffset", &indices_context)?.unwrap_or(0);
                let indices_component_type =
                    req_u64(indices_obj, "componentType", &indices_context)?;
                let indices_component_size = match indices_component_type {
                    5121 => 1u64,
                    5123 => 2u64,
                    5125 => 4u64,
                    other => {
                        return Err(format!(
                            "glb: {indices_context}.componentType {other} must be 5121, 5123 or 5125"
                        ));
                    }
                };
                if !indices_byte_offset.is_multiple_of(indices_component_size) {
                    return Err(format!(
                        "glb: {indices_context}.byteOffset {indices_byte_offset} is not aligned to component size {indices_component_size}"
                    ));
                }
                let indices_bytes = sparse_count
                    .checked_mul(indices_component_size)
                    .ok_or_else(|| format!("glb: {indices_context} range overflows"))?;
                let indices_end = indices_byte_offset
                    .checked_add(indices_bytes)
                    .ok_or_else(|| format!("glb: {indices_context} range overflows"))?;
                if indices_end > indices_view.byte_length {
                    return Err(format!(
                        "glb: {indices_context} range {indices_byte_offset}..{indices_end} exceeds bufferViews[{indices_view_index}].byteLength {}",
                        indices_view.byte_length
                    ));
                }
                let values_obj = sparse
                    .get("values")
                    .and_then(Value::as_object)
                    .ok_or_else(|| format!("glb: {sparse_context}.values must be an object"))?;
                let values_context = format!("{sparse_context}.values");
                let values_view_index = req_u64(values_obj, "bufferView", &values_context)?;
                let values_view =
                    resolve_view(views, values_view_index, &values_context, "bufferView")?;
                let values_byte_offset =
                    opt_u64(values_obj, "byteOffset", &values_context)?.unwrap_or(0);
                let values_bytes = sparse_count
                    .checked_mul(element_bytes)
                    .ok_or_else(|| format!("glb: {values_context} range overflows"))?;
                let values_end = values_byte_offset
                    .checked_add(values_bytes)
                    .ok_or_else(|| format!("glb: {values_context} range overflows"))?;
                if values_end > values_view.byte_length {
                    return Err(format!(
                        "glb: {values_context} range {values_byte_offset}..{values_end} exceeds bufferViews[{values_view_index}].byteLength {}",
                        values_view.byte_length
                    ));
                }
                let mut sparse_map = Map::new();
                sparse_map.insert("count".to_string(), Value::from(sparse_count));
                sparse_map.insert(
                    "indices_buffer_view".to_string(),
                    Value::from(indices_view_index),
                );
                sparse_map.insert(
                    "indices_byte_offset".to_string(),
                    Value::from(indices_byte_offset),
                );
                sparse_map.insert(
                    "indices_component_type".to_string(),
                    Value::from(indices_component_type),
                );
                sparse_map.insert(
                    "values_buffer_view".to_string(),
                    Value::from(values_view_index),
                );
                sparse_map.insert(
                    "values_byte_offset".to_string(),
                    Value::from(values_byte_offset),
                );
                Value::Object(sparse_map)
            }
        };

        let mut summary = Map::new();
        summary.insert("index".to_string(), Value::from(index as u64));
        summary.insert("name".to_string(), string_value(name));
        summary.insert("component_type".to_string(), Value::from(component_type));
        summary.insert("component_size".to_string(), Value::from(component_size));
        summary.insert("type".to_string(), Value::String(type_name.to_string()));
        summary.insert("count".to_string(), Value::from(count));
        summary.insert("byte_offset".to_string(), Value::from(byte_offset));
        summary.insert("normalized".to_string(), Value::Bool(normalized));
        summary.insert(
            "buffer_view".to_string(),
            buffer_view_index.map(Value::from).unwrap_or(Value::Null),
        );
        summary.insert(
            "byte_stride".to_string(),
            effective_stride.map(Value::from).unwrap_or(Value::Null),
        );
        summary.insert("element_bytes".to_string(), Value::from(element_bytes));
        summary.insert(
            "required_bytes".to_string(),
            required_bytes.map(Value::from).unwrap_or(Value::Null),
        );
        summary.insert("sparse".to_string(), sparse_summary);
        summary.insert("valid".to_string(), Value::Bool(true));
        counts.push(count);
        summaries.push(Value::Object(summary));
    }
    Ok((counts, summaries))
}

fn validated_number_array(
    value: &Value,
    expected_len: usize,
    context: &str,
) -> Result<Vec<Value>, String> {
    let items = value
        .as_array()
        .ok_or_else(|| format!("glb: {context} must be an array"))?;
    if items.len() != expected_len {
        return Err(format!(
            "glb: {context} must contain {expected_len} numbers"
        ));
    }
    if items.iter().any(|item| !item.is_number()) {
        return Err(format!("glb: {context} must contain only numbers"));
    }
    Ok(items.clone())
}

fn parse_nodes(root: &Map<String, Value>) -> Result<(Vec<Value>, Value), String> {
    let items = collection(root, "nodes")?;
    let node_count = items.len();
    let mut summaries = Vec::with_capacity(node_count);
    let mut node_children: Vec<Vec<usize>> = Vec::with_capacity(node_count);
    let mut invalid_children: Vec<Value> = Vec::new();
    for (index, _item) in items.iter().enumerate() {
        let context = format!("nodes[{index}]");
        let obj = entry_object(items, "nodes", index)?;
        let name = opt_string(obj, "name", &context)?;
        let mesh = opt_u64(obj, "mesh", &context)?;
        let camera = opt_u64(obj, "camera", &context)?;
        let skin = opt_u64(obj, "skin", &context)?;
        let raw_children = match obj.get("children") {
            Some(value) => u64_array(value, &format!("{context}.children"))?,
            None => Vec::new(),
        };
        let mut valid_children = Vec::with_capacity(raw_children.len());
        for child_u64 in raw_children {
            match usize::try_from(child_u64)
                .ok()
                .filter(|child| *child < node_count)
            {
                Some(child) => valid_children.push(child),
                None => invalid_children.push(Value::Array(vec![
                    Value::from(index as u64),
                    Value::from(child_u64),
                ])),
            }
        }
        let mut transform = Map::new();
        for (key, expected_len) in [
            ("matrix", 16usize),
            ("translation", 3usize),
            ("rotation", 4usize),
            ("scale", 3usize),
        ] {
            if let Some(value) = obj.get(key) {
                transform.insert(
                    key.to_string(),
                    Value::Array(validated_number_array(
                        value,
                        expected_len,
                        &format!("{context}.{key}"),
                    )?),
                );
            }
        }
        let children_values = valid_children
            .iter()
            .map(|&child| Value::from(child as u64))
            .collect::<Vec<_>>();
        let mut summary = Map::new();
        summary.insert("index".to_string(), Value::from(index as u64));
        summary.insert("name".to_string(), string_value(name));
        summary.insert("children".to_string(), Value::Array(children_values));
        summary.insert(
            "mesh".to_string(),
            mesh.map(Value::from).unwrap_or(Value::Null),
        );
        summary.insert(
            "camera".to_string(),
            camera.map(Value::from).unwrap_or(Value::Null),
        );
        summary.insert(
            "skin".to_string(),
            skin.map(Value::from).unwrap_or(Value::Null),
        );
        summary.insert("transform".to_string(), Value::Object(transform));
        summaries.push(Value::Object(summary));
        node_children.push(valid_children);
    }

    let mut child_has_parent = vec![false; node_count];
    let mut edges = Vec::new();
    for (parent, children) in node_children.iter().enumerate() {
        for &child in children {
            if let Some(flag) = child_has_parent.get_mut(child) {
                *flag = true;
            }
            edges.push(Value::Array(vec![
                Value::from(parent as u64),
                Value::from(child as u64),
            ]));
        }
    }
    let roots = (0..node_count)
        .filter(|&index| !child_has_parent.get(index).copied().unwrap_or(true))
        .map(|index| Value::from(index as u64))
        .collect::<Vec<_>>();

    let mut state = vec![0u8; node_count];
    let mut depth = vec![0u64; node_count];
    let mut max_depth: u64 = 0;
    let mut has_cycle = false;
    let mut cycle_nodes = BTreeSet::new();
    for start in 0..node_count {
        if state.get(start).copied().unwrap_or(0) != 0 {
            continue;
        }
        if let Some(slot) = state.get_mut(start) {
            *slot = 1;
        }
        let mut stack = vec![(start, 0usize)];
        while let Some((node, next_child)) = stack.pop() {
            let Some(children) = node_children.get(node) else {
                continue;
            };
            if next_child >= children.len() {
                if let Some(slot) = state.get_mut(node) {
                    *slot = 2;
                }
                continue;
            }
            stack.push((node, next_child + 1));
            let child = children[next_child];
            match state.get(child).copied().unwrap_or(2) {
                0 => {
                    if let Some(slot) = state.get_mut(child) {
                        *slot = 1;
                    }
                    let child_depth = depth.get(node).copied().unwrap_or(0).saturating_add(1);
                    if let Some(slot) = depth.get_mut(child) {
                        *slot = child_depth;
                    }
                    if child_depth > max_depth {
                        max_depth = child_depth;
                    }
                    stack.push((child, 0));
                }
                1 => {
                    has_cycle = true;
                    cycle_nodes.insert(child);
                }
                _ => {}
            }
        }
    }

    let mut hierarchy = Map::new();
    hierarchy.insert("roots".to_string(), Value::Array(roots));
    hierarchy.insert("edges".to_string(), Value::Array(edges));
    hierarchy.insert("max_depth".to_string(), Value::from(max_depth));
    hierarchy.insert("has_cycle".to_string(), Value::Bool(has_cycle));
    hierarchy.insert(
        "cycle_nodes".to_string(),
        Value::Array(
            cycle_nodes
                .into_iter()
                .map(|node| Value::from(node as u64))
                .collect(),
        ),
    );
    hierarchy.insert(
        "invalid_children".to_string(),
        Value::Array(invalid_children),
    );
    Ok((summaries, Value::Object(hierarchy)))
}

fn parse_scenes(root: &Map<String, Value>) -> Result<Vec<Value>, String> {
    let items = collection(root, "scenes")?;
    let mut summaries = Vec::with_capacity(items.len());
    for (index, _item) in items.iter().enumerate() {
        let context = format!("scenes[{index}]");
        let obj = entry_object(items, "scenes", index)?;
        let name = opt_string(obj, "name", &context)?;
        let nodes = match obj.get("nodes") {
            Some(value) => u64_array(value, &format!("{context}.nodes"))?,
            None => Vec::new(),
        };
        let node_count = nodes.len();
        let mut summary = Map::new();
        summary.insert("index".to_string(), Value::from(index as u64));
        summary.insert("name".to_string(), string_value(name));
        summary.insert(
            "nodes".to_string(),
            Value::Array(nodes.into_iter().map(Value::from).collect()),
        );
        summary.insert("node_count".to_string(), Value::from(node_count as u64));
        summaries.push(Value::Object(summary));
    }
    Ok(summaries)
}

fn parse_meshes(root: &Map<String, Value>, accessor_counts: &[u64]) -> Result<Vec<Value>, String> {
    let items = collection(root, "meshes")?;
    let mut summaries = Vec::with_capacity(items.len());
    for (index, _item) in items.iter().enumerate() {
        let context = format!("meshes[{index}]");
        let obj = entry_object(items, "meshes", index)?;
        let name = opt_string(obj, "name", &context)?;
        let primitives = match obj.get("primitives") {
            Some(value) => value
                .as_array()
                .ok_or_else(|| format!("glb: {context}.primitives must be an array"))?
                .as_slice(),
            None => &[],
        };
        if primitives.len() > MAX_GLTF_ITEMS {
            return Err(format!(
                "glb: {context}.primitives exceeds the {MAX_GLTF_ITEMS}-item limit"
            ));
        }
        let mut primitive_summaries = Vec::with_capacity(primitives.len());
        for (primitive_index, primitive) in primitives.iter().enumerate() {
            let primitive_context = format!("{context}.primitives[{primitive_index}]");
            let primitive_obj = primitive
                .as_object()
                .ok_or_else(|| format!("glb: {primitive_context} must be an object"))?;
            let empty_attributes = Map::new();
            let attributes_obj = match primitive_obj.get("attributes") {
                Some(value) => value.as_object().ok_or_else(|| {
                    format!("glb: {primitive_context}.attributes must be an object")
                })?,
                None => &empty_attributes,
            };
            let mut sorted_attributes: BTreeMap<String, u64> = BTreeMap::new();
            for (attribute_name, value) in attributes_obj {
                let accessor_index = value.as_u64().ok_or_else(|| {
                    format!(
                        "glb: {primitive_context}.attributes.{attribute_name} must be a non-negative integer"
                    )
                })?;
                sorted_attributes.insert(attribute_name.clone(), accessor_index);
            }
            let mut attributes = Map::new();
            let mut value_counts = Map::new();
            for (attribute_name, accessor_index) in sorted_attributes {
                attributes.insert(attribute_name.clone(), Value::from(accessor_index));
                let count = usize::try_from(accessor_index)
                    .ok()
                    .and_then(|accessor| accessor_counts.get(accessor))
                    .copied();
                value_counts.insert(
                    attribute_name,
                    count.map(Value::from).unwrap_or(Value::Null),
                );
            }
            let attribute_count = attributes.len() as u64;
            let indices = opt_u64(primitive_obj, "indices", &primitive_context)?;
            let indices_value_count = indices
                .and_then(|accessor_index| {
                    usize::try_from(accessor_index)
                        .ok()
                        .and_then(|accessor| accessor_counts.get(accessor))
                        .copied()
                })
                .map(Value::from)
                .unwrap_or(Value::Null);
            let material = opt_u64(primitive_obj, "material", &primitive_context)?;
            let mode = opt_u64(primitive_obj, "mode", &primitive_context)?.unwrap_or(4);
            let target_count = match primitive_obj.get("targets") {
                None => 0u64,
                Some(Value::Array(targets)) => {
                    if targets.len() > MAX_GLTF_ITEMS {
                        return Err(format!(
                            "glb: {primitive_context}.targets exceeds the {MAX_GLTF_ITEMS}-item limit"
                        ));
                    }
                    for (target_index, target) in targets.iter().enumerate() {
                        if !target.is_object() {
                            return Err(format!(
                                "glb: {primitive_context}.targets[{target_index}] must be an object"
                            ));
                        }
                    }
                    targets.len() as u64
                }
                Some(_) => {
                    return Err(format!("glb: {primitive_context}.targets must be an array"));
                }
            };
            let mut summary = Map::new();
            summary.insert("attributes".to_string(), Value::Object(attributes));
            summary.insert("attribute_count".to_string(), Value::from(attribute_count));
            summary.insert("value_counts".to_string(), Value::Object(value_counts));
            summary.insert(
                "indices".to_string(),
                indices.map(Value::from).unwrap_or(Value::Null),
            );
            summary.insert("indices_value_count".to_string(), indices_value_count);
            summary.insert(
                "material".to_string(),
                material.map(Value::from).unwrap_or(Value::Null),
            );
            summary.insert("mode".to_string(), Value::from(mode));
            summary.insert("target_count".to_string(), Value::from(target_count));
            primitive_summaries.push(Value::Object(summary));
        }
        let mut summary = Map::new();
        summary.insert("index".to_string(), Value::from(index as u64));
        summary.insert("name".to_string(), string_value(name));
        summary.insert(
            "primitive_count".to_string(),
            Value::from(primitive_summaries.len() as u64),
        );
        summary.insert("primitives".to_string(), Value::Array(primitive_summaries));
        summaries.push(Value::Object(summary));
    }
    Ok(summaries)
}

fn parse_materials(root: &Map<String, Value>) -> Result<Vec<Value>, String> {
    let items = collection(root, "materials")?;
    let mut summaries = Vec::with_capacity(items.len());
    for (index, _item) in items.iter().enumerate() {
        let context = format!("materials[{index}]");
        let obj = entry_object(items, "materials", index)?;
        let name = opt_string(obj, "name", &context)?;
        let mut summary = Map::new();
        summary.insert("index".to_string(), Value::from(index as u64));
        summary.insert("name".to_string(), string_value(name));
        summaries.push(Value::Object(summary));
    }
    Ok(summaries)
}

fn summary_sha256(summaries: &[Value], index: u64) -> Value {
    usize::try_from(index)
        .ok()
        .and_then(|index| summaries.get(index))
        .and_then(|summary| summary.get("sha256"))
        .cloned()
        .unwrap_or(Value::Null)
}

fn parse_images(
    root: &Map<String, Value>,
    buffer_view_summaries: &[Value],
    budget: &mut HashBudget,
) -> Result<Vec<Value>, String> {
    let items = collection(root, "images")?;
    let mut summaries = Vec::with_capacity(items.len());
    for (index, _item) in items.iter().enumerate() {
        let context = format!("images[{index}]");
        let obj = entry_object(items, "images", index)?;
        let name = opt_string(obj, "name", &context)?;
        let mime_type = opt_string(obj, "mimeType", &context)?;
        let buffer_view = opt_u64(obj, "bufferView", &context)?;
        let uri = opt_string(obj, "uri", &context)?;
        let (uri_kind, uri_value, data_uri_value) = match uri {
            Some(uri) if uri.starts_with("data:") => {
                let parsed = parse_data_uri(uri, &format!("{context}.uri"))?;
                let hash = bounded_hash(&parsed.bytes, budget);
                let mut data_uri = Map::new();
                data_uri.insert(
                    "media_type".to_string(),
                    string_value(parsed.media_type.as_deref()),
                );
                data_uri.insert("base64".to_string(), Value::Bool(parsed.base64));
                data_uri.insert("byte_length".to_string(), Value::from(hash.byte_length));
                insert_hash_values(&mut data_uri, &hash);
                ("data_uri", Value::Null, Value::Object(data_uri))
            }
            Some(uri) => ("external_uri", Value::String(uri.to_string()), Value::Null),
            None => {
                let kind = if buffer_view.is_some() {
                    "buffer_view"
                } else {
                    "none"
                };
                (kind, Value::Null, Value::Null)
            }
        };
        let buffer_view_sha256 = buffer_view
            .map(|view| summary_sha256(buffer_view_summaries, view))
            .unwrap_or(Value::Null);
        let mut summary = Map::new();
        summary.insert("index".to_string(), Value::from(index as u64));
        summary.insert("name".to_string(), string_value(name));
        summary.insert("mime_type".to_string(), string_value(mime_type));
        summary.insert("uri_kind".to_string(), Value::String(uri_kind.to_string()));
        summary.insert("uri".to_string(), uri_value);
        summary.insert("data_uri".to_string(), data_uri_value);
        summary.insert(
            "buffer_view".to_string(),
            buffer_view.map(Value::from).unwrap_or(Value::Null),
        );
        summary.insert("buffer_view_sha256".to_string(), buffer_view_sha256);
        summaries.push(Value::Object(summary));
    }
    Ok(summaries)
}

fn parse_textures(root: &Map<String, Value>) -> Result<Vec<Value>, String> {
    let items = collection(root, "textures")?;
    let mut summaries = Vec::with_capacity(items.len());
    for (index, _item) in items.iter().enumerate() {
        let context = format!("textures[{index}]");
        let obj = entry_object(items, "textures", index)?;
        let name = opt_string(obj, "name", &context)?;
        let source = opt_u64(obj, "source", &context)?;
        let sampler = opt_u64(obj, "sampler", &context)?;
        let mut summary = Map::new();
        summary.insert("index".to_string(), Value::from(index as u64));
        summary.insert("name".to_string(), string_value(name));
        summary.insert(
            "source".to_string(),
            source.map(Value::from).unwrap_or(Value::Null),
        );
        summary.insert(
            "sampler".to_string(),
            sampler.map(Value::from).unwrap_or(Value::Null),
        );
        summaries.push(Value::Object(summary));
    }
    Ok(summaries)
}

fn parse_samplers(root: &Map<String, Value>) -> Result<Vec<Value>, String> {
    let items = collection(root, "samplers")?;
    let mut summaries = Vec::with_capacity(items.len());
    for (index, _item) in items.iter().enumerate() {
        let context = format!("samplers[{index}]");
        let obj = entry_object(items, "samplers", index)?;
        let name = opt_string(obj, "name", &context)?;
        let mag_filter = opt_u64(obj, "magFilter", &context)?;
        let min_filter = opt_u64(obj, "minFilter", &context)?;
        let wrap_s = opt_u64(obj, "wrapS", &context)?;
        let wrap_t = opt_u64(obj, "wrapT", &context)?;
        let mut summary = Map::new();
        summary.insert("index".to_string(), Value::from(index as u64));
        summary.insert("name".to_string(), string_value(name));
        summary.insert(
            "mag_filter".to_string(),
            mag_filter.map(Value::from).unwrap_or(Value::Null),
        );
        summary.insert(
            "min_filter".to_string(),
            min_filter.map(Value::from).unwrap_or(Value::Null),
        );
        summary.insert(
            "wrap_s".to_string(),
            wrap_s.map(Value::from).unwrap_or(Value::Null),
        );
        summary.insert(
            "wrap_t".to_string(),
            wrap_t.map(Value::from).unwrap_or(Value::Null),
        );
        summaries.push(Value::Object(summary));
    }
    Ok(summaries)
}

fn parse_animations(root: &Map<String, Value>) -> Result<Vec<Value>, String> {
    let items = collection(root, "animations")?;
    let mut summaries = Vec::with_capacity(items.len());
    for (index, _item) in items.iter().enumerate() {
        let context = format!("animations[{index}]");
        let obj = entry_object(items, "animations", index)?;
        let name = opt_string(obj, "name", &context)?;
        let channels = match obj.get("channels") {
            Some(value) => value
                .as_array()
                .ok_or_else(|| format!("glb: {context}.channels must be an array"))?
                .as_slice(),
            None => &[],
        };
        if channels.len() > MAX_GLTF_ITEMS {
            return Err(format!(
                "glb: {context}.channels exceeds the {MAX_GLTF_ITEMS}-item limit"
            ));
        }
        let mut channel_summaries = Vec::with_capacity(channels.len());
        for (channel_index, channel) in channels.iter().enumerate() {
            let channel_context = format!("{context}.channels[{channel_index}]");
            let channel_obj = channel
                .as_object()
                .ok_or_else(|| format!("glb: {channel_context} must be an object"))?;
            let sampler = opt_u64(channel_obj, "sampler", &channel_context)?;
            let (target_node, target_path) = match channel_obj.get("target") {
                None => (None, None),
                Some(value) => {
                    let target = value.as_object().ok_or_else(|| {
                        format!("glb: {channel_context}.target must be an object")
                    })?;
                    let node = opt_u64(target, "node", &format!("{channel_context}.target"))?;
                    let path = opt_string(target, "path", &format!("{channel_context}.target"))?;
                    (node, path.map(str::to_string))
                }
            };
            let mut summary = Map::new();
            summary.insert(
                "sampler".to_string(),
                sampler.map(Value::from).unwrap_or(Value::Null),
            );
            summary.insert(
                "node".to_string(),
                target_node.map(Value::from).unwrap_or(Value::Null),
            );
            summary.insert(
                "path".to_string(),
                target_path.map(Value::String).unwrap_or(Value::Null),
            );
            channel_summaries.push(Value::Object(summary));
        }
        let samplers = match obj.get("samplers") {
            Some(value) => value
                .as_array()
                .ok_or_else(|| format!("glb: {context}.samplers must be an array"))?
                .as_slice(),
            None => &[],
        };
        if samplers.len() > MAX_GLTF_ITEMS {
            return Err(format!(
                "glb: {context}.samplers exceeds the {MAX_GLTF_ITEMS}-item limit"
            ));
        }
        let mut sampler_summaries = Vec::with_capacity(samplers.len());
        for (sampler_index, sampler) in samplers.iter().enumerate() {
            let sampler_context = format!("{context}.samplers[{sampler_index}]");
            let sampler_obj = sampler
                .as_object()
                .ok_or_else(|| format!("glb: {sampler_context} must be an object"))?;
            let input = opt_u64(sampler_obj, "input", &sampler_context)?;
            let output = opt_u64(sampler_obj, "output", &sampler_context)?;
            let interpolation = opt_string(sampler_obj, "interpolation", &sampler_context)?;
            let mut summary = Map::new();
            summary.insert(
                "input".to_string(),
                input.map(Value::from).unwrap_or(Value::Null),
            );
            summary.insert(
                "output".to_string(),
                output.map(Value::from).unwrap_or(Value::Null),
            );
            summary.insert("interpolation".to_string(), string_value(interpolation));
            sampler_summaries.push(Value::Object(summary));
        }
        let channel_count = channel_summaries.len() as u64;
        let sampler_count = sampler_summaries.len() as u64;
        let mut summary = Map::new();
        summary.insert("index".to_string(), Value::from(index as u64));
        summary.insert("name".to_string(), string_value(name));
        summary.insert("channel_count".to_string(), Value::from(channel_count));
        summary.insert("sampler_count".to_string(), Value::from(sampler_count));
        summary.insert("channels".to_string(), Value::Array(channel_summaries));
        summary.insert("samplers".to_string(), Value::Array(sampler_summaries));
        summaries.push(Value::Object(summary));
    }
    Ok(summaries)
}

fn parse_skins(root: &Map<String, Value>) -> Result<Vec<Value>, String> {
    let items = collection(root, "skins")?;
    let mut summaries = Vec::with_capacity(items.len());
    for (index, _item) in items.iter().enumerate() {
        let context = format!("skins[{index}]");
        let obj = entry_object(items, "skins", index)?;
        let name = opt_string(obj, "name", &context)?;
        let joints = match obj.get("joints") {
            Some(value) => u64_array(value, &format!("{context}.joints"))?,
            None => Vec::new(),
        };
        let joint_count = joints.len();
        let skeleton = opt_u64(obj, "skeleton", &context)?;
        let inverse_bind_matrices = opt_u64(obj, "inverseBindMatrices", &context)?;
        let mut summary = Map::new();
        summary.insert("index".to_string(), Value::from(index as u64));
        summary.insert("name".to_string(), string_value(name));
        summary.insert("joint_count".to_string(), Value::from(joint_count as u64));
        summary.insert(
            "joints".to_string(),
            Value::Array(joints.into_iter().map(Value::from).collect()),
        );
        summary.insert(
            "skeleton".to_string(),
            skeleton.map(Value::from).unwrap_or(Value::Null),
        );
        summary.insert(
            "inverse_bind_matrices".to_string(),
            inverse_bind_matrices
                .map(Value::from)
                .unwrap_or(Value::Null),
        );
        summaries.push(Value::Object(summary));
    }
    Ok(summaries)
}

fn parse_cameras(root: &Map<String, Value>) -> Result<Vec<Value>, String> {
    let items = collection(root, "cameras")?;
    let mut summaries = Vec::with_capacity(items.len());
    for (index, _item) in items.iter().enumerate() {
        let context = format!("cameras[{index}]");
        let obj = entry_object(items, "cameras", index)?;
        let name = opt_string(obj, "name", &context)?;
        let camera_type = opt_string(obj, "type", &context)?;
        let mut summary = Map::new();
        summary.insert("index".to_string(), Value::from(index as u64));
        summary.insert("name".to_string(), string_value(name));
        summary.insert("type".to_string(), string_value(camera_type));
        summaries.push(Value::Object(summary));
    }
    Ok(summaries)
}

#[cfg(test)]
#[path = "../../tests/unit/diff/glb.rs"]
mod tests;
