use serde_json::{Map, Value, json};
use std::collections::BTreeSet;
use std::io::Read as _;
use ttf_parser::name_id;
use ttf_parser::opentype_layout::LayoutTable;
use ttf_parser::{Face, PlatformId, Tag, fonts_in_collection};

const MAX_FONT_BYTES: usize = 256 * 1024 * 1024;
const MAX_TTC_FACES: u32 = 1024;

pub fn parse_font(bytes: &[u8]) -> Result<Value, String> {
    let owned;
    let sfnt: &[u8] = if bytes.starts_with(b"wOFF") {
        owned = decode_woff(bytes)?;
        &owned
    } else if bytes.starts_with(b"wOF2") {
        let declared_length = validate_woff2(bytes)?;
        owned = woff2_patched::convert_woff2_to_ttf(&mut &bytes[..declared_length])
            .map_err(|error| format!("WOFF2: {error}"))?;
        if owned.len() > MAX_FONT_BYTES {
            return Err("WOFF2 font exceeds size limit".to_string());
        }
        &owned
    } else {
        bytes
    };
    let face_count = collection_face_count(sfnt)?;
    let mut faces = Vec::with_capacity(face_count as usize);
    for index in 0..face_count {
        let face = Face::parse(sfnt, index).map_err(|error| {
            if face_count > 1 {
                format!("face {index}: {error}")
            } else {
                error.to_string()
            }
        })?;
        faces.push(parse_face(&face));
    }
    let mut face_iter = faces.into_iter();
    let Some(mut root) = face_iter.next() else {
        return Err("font has no faces".to_string());
    };
    let remaining: Vec<Map<String, Value>> = face_iter.collect();
    if !remaining.is_empty() {
        let mut all_faces = Vec::with_capacity(remaining.len() + 1);
        all_faces.push(Value::Object(root.clone()));
        all_faces.extend(remaining.into_iter().map(Value::Object));
        root.insert("faces".to_string(), Value::Array(all_faces));
    }
    Ok(Value::Object(root))
}

fn parse_face(face: &Face<'_>) -> Map<String, Value> {
    let mut root = Map::new();
    root.insert(
        "family".to_string(),
        Value::String(font_name(face, name_id::FAMILY).unwrap_or_default()),
    );
    root.insert(
        "subfamily".to_string(),
        Value::String(font_name(face, name_id::SUBFAMILY).unwrap_or_default()),
    );
    root.insert(
        "full_name".to_string(),
        Value::String(font_name(face, name_id::FULL_NAME).unwrap_or_default()),
    );
    root.insert(
        "post_script_name".to_string(),
        Value::String(font_name(face, name_id::POST_SCRIPT_NAME).unwrap_or_default()),
    );
    root.insert(
        "version".to_string(),
        Value::String(font_name(face, name_id::VERSION).unwrap_or_default()),
    );
    for (key, id) in [
        ("copyright", name_id::COPYRIGHT_NOTICE),
        ("unique_id", name_id::UNIQUE_ID),
        ("typographic_family", name_id::TYPOGRAPHIC_FAMILY),
        ("typographic_subfamily", name_id::TYPOGRAPHIC_SUBFAMILY),
        ("manufacturer", name_id::MANUFACTURER),
        ("designer", name_id::DESIGNER),
        ("vendor_url", name_id::VENDOR_URL),
        ("designer_url", name_id::DESIGNER_URL),
        ("license", name_id::LICENSE),
        ("license_url", name_id::LICENSE_URL),
    ] {
        root.insert(
            key.to_string(),
            Value::String(font_name(face, id).unwrap_or_default()),
        );
    }
    root.insert("units_per_em".to_string(), Value::from(face.units_per_em()));
    root.insert("ascender".to_string(), Value::from(face.ascender()));
    root.insert("descender".to_string(), Value::from(face.descender()));
    root.insert("line_gap".to_string(), Value::from(face.line_gap()));
    root.insert(
        "number_of_glyphs".to_string(),
        Value::from(face.number_of_glyphs()),
    );
    root.insert("weight".to_string(), Value::from(face.weight().to_number()));
    root.insert("width".to_string(), Value::from(face.width().to_number()));
    root.insert("bold".to_string(), Value::Bool(face.is_bold()));
    root.insert("italic".to_string(), Value::Bool(face.is_italic()));
    root.insert("monospaced".to_string(), Value::Bool(face.is_monospaced()));
    root.insert("italic_angle".to_string(), json!(face.italic_angle()));

    let os2 = face.tables().os2;
    let raw_os2 = face.raw_face().table(Tag::from_bytes(b"OS/2"));
    let fs_selection = raw_os2
        .and_then(|data| data.get(62..64))
        .map(|bytes| u16::from_be_bytes([bytes[0], bytes[1]]));
    insert_optional(
        &mut root,
        "os2_version",
        os2.map(|table| Value::from(table.version)),
    );
    insert_optional(
        &mut root,
        "vendor_id",
        raw_os2
            .and_then(|data| data.get(58..62))
            .map(|bytes| Value::String(vendor_id(bytes))),
    );
    insert_optional(&mut root, "fs_selection", fs_selection.map(Value::from));
    root.insert(
        "regular".to_string(),
        Value::Bool(fs_selection.is_some_and(|flags| flags & (1 << 6) != 0)),
    );
    root.insert("oblique".to_string(), Value::Bool(face.is_oblique()));
    root.insert(
        "typographic_metrics".to_string(),
        Value::Bool(os2.is_some_and(|table| table.use_typographic_metrics())),
    );
    insert_optional(
        &mut root,
        "embedding",
        os2.and_then(|table| table.permissions())
            .map(|permissions| Value::String(permissions_label(permissions).to_string())),
    );
    root.insert(
        "subsetting_allowed".to_string(),
        Value::Bool(os2.is_some_and(|table| table.is_subsetting_allowed())),
    );
    root.insert(
        "outline_embedding_allowed".to_string(),
        Value::Bool(os2.is_some_and(|table| table.is_outline_embedding_allowed())),
    );
    insert_optional(
        &mut root,
        "typographic_ascender",
        os2.map(|table| Value::from(table.typographic_ascender())),
    );
    insert_optional(
        &mut root,
        "typographic_descender",
        os2.map(|table| Value::from(table.typographic_descender())),
    );
    insert_optional(
        &mut root,
        "typographic_line_gap",
        os2.map(|table| Value::from(table.typographic_line_gap())),
    );
    insert_optional(
        &mut root,
        "windows_ascender",
        os2.map(|table| Value::from(table.windows_ascender())),
    );
    insert_optional(
        &mut root,
        "windows_descender",
        os2.map(|table| Value::from(table.windows_descender())),
    );
    insert_optional(&mut root, "x_height", face.x_height().map(Value::from));
    insert_optional(
        &mut root,
        "capital_height",
        face.capital_height().map(Value::from),
    );
    let underline = face.underline_metrics();
    insert_optional(
        &mut root,
        "underline_position",
        underline.map(|metrics| Value::from(metrics.position)),
    );
    insert_optional(
        &mut root,
        "underline_thickness",
        underline.map(|metrics| Value::from(metrics.thickness)),
    );
    let strikeout = face.strikeout_metrics();
    insert_optional(
        &mut root,
        "strikeout_position",
        strikeout.map(|metrics| Value::from(metrics.position)),
    );
    insert_optional(
        &mut root,
        "strikeout_thickness",
        strikeout.map(|metrics| Value::from(metrics.thickness)),
    );
    let bbox = face.global_bounding_box();
    root.insert(
        "global_bounding_box".to_string(),
        json!([bbox.x_min, bbox.y_min, bbox.x_max, bbox.y_max]),
    );
    root.insert("variable".to_string(), Value::Bool(face.is_variable()));
    let axes: Vec<Value> = face
        .variation_axes()
        .into_iter()
        .map(|axis| {
            json!({
                "tag": axis.tag.to_string(),
                "min": axis.min_value,
                "default": axis.def_value,
                "max": axis.max_value,
                "hidden": axis.hidden,
            })
        })
        .collect();
    root.insert("variation_axes".to_string(), Value::Array(axes));

    let (gsub_features, gsub_scripts) = layout_tags(face.tables().gsub);
    root.insert("gsub_features".to_string(), Value::Array(gsub_features));
    root.insert("gsub_scripts".to_string(), Value::Array(gsub_scripts));
    let (gpos_features, gpos_scripts) = layout_tags(face.tables().gpos);
    root.insert("gpos_features".to_string(), Value::Array(gpos_features));
    root.insert("gpos_scripts".to_string(), Value::Array(gpos_scripts));

    let advances: Vec<Value> = (32u8..=126)
        .map(|code| {
            let advance = face
                .glyph_index(char::from(code))
                .and_then(|glyph| face.glyph_hor_advance(glyph))
                .unwrap_or(0);
            Value::from(advance)
        })
        .collect();
    root.insert("ascii_advances".to_string(), Value::Array(advances));

    let mut mapped = Vec::new();
    if let Some(cmap) = face.tables().cmap {
        for subtable in cmap.subtables {
            if !subtable.is_unicode() {
                continue;
            }
            subtable.codepoints(|code| {
                if let Some(character) = char::from_u32(code)
                    && let Some(glyph) = face.glyph_index(character)
                {
                    mapped.push((code, glyph));
                }
            });
        }
    }
    mapped.sort_unstable_by_key(|(code, _)| *code);
    mapped.dedup_by_key(|(code, _)| *code);

    let mut coverage = Vec::new();
    let mut unicode_advances = Map::new();
    let mut range_start = None;
    let mut range_end = 0u32;
    for &(code, glyph) in &mapped {
        unicode_advances.insert(
            format!("U+{code:04X}"),
            Value::from(face.glyph_hor_advance(glyph).unwrap_or(0)),
        );
        match range_start {
            None => {
                range_start = Some(code);
                range_end = code;
            }
            Some(_) if code == range_end + 1 => range_end = code,
            Some(start) => {
                coverage.push(json!([start, range_end]));
                range_start = Some(code);
                range_end = code;
            }
        }
    }
    if let Some(start) = range_start {
        coverage.push(json!([start, range_end]));
    }
    let mut width_metrics = Map::new();
    width_metrics.insert(
        "unicode_codepoint_count".to_string(),
        Value::from(mapped.len() as u64),
    );
    width_metrics.insert("unicode_coverage".to_string(), Value::Array(coverage));
    width_metrics.insert(
        "unicode_advances".to_string(),
        Value::Object(unicode_advances),
    );
    root.insert("width_metrics".to_string(), Value::Object(width_metrics));

    root
}

fn layout_tags(layout: Option<LayoutTable<'_>>) -> (Vec<Value>, Vec<Value>) {
    let mut features = BTreeSet::new();
    let mut scripts = BTreeSet::new();
    if let Some(layout) = layout {
        for feature in layout.features {
            features.insert(feature.tag.to_string());
        }
        for script in layout.scripts {
            scripts.insert(script.tag.to_string());
        }
    }
    (
        features.into_iter().map(Value::String).collect(),
        scripts.into_iter().map(Value::String).collect(),
    )
}

fn insert_optional(root: &mut Map<String, Value>, key: &str, value: Option<Value>) {
    root.insert(key.to_string(), value.unwrap_or(Value::Null));
}

fn permissions_label(permissions: ttf_parser::Permissions) -> &'static str {
    use ttf_parser::Permissions;
    match permissions {
        Permissions::Installable => "installable",
        Permissions::Restricted => "restricted",
        Permissions::PreviewAndPrint => "preview_and_print",
        Permissions::Editable => "editable",
    }
}

fn vendor_id(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes)
        .trim_end_matches([' ', '\0'])
        .to_string()
}

fn collection_face_count(sfnt: &[u8]) -> Result<u32, String> {
    let Some(count) = fonts_in_collection(sfnt) else {
        return Ok(1);
    };
    if count == 0 {
        return Err("font collection contains no faces".to_string());
    }
    if count > MAX_TTC_FACES {
        return Err(format!("font collection has too many faces ({count})"));
    }
    if sfnt.len() < 12 {
        return Err("truncated font collection header".to_string());
    }
    let version = be_u32(sfnt, 4)?;
    if !matches!(version, 0x0001_0000 | 0x0002_0000) {
        return Err(format!(
            "unsupported font collection version {version:#010x}"
        ));
    }
    let header_len = 12usize
        .checked_add(
            (count as usize)
                .checked_mul(4)
                .ok_or_else(|| "font collection header overflow".to_string())?,
        )
        .ok_or_else(|| "font collection header overflow".to_string())?;
    if header_len > sfnt.len() {
        return Err("truncated font collection header".to_string());
    }
    Ok(count)
}

fn decode_woff(bytes: &[u8]) -> Result<Vec<u8>, String> {
    if bytes.len() < 44 {
        return Err("truncated WOFF header".to_string());
    }
    let declared_length = be_u32(bytes, 8)? as usize;
    if declared_length < 44 {
        return Err("invalid WOFF length".to_string());
    }
    if declared_length > bytes.len() {
        return Err("truncated WOFF file".to_string());
    }
    let file = &bytes[..declared_length];
    let flavor = be_u32(file, 4)?;
    if !matches!(flavor, 0x0001_0000 | 0x7472_7565 | 0x4F54_544F) {
        return Err("unsupported WOFF flavor".to_string());
    }
    if be_u16(file, 14)? != 0 {
        return Err("invalid WOFF reserved field".to_string());
    }
    let table_count = usize::from(be_u16(file, 12)?);
    if table_count == 0 {
        return Err("WOFF contains no tables".to_string());
    }
    if table_count > 4095 {
        return Err("WOFF contains too many tables".to_string());
    }
    let directory_end = 44usize
        .checked_add(
            table_count
                .checked_mul(20)
                .ok_or_else(|| "WOFF table directory overflow".to_string())?,
        )
        .ok_or_else(|| "WOFF table directory overflow".to_string())?;
    if directory_end > file.len() {
        return Err("truncated WOFF table directory".to_string());
    }
    let total_sfnt_size = be_u32(file, 16)? as usize;
    if total_sfnt_size == 0 || total_sfnt_size > MAX_FONT_BYTES {
        return Err("invalid WOFF uncompressed size".to_string());
    }

    let mut tables = Vec::with_capacity(table_count);
    let mut ranges = Vec::with_capacity(table_count);
    let mut total_original = 0usize;
    for index in 0..table_count {
        let base = 44 + index * 20;
        let tag = [file[base], file[base + 1], file[base + 2], file[base + 3]];
        let offset = be_u32(file, base + 4)? as usize;
        let compressed_length = be_u32(file, base + 8)? as usize;
        let original_length = be_u32(file, base + 12)? as usize;
        let checksum = be_u32(file, base + 16)?;
        if compressed_length > original_length {
            return Err("WOFF compressed table exceeds original length".to_string());
        }
        if !offset.is_multiple_of(4) {
            return Err("misaligned WOFF table offset".to_string());
        }
        if original_length > MAX_FONT_BYTES {
            return Err("WOFF table exceeds size limit".to_string());
        }
        total_original = total_original
            .checked_add(original_length)
            .ok_or_else(|| "WOFF table size overflow".to_string())?;
        if total_original > MAX_FONT_BYTES {
            return Err("WOFF tables exceed size limit".to_string());
        }
        let end = offset
            .checked_add(compressed_length)
            .ok_or_else(|| "WOFF table offset overflow".to_string())?;
        if end > file.len() {
            return Err("truncated WOFF table data".to_string());
        }
        if compressed_length > 0 {
            if offset < directory_end {
                return Err("WOFF table overlaps header".to_string());
            }
            ranges.push((offset, end));
        }
        let raw = &file[offset..end];
        let data = if compressed_length < original_length {
            let mut decoder = flate2::read::ZlibDecoder::new(raw).take(original_length as u64 + 1);
            // The declared length is untrusted until the bounded decode
            // finishes; grow lazily instead of reserving the full claim up
            // front from a tiny compressed table.
            let mut decoded = Vec::with_capacity(original_length.min(64 * 1024));
            decoder
                .read_to_end(&mut decoded)
                .map_err(|error| format!("WOFF zlib: {error}"))?;
            decoded
        } else {
            raw.to_vec()
        };
        if data.len() != original_length {
            return Err("WOFF table size mismatch".to_string());
        }
        tables.push((tag, checksum, original_length as u32, data));
    }
    tables.sort_by_key(|table| table.0);
    if tables.windows(2).any(|pair| pair[0].0 == pair[1].0) {
        return Err("WOFF contains duplicate tables".to_string());
    }
    ranges.sort_unstable();
    if ranges.windows(2).any(|pair| pair[1].0 < pair[0].1) {
        return Err("WOFF tables overlap".to_string());
    }

    let data_start = 12 + table_count * 16;
    let mut offset = data_start;
    let mut offsets = Vec::with_capacity(table_count);
    for (_, _, _, data) in &tables {
        offsets.push(offset as u32);
        offset += (data.len() + 3) & !3;
    }
    let mut sfnt = Vec::with_capacity(offset);
    sfnt.extend_from_slice(&flavor.to_be_bytes());
    sfnt.extend_from_slice(&(table_count as u16).to_be_bytes());
    let mut search_range = 1usize;
    let mut entry_selector = 0u16;
    while search_range * 2 <= table_count {
        search_range *= 2;
        entry_selector += 1;
    }
    search_range *= 16;
    sfnt.extend_from_slice(&(search_range as u16).to_be_bytes());
    sfnt.extend_from_slice(&entry_selector.to_be_bytes());
    sfnt.extend_from_slice(&((table_count * 16 - search_range) as u16).to_be_bytes());
    for (index, (tag, checksum, length, _)) in tables.iter().enumerate() {
        sfnt.extend_from_slice(tag);
        sfnt.extend_from_slice(&checksum.to_be_bytes());
        sfnt.extend_from_slice(&offsets[index].to_be_bytes());
        sfnt.extend_from_slice(&length.to_be_bytes());
    }
    for (_, _, _, data) in &tables {
        sfnt.extend_from_slice(data);
        while sfnt.len() % 4 != 0 {
            sfnt.push(0);
        }
    }
    Ok(sfnt)
}

fn validate_woff2(bytes: &[u8]) -> Result<usize, String> {
    if bytes.len() < 48 {
        return Err("truncated WOFF2 header".to_string());
    }
    let declared_length = be_u32(bytes, 8)? as usize;
    if declared_length < 48 {
        return Err("invalid WOFF2 length".to_string());
    }
    if declared_length > bytes.len() {
        return Err("truncated WOFF2 file".to_string());
    }
    let file = &bytes[..declared_length];
    let flavor = be_u32(file, 4)?;
    if !matches!(flavor, 0x0001_0000 | 0x4F54_544F | 0x7474_6366) {
        return Err("unsupported WOFF2 flavor".to_string());
    }
    let table_count = usize::from(be_u16(file, 12)?);
    if table_count == 0 {
        return Err("WOFF2 contains no tables".to_string());
    }
    if be_u16(file, 14)? != 0 {
        return Err("invalid WOFF2 reserved field".to_string());
    }
    let total_sfnt_size = be_u32(file, 16)? as usize;
    if !(12..=MAX_FONT_BYTES).contains(&total_sfnt_size) {
        return Err("invalid WOFF2 uncompressed size".to_string());
    }
    let total_compressed_size = be_u32(file, 20)? as usize;
    if total_compressed_size == 0 || total_compressed_size > file.len() {
        return Err("invalid WOFF2 compressed size".to_string());
    }

    let mut cursor = 48usize;
    let mut original_total = 0u64;
    let mut stream_total = 0u64;
    for _ in 0..table_count {
        let flags = *file
            .get(cursor)
            .ok_or_else(|| "truncated WOFF2 table directory".to_string())?;
        cursor += 1;
        let table_ref = flags & 0x3F;
        let transform_version = flags & 0xC0;
        let is_glyf_or_loca = match table_ref {
            10 | 11 => true,
            0x3F => {
                let tag = file
                    .get(cursor..cursor + 4)
                    .ok_or_else(|| "truncated WOFF2 table directory".to_string())?;
                cursor += 4;
                tag == b"glyf" || tag == b"loca"
            }
            _ => false,
        };
        let original_length = read_woff2_base128(file, &mut cursor)
            .map_err(|error| format!("WOFF2 table directory: {error}"))?;
        original_total = original_total
            .checked_add(u64::from(original_length))
            .ok_or_else(|| "WOFF2 table size overflow".to_string())?;
        if original_total > MAX_FONT_BYTES as u64 {
            return Err("WOFF2 tables exceed size limit".to_string());
        }
        let is_null_transform = if is_glyf_or_loca {
            transform_version == 0xC0
        } else {
            transform_version == 0x00
        };
        let source_length = if is_null_transform {
            original_length
        } else {
            read_woff2_base128(file, &mut cursor)
                .map_err(|error| format!("WOFF2 table directory: {error}"))?
        };
        stream_total = stream_total
            .checked_add(u64::from(source_length))
            .ok_or_else(|| "WOFF2 table size overflow".to_string())?;
        if stream_total > MAX_FONT_BYTES as u64 {
            return Err("WOFF2 tables exceed size limit".to_string());
        }
    }
    if flavor != 0x7474_6366 && total_compressed_size > declared_length.saturating_sub(cursor) {
        return Err("truncated WOFF2 compressed stream".to_string());
    }
    Ok(declared_length)
}

fn read_woff2_base128(file: &[u8], cursor: &mut usize) -> Result<u32, String> {
    let mut accumulator = 0u32;
    for index in 0..5 {
        let byte = *file
            .get(*cursor)
            .ok_or_else(|| "truncated base-128 integer".to_string())?;
        *cursor += 1;
        if index == 0 && byte == 0x80 {
            return Err("leading zero in base-128 integer".to_string());
        }
        if accumulator >> 25 != 0 {
            return Err("base-128 integer overflow".to_string());
        }
        accumulator = (accumulator << 7) | u32::from(byte & 0x7F);
        if byte & 0x80 == 0 {
            return Ok(accumulator);
        }
    }
    Err("base-128 integer exceeds five bytes".to_string())
}

fn be_u16(bytes: &[u8], offset: usize) -> Result<u16, String> {
    let slice = bytes
        .get(offset..offset + 2)
        .ok_or_else(|| "truncated WOFF header".to_string())?;
    Ok(u16::from_be_bytes([slice[0], slice[1]]))
}

fn be_u32(bytes: &[u8], offset: usize) -> Result<u32, String> {
    let slice = bytes
        .get(offset..offset + 4)
        .ok_or_else(|| "truncated WOFF header".to_string())?;
    Ok(u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn font_name(face: &Face<'_>, wanted: u16) -> Option<String> {
    let mut fallback = None;
    for name in face.names() {
        if name.name_id != wanted || name.name.is_empty() {
            continue;
        }
        let Some(value) = name.to_string() else {
            continue;
        };
        if name.platform_id == PlatformId::Windows && name.language_id == 0x0409 {
            return Some(value);
        }
        if fallback.is_none() {
            fallback = Some(value);
        }
    }
    fallback
}

#[cfg(test)]
#[path = "../../tests/unit/diff/font.rs"]
mod tests;
