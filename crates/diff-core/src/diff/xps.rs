//! Bounded XPS / OpenXPS (OXPS) parser.
//!
//! Validates the OPC container (`[Content_Types].xml`), resolves the
//! FixedDocumentSequence -> FixedDocument -> FixedPage hierarchy through
//! relationships with deterministic entry-pattern fallbacks, and parses
//! bounded FixedPage XML into positioned glyph/text runs, geometry blocks,
//! image references and hashed package resources.

use crate::diff::package::Package;
use quick_xml::events::{BytesRef, BytesStart, Event};
use quick_xml::{Reader, XmlVersion};
use serde_json::{Map, Number, Value, json};
use std::collections::BTreeMap;

const MAX_XPS_XML_BYTES: usize = 4 * 1024 * 1024;
const MAX_XPS_DEPTH: usize = 64;
const MAX_XPS_ELEMENTS: usize = 100_000;
const MAX_XPS_ATTRIBUTES: usize = 128;
const MAX_XPS_ATTRIBUTE_LENGTH: usize = 64 * 1024;
const MAX_XPS_RELATIONSHIPS: usize = 4096;
const MAX_XPS_PAGES: usize = 2048;
const MAX_XPS_BLOCKS_PER_PAGE: usize = 100_000;
const MAX_XPS_RESOURCES: usize = 4096;

/// Reader-side element budget shared by every XML part in an XPS package.
struct XmlLimits {
    elements: usize,
    depth: usize,
    max_elements: usize,
    max_depth: usize,
}

impl XmlLimits {
    fn new(max_elements: usize, max_depth: usize) -> Self {
        Self {
            elements: 0,
            depth: 0,
            max_elements,
            max_depth,
        }
    }

    fn enter(&mut self, context: &str) -> Result<(), String> {
        self.elements = self.elements.saturating_add(1);
        if self.elements > self.max_elements {
            return Err(format!("{context}: XML element limit exceeded"));
        }
        self.depth = self.depth.saturating_add(1);
        if self.depth > self.max_depth {
            return Err(format!("{context}: XML nesting limit exceeded"));
        }
        Ok(())
    }

    fn leave(&mut self) {
        self.depth = self.depth.saturating_sub(1);
    }
}

fn decode_utf16(bytes: &[u8], little_endian: bool, context: &str) -> Result<String, String> {
    if !bytes.len().is_multiple_of(2) {
        return Err(format!("{context}: odd-length UTF-16 data"));
    }
    let mut units = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.as_chunks::<2>().0 {
        let unit = if little_endian {
            u16::from_le_bytes(*pair)
        } else {
            u16::from_be_bytes(*pair)
        };
        units.push(unit);
    }
    String::from_utf16(&units).map_err(|error| format!("{context}: invalid UTF-16: {error}"))
}

fn decode_xml_text(bytes: &[u8], context: &str) -> Result<String, String> {
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return std::str::from_utf8(rest)
            .map(|text| text.trim_start_matches('\u{feff}').to_string())
            .map_err(|error| format!("{context}: invalid UTF-8: {error}"));
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        return decode_utf16(rest, true, context)
            .map(|text| text.trim_start_matches('\u{feff}').to_string());
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        return decode_utf16(rest, false, context)
            .map(|text| text.trim_start_matches('\u{feff}').to_string());
    }
    if bytes.len() >= 4 && bytes[0] == 0 && bytes[1] == b'<' {
        return decode_utf16(bytes, false, context)
            .map(|text| text.trim_start_matches('\u{feff}').to_string());
    }
    if bytes.len() >= 4 && bytes[0] == b'<' && bytes[1] == 0 {
        return decode_utf16(bytes, true, context)
            .map(|text| text.trim_start_matches('\u{feff}').to_string());
    }
    std::str::from_utf8(bytes)
        .map(|text| text.trim_start_matches('\u{feff}').to_string())
        .map_err(|error| format!("{context}: invalid UTF-8: {error}"))
}

fn normalize_part_name(path: &str) -> String {
    path.trim()
        .trim_start_matches('/')
        .replace('\\', "/")
        .trim_start_matches("./")
        .to_string()
}

fn part_dir(part: &str) -> &str {
    part.rsplit_once('/').map(|(dir, _)| dir).unwrap_or("")
}

fn rels_path_for(part: &str) -> String {
    let part = normalize_part_name(part);
    match part.rsplit_once('/') {
        Some((dir, file)) => format!("{dir}/_rels/{file}.rels"),
        None => format!("_rels/{part}.rels"),
    }
}

fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && index + 2 < bytes.len()
            && let (Some(high), Some(low)) =
                (hex_digit(bytes[index + 1]), hex_digit(bytes[index + 2]))
        {
            out.push((high << 4) | low);
            index += 3;
            continue;
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn resolve_part_path(base_dir: &str, reference: &str) -> String {
    let reference = reference.trim();
    let reference = match reference.split_once('#') {
        Some((before, _)) => before,
        None => reference,
    };
    let reference = match reference.split_once('?') {
        Some((before, _)) => before,
        None => reference,
    };
    let decoded = percent_decode(reference).replace('\\', "/");
    let mut segments: Vec<String> = Vec::new();
    let base = if decoded.starts_with('/') {
        ""
    } else {
        base_dir
    };
    for segment in base.split('/') {
        if segment.is_empty() || segment == "." {
            continue;
        }
        if segment == ".." {
            segments.pop();
            continue;
        }
        segments.push(segment.to_string());
    }
    for segment in decoded.split('/') {
        if segment.is_empty() || segment == "." {
            continue;
        }
        if segment == ".." {
            segments.pop();
            continue;
        }
        segments.push(segment.to_string());
    }
    segments.join("/")
}

fn find_entry<'a>(package: &'a Package<'_>, path: &str) -> Option<&'a str> {
    let normalized = normalize_part_name(path);
    package
        .names
        .iter()
        .find(|name| normalize_part_name(name).eq_ignore_ascii_case(&normalized))
        .map(String::as_str)
}

fn read_part(
    package: &Package<'_>,
    path: &str,
    max_bytes: usize,
) -> Result<(String, String), String> {
    let name = find_entry(package, path)
        .ok_or_else(|| format!("xps: missing part {}", normalize_part_name(path)))?
        .to_string();
    let bytes = package.read(&name)?;
    if bytes.len() > max_bytes {
        return Err(format!("xps: part {name} exceeds size limit"));
    }
    let text = decode_xml_text(&bytes, &name)?;
    Ok((name, text))
}

fn read_optional_part(
    package: &Package<'_>,
    path: &str,
    max_bytes: usize,
) -> Result<Option<(String, String)>, String> {
    if find_entry(package, path).is_none() {
        return Ok(None);
    }
    read_part(package, path, max_bytes).map(Some)
}

fn parse_attributes(
    start: &BytesStart<'_>,
    context: &str,
    max_attributes: usize,
    max_length: usize,
) -> Result<BTreeMap<String, String>, String> {
    let mut attributes = BTreeMap::new();
    for attribute in start.attributes() {
        let attribute = attribute.map_err(|error| format!("{context}: {error}"))?;
        if attributes.len() >= max_attributes {
            return Err(format!("{context}: attribute count limit exceeded"));
        }
        let key = attribute.key.local_name().as_ref().to_string();
        let value = attribute
            .normalized_value(XmlVersion::Implicit1_0)
            .map_err(|error| format!("{context}: {error}"))?
            .into_owned();
        if value.len() > max_length {
            return Err(format!("{context}: attribute value exceeds limit"));
        }
        attributes.insert(key, value);
    }
    Ok(attributes)
}

fn attribute<'a>(attributes: &'a BTreeMap<String, String>, name: &str) -> Option<&'a str> {
    attributes.get(name).map(String::as_str).or_else(|| {
        attributes
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    })
}

fn xml_reference_text(reference: &BytesRef<'_>) -> Result<String, String> {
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

fn marks_oxps(xml: &str) -> bool {
    let lower = xml.to_ascii_lowercase();
    lower.contains("schemas.openxps.org")
        || lower.contains("openxps.org/oxps")
        || lower.contains("ms-package.oxps")
}

fn validate_xml(xml: &str, context: &str) -> Result<(), String> {
    let mut reader = Reader::from_str(xml);
    let config = reader.config_mut();
    config.trim_text(false);
    config.check_end_names = true;
    let mut limits = XmlLimits::new(MAX_XPS_ELEMENTS, MAX_XPS_DEPTH);
    loop {
        match reader.read_event() {
            Ok(Event::Start(start)) => {
                limits.enter(context)?;
                let _ = parse_attributes(
                    &start,
                    context,
                    MAX_XPS_ATTRIBUTES,
                    MAX_XPS_ATTRIBUTE_LENGTH,
                )?;
            }
            Ok(Event::Empty(start)) => {
                limits.enter(context)?;
                limits.leave();
                let _ = parse_attributes(
                    &start,
                    context,
                    MAX_XPS_ATTRIBUTES,
                    MAX_XPS_ATTRIBUTE_LENGTH,
                )?;
            }
            Ok(Event::End(_)) => limits.leave(),
            Ok(Event::DocType(_)) => {
                return Err(format!("{context}: DOCTYPE is not allowed"));
            }
            Ok(Event::Eof) => break,
            Ok(_) => {}
            Err(error) => return Err(format!("{context}: {error}")),
        }
    }
    Ok(())
}

struct Relationship {
    rel_type: String,
    target: String,
}

fn relationship_element(
    start: &BytesStart<'_>,
    relationships: &mut Vec<Relationship>,
    context: &str,
) -> Result<(), String> {
    let attributes =
        parse_attributes(start, context, MAX_XPS_ATTRIBUTES, MAX_XPS_ATTRIBUTE_LENGTH)?;
    if start
        .local_name()
        .as_ref()
        .eq_ignore_ascii_case("Relationship")
    {
        if relationships.len() >= MAX_XPS_RELATIONSHIPS {
            return Err(format!("{context}: relationship count limit exceeded"));
        }
        relationships.push(Relationship {
            rel_type: attribute(&attributes, "Type")
                .unwrap_or_default()
                .to_string(),
            target: attribute(&attributes, "Target")
                .unwrap_or_default()
                .to_string(),
        });
    }
    Ok(())
}

fn parse_relationships(xml: &str, context: &str) -> Result<Vec<Relationship>, String> {
    let mut reader = Reader::from_str(xml);
    let config = reader.config_mut();
    config.trim_text(true);
    config.check_end_names = true;
    let mut limits = XmlLimits::new(MAX_XPS_ELEMENTS, MAX_XPS_DEPTH);
    let mut relationships = Vec::new();
    loop {
        match reader.read_event() {
            Ok(Event::Start(start)) => {
                limits.enter(context)?;
                relationship_element(&start, &mut relationships, context)?;
            }
            Ok(Event::Empty(start)) => {
                limits.enter(context)?;
                relationship_element(&start, &mut relationships, context)?;
                limits.leave();
            }
            Ok(Event::End(_)) => limits.leave(),
            Ok(Event::DocType(_)) => {
                return Err(format!("{context}: DOCTYPE is not allowed"));
            }
            Ok(Event::Eof) => break,
            Ok(_) => {}
            Err(error) => return Err(format!("{context}: {error}")),
        }
    }
    Ok(relationships)
}

fn relationship_target(relationships: &[Relationship], type_suffix: &str) -> Option<String> {
    relationships.iter().find_map(|relationship| {
        let matches_suffix = relationship
            .rel_type
            .to_ascii_lowercase()
            .ends_with(&type_suffix.to_ascii_lowercase());
        let internal = !relationship.target.starts_with("http://")
            && !relationship.target.starts_with("https://");
        if matches_suffix && internal && !relationship.target.trim().is_empty() {
            Some(relationship.target.clone())
        } else {
            None
        }
    })
}

fn parse_core_metadata(xml: &str, context: &str) -> Result<Map<String, Value>, String> {
    let mut reader = Reader::from_str(xml);
    let config = reader.config_mut();
    config.trim_text(false);
    config.check_end_names = true;
    let mut limits = XmlLimits::new(MAX_XPS_ELEMENTS, MAX_XPS_DEPTH);
    let mut metadata = Map::new();
    let mut current: Option<(String, usize)> = None;
    loop {
        match reader.read_event() {
            Ok(Event::Start(start)) => {
                limits.enter(context)?;
                let local = start.local_name().as_ref().to_ascii_lowercase();
                let _ = parse_attributes(
                    &start,
                    context,
                    MAX_XPS_ATTRIBUTES,
                    MAX_XPS_ATTRIBUTE_LENGTH,
                )?;
                if current.is_none() {
                    let key = match local.as_str() {
                        "title" => Some("title"),
                        "subject" => Some("subject"),
                        "creator" => Some("creator"),
                        "description" => Some("description"),
                        "keywords" => Some("keywords"),
                        "created" => Some("created"),
                        "modified" => Some("modified"),
                        "lastmodifiedby" => Some("last_modified_by"),
                        "category" => Some("category"),
                        "contentstatus" => Some("content_status"),
                        "revision" => Some("revision"),
                        "language" => Some("language"),
                        "identifier" => Some("identifier"),
                        "version" => Some("version"),
                        _ => None,
                    };
                    if let Some(key) = key {
                        metadata
                            .entry(key.to_string())
                            .or_insert_with(|| Value::String(String::new()));
                        current = Some((key.to_string(), limits.depth));
                    }
                }
            }
            Ok(Event::Empty(start)) => {
                limits.enter(context)?;
                limits.leave();
                let _ = parse_attributes(
                    &start,
                    context,
                    MAX_XPS_ATTRIBUTES,
                    MAX_XPS_ATTRIBUTE_LENGTH,
                )?;
            }
            Ok(Event::Text(event)) => {
                if let Some((key, _)) = &current {
                    let text = event.xml_content(XmlVersion::Implicit1_0);
                    append_text(&mut metadata, key, &text);
                }
            }
            Ok(Event::CData(event)) => {
                if let Some((key, _)) = &current {
                    append_text(&mut metadata, key, event.as_ref());
                }
            }
            Ok(Event::GeneralRef(event)) => {
                if let Some((key, _)) = &current {
                    let text = xml_reference_text(&event)?;
                    append_text(&mut metadata, key, &text);
                }
            }
            Ok(Event::End(_)) => {
                let depth = limits.depth;
                if current.as_ref().is_some_and(|(_, at)| *at == depth) {
                    current = None;
                }
                limits.leave();
            }
            Ok(Event::DocType(_)) => {
                return Err(format!("{context}: DOCTYPE is not allowed"));
            }
            Ok(Event::Eof) => break,
            Ok(_) => {}
            Err(error) => return Err(format!("{context}: {error}")),
        }
    }
    for value in metadata.values_mut() {
        if let Value::String(text) = value {
            *text = text.trim().to_string();
        }
    }
    Ok(metadata)
}

fn append_text(map: &mut Map<String, Value>, key: &str, text: &str) {
    if let Some(Value::String(existing)) = map.get_mut(key) {
        existing.push_str(text);
    }
}

fn document_reference_element(
    start: &BytesStart<'_>,
    references: &mut Vec<String>,
    context: &str,
) -> Result<(), String> {
    let attributes =
        parse_attributes(start, context, MAX_XPS_ATTRIBUTES, MAX_XPS_ATTRIBUTE_LENGTH)?;
    if start
        .local_name()
        .as_ref()
        .eq_ignore_ascii_case("DocumentReference")
    {
        if references.len() >= MAX_XPS_PAGES {
            return Err(format!("{context}: document reference limit exceeded"));
        }
        if let Some(source) = attribute(&attributes, "Source")
            && !source.trim().is_empty()
        {
            references.push(source.to_string());
        }
    }
    Ok(())
}

fn parse_document_references(xml: &str, context: &str) -> Result<Vec<String>, String> {
    let mut reader = Reader::from_str(xml);
    let config = reader.config_mut();
    config.trim_text(true);
    config.check_end_names = true;
    let mut limits = XmlLimits::new(MAX_XPS_ELEMENTS, MAX_XPS_DEPTH);
    let mut references = Vec::new();
    loop {
        match reader.read_event() {
            Ok(Event::Start(start)) => {
                limits.enter(context)?;
                document_reference_element(&start, &mut references, context)?;
            }
            Ok(Event::Empty(start)) => {
                limits.enter(context)?;
                document_reference_element(&start, &mut references, context)?;
                limits.leave();
            }
            Ok(Event::End(_)) => limits.leave(),
            Ok(Event::DocType(_)) => {
                return Err(format!("{context}: DOCTYPE is not allowed"));
            }
            Ok(Event::Eof) => break,
            Ok(_) => {}
            Err(error) => return Err(format!("{context}: {error}")),
        }
    }
    Ok(references)
}

struct PageReference {
    source: Option<String>,
    width: Option<f64>,
    height: Option<f64>,
}

fn optional_number(
    attributes: &BTreeMap<String, String>,
    name: &str,
    context: &str,
) -> Result<Option<f64>, String> {
    let Some(raw) = attribute(attributes, name) else {
        return Ok(None);
    };
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(None);
    }
    let parsed = raw
        .parse::<f64>()
        .map_err(|_| format!("{context}: invalid number '{raw}' for {name}"))?;
    if !parsed.is_finite() {
        return Err(format!("{context}: non-finite number for {name}"));
    }
    Ok(Some(parsed))
}

fn optional_integer(
    attributes: &BTreeMap<String, String>,
    name: &str,
    context: &str,
) -> Result<Option<i64>, String> {
    let Some(raw) = attribute(attributes, name) else {
        return Ok(None);
    };
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(None);
    }
    raw.parse::<i64>()
        .map(Some)
        .map_err(|_| format!("{context}: invalid integer '{raw}' for {name}"))
}

fn number_value(value: f64) -> Result<Value, String> {
    Number::from_f64(value)
        .map(Value::Number)
        .ok_or_else(|| "xps: non-finite number".to_string())
}

fn page_content_element(
    start: &BytesStart<'_>,
    pages: &mut Vec<PageReference>,
    context: &str,
) -> Result<(), String> {
    let attributes =
        parse_attributes(start, context, MAX_XPS_ATTRIBUTES, MAX_XPS_ATTRIBUTE_LENGTH)?;
    if start
        .local_name()
        .as_ref()
        .eq_ignore_ascii_case("PageContent")
    {
        if pages.len() >= MAX_XPS_PAGES {
            return Err(format!("{context}: page reference limit exceeded"));
        }
        pages.push(PageReference {
            source: attribute(&attributes, "Source")
                .filter(|value| !value.trim().is_empty())
                .map(str::to_string),
            width: optional_number(&attributes, "Width", context)?,
            height: optional_number(&attributes, "Height", context)?,
        });
    }
    Ok(())
}

fn parse_page_contents(xml: &str, context: &str) -> Result<Vec<PageReference>, String> {
    let mut reader = Reader::from_str(xml);
    let config = reader.config_mut();
    config.trim_text(true);
    config.check_end_names = true;
    let mut limits = XmlLimits::new(MAX_XPS_ELEMENTS, MAX_XPS_DEPTH);
    let mut pages = Vec::new();
    loop {
        match reader.read_event() {
            Ok(Event::Start(start)) => {
                limits.enter(context)?;
                page_content_element(&start, &mut pages, context)?;
            }
            Ok(Event::Empty(start)) => {
                limits.enter(context)?;
                page_content_element(&start, &mut pages, context)?;
                limits.leave();
            }
            Ok(Event::End(_)) => limits.leave(),
            Ok(Event::DocType(_)) => {
                return Err(format!("{context}: DOCTYPE is not allowed"));
            }
            Ok(Event::Eof) => break,
            Ok(_) => {}
            Err(error) => return Err(format!("{context}: {error}")),
        }
    }
    Ok(pages)
}

fn extra_attributes(attributes: &BTreeMap<String, String>, known: &[&str]) -> Map<String, Value> {
    let mut extra = Map::new();
    for (key, value) in attributes {
        if !known.contains(&key.as_str()) {
            extra.insert(key.clone(), Value::String(value.clone()));
        }
    }
    extra
}

struct FixedPageResult {
    width: Option<f64>,
    height: Option<f64>,
    language: Option<String>,
    blocks: Vec<Value>,
    text: String,
    glyph_count: usize,
    path_count: usize,
    image_count: usize,
    references: BTreeMap<String, String>,
}

fn parse_fixed_page(xml: &str, context: &str, page_base: &str) -> Result<FixedPageResult, String> {
    let mut reader = Reader::from_str(xml);
    let config = reader.config_mut();
    config.trim_text(false);
    config.check_end_names = true;
    let mut limits = XmlLimits::new(MAX_XPS_ELEMENTS, MAX_XPS_DEPTH);
    let mut width = None;
    let mut height = None;
    let mut language = None;
    let mut blocks: Vec<Value> = Vec::new();
    let mut glyph_texts: Vec<String> = Vec::new();
    let mut glyph_count = 0usize;
    let mut path_count = 0usize;
    let mut image_count = 0usize;
    let mut references: BTreeMap<String, String> = BTreeMap::new();
    let mut current_path: Option<(usize, usize)> = None;
    let mut root_seen = false;

    loop {
        match reader.read_event() {
            Ok(Event::Start(start)) => {
                limits.enter(context)?;
                let attributes = parse_attributes(
                    &start,
                    context,
                    MAX_XPS_ATTRIBUTES,
                    MAX_XPS_ATTRIBUTE_LENGTH,
                )?;
                let local = start.local_name().as_ref().to_ascii_lowercase();
                if !root_seen {
                    root_seen = true;
                    if local != "fixedpage" {
                        return Err(format!("{context}: root element must be FixedPage"));
                    }
                    width = optional_number(&attributes, "Width", context)?;
                    height = optional_number(&attributes, "Height", context)?;
                    language = attribute(&attributes, "lang")
                        .filter(|value| !value.trim().is_empty())
                        .map(str::to_string);
                }
                let depth = limits.depth;
                match local.as_str() {
                    "glyphs" => {
                        if blocks.len() >= MAX_XPS_BLOCKS_PER_PAGE {
                            return Err(format!("{context}: block limit exceeded"));
                        }
                        glyph_count = glyph_count.saturating_add(1);
                        let text = attribute(&attributes, "UnicodeString")
                            .unwrap_or_default()
                            .to_string();
                        let mut block = Map::new();
                        block.insert("type".to_string(), Value::String("glyphs".to_string()));
                        block.insert("text".to_string(), Value::String(text.clone()));
                        if let Some(value) = optional_number(&attributes, "OriginX", context)? {
                            block.insert("origin_x".to_string(), number_value(value)?);
                        }
                        if let Some(value) = optional_number(&attributes, "OriginY", context)? {
                            block.insert("origin_y".to_string(), number_value(value)?);
                        }
                        if let Some(value) =
                            optional_number(&attributes, "FontRenderingEmSize", context)?
                        {
                            block.insert("font_size".to_string(), number_value(value)?);
                        }
                        if let Some(uri) = attribute(&attributes, "FontUri")
                            .filter(|value| !value.trim().is_empty())
                        {
                            references.insert(uri.to_string(), resolve_part_path(page_base, uri));
                            block.insert("font_uri".to_string(), Value::String(uri.to_string()));
                        }
                        if let Some(value) = optional_integer(&attributes, "BidiLevel", context)? {
                            block.insert("bidi_level".to_string(), Value::from(value));
                        }
                        for (key, field) in [
                            ("Fill", "fill"),
                            ("Stroke", "stroke"),
                            ("Indices", "indices"),
                            ("AdvanceWidths", "advance_widths"),
                            ("Style", "style"),
                            ("Name", "name"),
                        ] {
                            if let Some(value) = attribute(&attributes, key) {
                                block.insert(field.to_string(), Value::String(value.to_string()));
                            }
                        }
                        let known = [
                            "OriginX",
                            "OriginY",
                            "UnicodeString",
                            "FontRenderingEmSize",
                            "FontUri",
                            "BidiLevel",
                            "Fill",
                            "Stroke",
                            "Indices",
                            "AdvanceWidths",
                            "Style",
                            "Name",
                        ];
                        let extra = extra_attributes(&attributes, &known);
                        if !extra.is_empty() {
                            block.insert("attributes".to_string(), Value::Object(extra));
                        }
                        blocks.push(Value::Object(block));
                        glyph_texts.push(text);
                    }
                    "path" => {
                        if blocks.len() >= MAX_XPS_BLOCKS_PER_PAGE {
                            return Err(format!("{context}: block limit exceeded"));
                        }
                        path_count = path_count.saturating_add(1);
                        let mut block = Map::new();
                        block.insert("type".to_string(), Value::String("path".to_string()));
                        if let Some(data) = attribute(&attributes, "Data") {
                            block.insert("data".to_string(), Value::String(data.to_string()));
                        }
                        for (key, field) in [
                            ("Fill", "fill"),
                            ("Stroke", "stroke"),
                            ("StrokeThickness", "stroke_thickness"),
                            ("StrokeDashArray", "stroke_dash_array"),
                            ("StrokeLineJoin", "stroke_line_join"),
                            ("Transform", "transform"),
                            ("LayoutTransform", "layout_transform"),
                            ("Data", "data"),
                        ] {
                            if let Some(value) = attribute(&attributes, key) {
                                block.insert(field.to_string(), Value::String(value.to_string()));
                            }
                        }
                        let known = [
                            "Data",
                            "Fill",
                            "Stroke",
                            "StrokeThickness",
                            "StrokeDashArray",
                            "StrokeLineJoin",
                            "Transform",
                            "LayoutTransform",
                        ];
                        let extra = extra_attributes(&attributes, &known);
                        if !extra.is_empty() {
                            block.insert("attributes".to_string(), Value::Object(extra));
                        }
                        let index = blocks.len();
                        blocks.push(Value::Object(block));
                        current_path = Some((index, depth));
                    }
                    "pathgeometry" => {
                        if blocks.len() >= MAX_XPS_BLOCKS_PER_PAGE {
                            return Err(format!("{context}: block limit exceeded"));
                        }
                        if let Some(data) = attribute(&attributes, "Figures")
                            .or_else(|| attribute(&attributes, "Data"))
                        {
                            let mut updated = false;
                            if let Some((index, _)) = current_path
                                && let Some(block) =
                                    blocks.get_mut(index).and_then(Value::as_object_mut)
                            {
                                block
                                    .entry("data".to_string())
                                    .or_insert_with(|| Value::String(data.to_string()));
                                updated = true;
                            }
                            if !updated {
                                let mut block = Map::new();
                                block.insert(
                                    "type".to_string(),
                                    Value::String("geometry".to_string()),
                                );
                                block
                                    .insert("figures".to_string(), Value::String(data.to_string()));
                                let extra = extra_attributes(&attributes, &["Figures", "Data"]);
                                if !extra.is_empty() {
                                    block.insert("attributes".to_string(), Value::Object(extra));
                                }
                                blocks.push(Value::Object(block));
                            }
                        }
                    }
                    "imagebrush" | "image" => {
                        if blocks.len() >= MAX_XPS_BLOCKS_PER_PAGE {
                            return Err(format!("{context}: block limit exceeded"));
                        }
                        let source = attribute(&attributes, "ImageSource")
                            .or_else(|| attribute(&attributes, "Source"));
                        if let Some(source) = source.filter(|value| !value.trim().is_empty()) {
                            image_count = image_count.saturating_add(1);
                            references
                                .insert(source.to_string(), resolve_part_path(page_base, source));
                            let mut block = Map::new();
                            block.insert("type".to_string(), Value::String("image".to_string()));
                            block.insert("source".to_string(), Value::String(source.to_string()));
                            for (key, field) in [
                                ("Viewbox", "viewbox"),
                                ("Viewport", "viewport"),
                                ("Transform", "transform"),
                                ("Opacity", "opacity"),
                                ("OpacityMask", "opacity_mask"),
                                ("TileMode", "tile_mode"),
                            ] {
                                if let Some(value) = attribute(&attributes, key) {
                                    block.insert(
                                        field.to_string(),
                                        Value::String(value.to_string()),
                                    );
                                }
                            }
                            let extra = extra_attributes(
                                &attributes,
                                &[
                                    "ImageSource",
                                    "Source",
                                    "Viewbox",
                                    "Viewport",
                                    "Transform",
                                    "Opacity",
                                    "OpacityMask",
                                    "TileMode",
                                ],
                            );
                            if !extra.is_empty() {
                                block.insert("attributes".to_string(), Value::Object(extra));
                            }
                            blocks.push(Value::Object(block));
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::Empty(start)) => {
                limits.enter(context)?;
                let attributes = parse_attributes(
                    &start,
                    context,
                    MAX_XPS_ATTRIBUTES,
                    MAX_XPS_ATTRIBUTE_LENGTH,
                )?;
                let local = start.local_name().as_ref().to_ascii_lowercase();
                if !root_seen {
                    root_seen = true;
                    if local != "fixedpage" {
                        return Err(format!("{context}: root element must be FixedPage"));
                    }
                    width = optional_number(&attributes, "Width", context)?;
                    height = optional_number(&attributes, "Height", context)?;
                    language = attribute(&attributes, "lang")
                        .filter(|value| !value.trim().is_empty())
                        .map(str::to_string);
                }
                match local.as_str() {
                    "glyphs" => {
                        if blocks.len() >= MAX_XPS_BLOCKS_PER_PAGE {
                            return Err(format!("{context}: block limit exceeded"));
                        }
                        glyph_count = glyph_count.saturating_add(1);
                        let text = attribute(&attributes, "UnicodeString")
                            .unwrap_or_default()
                            .to_string();
                        let mut block = Map::new();
                        block.insert("type".to_string(), Value::String("glyphs".to_string()));
                        block.insert("text".to_string(), Value::String(text.clone()));
                        if let Some(value) = optional_number(&attributes, "OriginX", context)? {
                            block.insert("origin_x".to_string(), number_value(value)?);
                        }
                        if let Some(value) = optional_number(&attributes, "OriginY", context)? {
                            block.insert("origin_y".to_string(), number_value(value)?);
                        }
                        if let Some(value) =
                            optional_number(&attributes, "FontRenderingEmSize", context)?
                        {
                            block.insert("font_size".to_string(), number_value(value)?);
                        }
                        if let Some(uri) = attribute(&attributes, "FontUri")
                            .filter(|value| !value.trim().is_empty())
                        {
                            references.insert(uri.to_string(), resolve_part_path(page_base, uri));
                            block.insert("font_uri".to_string(), Value::String(uri.to_string()));
                        }
                        if let Some(value) = optional_integer(&attributes, "BidiLevel", context)? {
                            block.insert("bidi_level".to_string(), Value::from(value));
                        }
                        for (key, field) in [
                            ("Fill", "fill"),
                            ("Stroke", "stroke"),
                            ("Indices", "indices"),
                            ("AdvanceWidths", "advance_widths"),
                            ("Style", "style"),
                            ("Name", "name"),
                        ] {
                            if let Some(value) = attribute(&attributes, key) {
                                block.insert(field.to_string(), Value::String(value.to_string()));
                            }
                        }
                        let known = [
                            "OriginX",
                            "OriginY",
                            "UnicodeString",
                            "FontRenderingEmSize",
                            "FontUri",
                            "BidiLevel",
                            "Fill",
                            "Stroke",
                            "Indices",
                            "AdvanceWidths",
                            "Style",
                            "Name",
                        ];
                        let extra = extra_attributes(&attributes, &known);
                        if !extra.is_empty() {
                            block.insert("attributes".to_string(), Value::Object(extra));
                        }
                        blocks.push(Value::Object(block));
                        glyph_texts.push(text);
                    }
                    "path" => {
                        if blocks.len() >= MAX_XPS_BLOCKS_PER_PAGE {
                            return Err(format!("{context}: block limit exceeded"));
                        }
                        path_count = path_count.saturating_add(1);
                        let mut block = Map::new();
                        block.insert("type".to_string(), Value::String("path".to_string()));
                        for (key, field) in [
                            ("Data", "data"),
                            ("Fill", "fill"),
                            ("Stroke", "stroke"),
                            ("StrokeThickness", "stroke_thickness"),
                            ("StrokeDashArray", "stroke_dash_array"),
                            ("StrokeLineJoin", "stroke_line_join"),
                            ("Transform", "transform"),
                            ("LayoutTransform", "layout_transform"),
                        ] {
                            if let Some(value) = attribute(&attributes, key) {
                                block.insert(field.to_string(), Value::String(value.to_string()));
                            }
                        }
                        let known = [
                            "Data",
                            "Fill",
                            "Stroke",
                            "StrokeThickness",
                            "StrokeDashArray",
                            "StrokeLineJoin",
                            "Transform",
                            "LayoutTransform",
                        ];
                        let extra = extra_attributes(&attributes, &known);
                        if !extra.is_empty() {
                            block.insert("attributes".to_string(), Value::Object(extra));
                        }
                        blocks.push(Value::Object(block));
                    }
                    "imagebrush" | "image" => {
                        if blocks.len() >= MAX_XPS_BLOCKS_PER_PAGE {
                            return Err(format!("{context}: block limit exceeded"));
                        }
                        let source = attribute(&attributes, "ImageSource")
                            .or_else(|| attribute(&attributes, "Source"));
                        if let Some(source) = source.filter(|value| !value.trim().is_empty()) {
                            image_count = image_count.saturating_add(1);
                            references
                                .insert(source.to_string(), resolve_part_path(page_base, source));
                            let mut block = Map::new();
                            block.insert("type".to_string(), Value::String("image".to_string()));
                            block.insert("source".to_string(), Value::String(source.to_string()));
                            for (key, field) in [
                                ("Viewbox", "viewbox"),
                                ("Viewport", "viewport"),
                                ("Transform", "transform"),
                                ("Opacity", "opacity"),
                                ("OpacityMask", "opacity_mask"),
                                ("TileMode", "tile_mode"),
                            ] {
                                if let Some(value) = attribute(&attributes, key) {
                                    block.insert(
                                        field.to_string(),
                                        Value::String(value.to_string()),
                                    );
                                }
                            }
                            let extra = extra_attributes(
                                &attributes,
                                &[
                                    "ImageSource",
                                    "Source",
                                    "Viewbox",
                                    "Viewport",
                                    "Transform",
                                    "Opacity",
                                    "OpacityMask",
                                    "TileMode",
                                ],
                            );
                            if !extra.is_empty() {
                                block.insert("attributes".to_string(), Value::Object(extra));
                            }
                            blocks.push(Value::Object(block));
                        }
                    }
                    "pathgeometry" => {
                        if let Some(data) = attribute(&attributes, "Figures")
                            .or_else(|| attribute(&attributes, "Data"))
                        {
                            let mut updated = false;
                            if let Some((index, _)) = current_path
                                && let Some(block) =
                                    blocks.get_mut(index).and_then(Value::as_object_mut)
                            {
                                block
                                    .entry("data".to_string())
                                    .or_insert_with(|| Value::String(data.to_string()));
                                updated = true;
                            }
                            if !updated && blocks.len() < MAX_XPS_BLOCKS_PER_PAGE {
                                let mut block = Map::new();
                                block.insert(
                                    "type".to_string(),
                                    Value::String("geometry".to_string()),
                                );
                                block
                                    .insert("figures".to_string(), Value::String(data.to_string()));
                                blocks.push(Value::Object(block));
                            }
                        }
                    }
                    _ => {}
                }
                limits.leave();
            }
            Ok(Event::End(_)) => {
                if let Some((_, path_depth)) = current_path
                    && path_depth == limits.depth
                {
                    current_path = None;
                }
                limits.leave();
            }
            Ok(Event::DocType(_)) => {
                return Err(format!("{context}: DOCTYPE is not allowed"));
            }
            Ok(Event::Eof) => break,
            Ok(_) => {}
            Err(error) => return Err(format!("{context}: {error}")),
        }
    }
    if !root_seen {
        return Err(format!("{context}: missing FixedPage root element"));
    }
    Ok(FixedPageResult {
        width,
        height,
        language,
        blocks,
        text: glyph_texts.join("\n"),
        glyph_count,
        path_count,
        image_count,
        references,
    })
}

fn fallback_entries(package: &Package<'_>, suffix: &str, exclude_rels: bool) -> Vec<String> {
    let suffix = suffix.to_ascii_lowercase();
    let mut entries: Vec<String> = package
        .names
        .iter()
        .filter(|name| {
            let lower = name.to_ascii_lowercase();
            lower.ends_with(&suffix) && (!exclude_rels || !lower.contains("/_rels/"))
        })
        .cloned()
        .collect();
    entries.sort_by(|left, right| {
        left.to_ascii_lowercase()
            .cmp(&right.to_ascii_lowercase())
            .then_with(|| left.cmp(right))
    });
    entries.dedup();
    entries
}

fn find_fdseq_fallback(package: &Package<'_>) -> Option<String> {
    let entries = fallback_entries(package, ".fdseq", true);
    entries
        .iter()
        .find(|name| normalize_part_name(name).eq_ignore_ascii_case("FixedDocumentSequence.fdseq"))
        .cloned()
        .or_else(|| entries.into_iter().next())
}

/// Parse an XPS or OpenXPS package into a deterministic semantic model.
pub fn parse_xps(bytes: &[u8]) -> Result<Value, String> {
    let package = Package::new(bytes)?;
    if find_entry(&package, "[Content_Types].xml").is_none() {
        return Err("xps: missing [Content_Types].xml".to_string());
    }
    let (_, content_types_xml) = read_part(&package, "[Content_Types].xml", MAX_XPS_XML_BYTES)?;
    validate_xml(&content_types_xml, "[Content_Types].xml")?;
    let mut is_oxps = marks_oxps(&content_types_xml);

    let root_rels = read_optional_part(&package, "_rels/.rels", MAX_XPS_XML_BYTES)?;
    let mut root_relationships = Vec::new();
    if let Some((_, xml)) = &root_rels {
        is_oxps |= marks_oxps(xml);
        root_relationships = parse_relationships(xml, "_rels/.rels")?;
    }

    let fdseq_path = relationship_target(&root_relationships, "/fixedrepresentation")
        .map(|target| resolve_part_path("", &target))
        .filter(|target| find_entry(&package, target).is_some())
        .or_else(|| find_fdseq_fallback(&package))
        .ok_or_else(|| "xps: no FixedDocumentSequence part found".to_string())?;
    let (fdseq_name, fdseq_xml) = read_part(&package, &fdseq_path, MAX_XPS_XML_BYTES)?;
    is_oxps |= marks_oxps(&fdseq_xml);
    validate_xml(&fdseq_xml, &fdseq_name)?;

    let mut document_paths: Vec<String> = parse_document_references(&fdseq_xml, &fdseq_name)?
        .into_iter()
        .map(|source| resolve_part_path(part_dir(&fdseq_name), &source))
        .collect();
    if document_paths.is_empty() {
        let rels_path = rels_path_for(&fdseq_name);
        if let Some((_, rels_xml)) = read_optional_part(&package, &rels_path, MAX_XPS_XML_BYTES)? {
            is_oxps |= marks_oxps(&rels_xml);
            let relationships = parse_relationships(&rels_xml, &rels_path)?;
            for relationship in &relationships {
                if relationship
                    .rel_type
                    .to_ascii_lowercase()
                    .ends_with("/fixeddocument")
                    && !relationship.target.trim().is_empty()
                {
                    document_paths.push(resolve_part_path(
                        part_dir(&fdseq_name),
                        &relationship.target,
                    ));
                }
            }
        }
    }
    if document_paths.is_empty() {
        document_paths = fallback_entries(&package, ".fd", true)
            .into_iter()
            .map(|name| normalize_part_name(&name))
            .collect();
    }
    if document_paths.len() > MAX_XPS_PAGES {
        return Err("xps: document count limit exceeded".to_string());
    }

    let mut pages: Vec<Value> = Vec::new();
    let mut all_references: BTreeMap<String, String> = BTreeMap::new();
    let mut page_texts: Vec<String> = Vec::new();

    for document_path in &document_paths {
        let (document_name, document_xml) = read_part(&package, document_path, MAX_XPS_XML_BYTES)?;
        is_oxps |= marks_oxps(&document_xml);
        let mut page_references = parse_page_contents(&document_xml, &document_name)?;
        if page_references.is_empty() {
            let rels_path = rels_path_for(&document_name);
            if let Some((_, rels_xml)) =
                read_optional_part(&package, &rels_path, MAX_XPS_XML_BYTES)?
            {
                is_oxps |= marks_oxps(&rels_xml);
                let relationships = parse_relationships(&rels_xml, &rels_path)?;
                for relationship in &relationships {
                    if relationship
                        .rel_type
                        .to_ascii_lowercase()
                        .ends_with("/page")
                        && !relationship.target.trim().is_empty()
                    {
                        page_references.push(PageReference {
                            source: Some(relationship.target.clone()),
                            width: None,
                            height: None,
                        });
                    }
                }
            }
        }
        if page_references.is_empty() {
            page_references = fallback_entries(&package, ".fxml", true)
                .into_iter()
                .map(|source| PageReference {
                    source: Some(source),
                    width: None,
                    height: None,
                })
                .collect();
        }
        for page_reference in page_references {
            if pages.len() >= MAX_XPS_PAGES {
                return Err("xps: page count limit exceeded".to_string());
            }
            let Some(source) = page_reference.source else {
                return Err(format!("{document_name}: PageContent is missing Source"));
            };
            let page_path = resolve_part_path(part_dir(&document_name), &source);
            let (page_name, page_xml) = read_part(&package, &page_path, MAX_XPS_XML_BYTES)?;
            is_oxps |= marks_oxps(&page_xml);
            let parsed = parse_fixed_page(&page_xml, &page_name, part_dir(&page_name))?;
            if parsed.references.len() > MAX_XPS_RESOURCES {
                return Err(format!("{page_name}: resource reference limit exceeded"));
            }
            let page_resource_refs: Vec<Value> = parsed
                .references
                .keys()
                .cloned()
                .map(Value::String)
                .collect();
            for (raw, resolved) in parsed.references {
                all_references.entry(raw).or_insert(resolved);
            }
            if all_references.len() > MAX_XPS_RESOURCES {
                return Err("xps: resource reference limit exceeded".to_string());
            }
            let page_width = parsed.width.or(page_reference.width);
            let page_height = parsed.height.or(page_reference.height);
            let mut page = Map::new();
            page.insert(
                "index".to_string(),
                Value::from(u64::try_from(pages.len().saturating_add(1)).unwrap_or(u64::MAX)),
            );
            page.insert("source".to_string(), Value::String(page_name));
            page.insert("document".to_string(), Value::String(document_name.clone()));
            if let Some(width) = page_width {
                page.insert("width".to_string(), number_value(width)?);
            }
            if let Some(height) = page_height {
                page.insert("height".to_string(), number_value(height)?);
            }
            if let Some(language) = parsed.language {
                page.insert("language".to_string(), Value::String(language));
            }
            page.insert(
                "block_count".to_string(),
                Value::from(u64::try_from(parsed.blocks.len()).unwrap_or(u64::MAX)),
            );
            page.insert(
                "glyph_count".to_string(),
                Value::from(u64::try_from(parsed.glyph_count).unwrap_or(u64::MAX)),
            );
            page.insert(
                "path_count".to_string(),
                Value::from(u64::try_from(parsed.path_count).unwrap_or(u64::MAX)),
            );
            page.insert(
                "image_count".to_string(),
                Value::from(u64::try_from(parsed.image_count).unwrap_or(u64::MAX)),
            );
            page.insert("resources".to_string(), Value::Array(page_resource_refs));
            page.insert("blocks".to_string(), Value::Array(parsed.blocks));
            page.insert("text".to_string(), Value::String(parsed.text.clone()));
            if !parsed.text.is_empty() {
                page_texts.push(parsed.text);
            }
            pages.push(Value::Object(page));
        }
    }

    if pages.is_empty() {
        return Err("xps: package has no pages".to_string());
    }

    let mut resources = Map::new();
    for (raw, resolved) in &all_references {
        let info = match find_entry(&package, resolved) {
            Some(name) => match package.hash_entry(name)? {
                Some((sha256, size)) => json!({
                    "present": true,
                    "path": name,
                    "size": size,
                    "sha256": sha256,
                }),
                None => json!({
                    "present": false,
                    "path": resolved,
                }),
            },
            None => json!({
                "present": false,
                "path": resolved,
            }),
        };
        resources.insert(raw.clone(), info);
    }

    let metadata = match read_optional_part(&package, "docProps/core.xml", MAX_XPS_XML_BYTES)? {
        Some((name, xml)) => {
            let parsed = parse_core_metadata(&xml, &name)?;
            Value::Object(parsed)
        }
        None => Value::Object(Map::new()),
    };

    let page_count = pages.len();
    let glyph_count: usize = pages
        .iter()
        .filter_map(|page| page.get("glyph_count").and_then(Value::as_u64))
        .filter_map(|count| usize::try_from(count).ok())
        .sum();
    let mut root = Map::new();
    root.insert("format".to_string(), Value::String("xps".to_string()));
    root.insert(
        "variant".to_string(),
        Value::String(if is_oxps { "oxps" } else { "xps" }.to_string()),
    );
    root.insert("document_sequence".to_string(), Value::String(fdseq_name));
    root.insert(
        "document_count".to_string(),
        Value::from(u64::try_from(document_paths.len()).unwrap_or(u64::MAX)),
    );
    root.insert(
        "page_count".to_string(),
        Value::from(u64::try_from(page_count).unwrap_or(u64::MAX)),
    );
    root.insert(
        "glyph_count".to_string(),
        Value::from(u64::try_from(glyph_count).unwrap_or(u64::MAX)),
    );
    root.insert("metadata".to_string(), metadata);
    root.insert("pages".to_string(), Value::Array(pages));
    root.insert("resources".to_string(), Value::Object(resources));
    root.insert("text".to_string(), Value::String(page_texts.join("\n\n")));
    Ok(Value::Object(root))
}

#[cfg(test)]
#[path = "../../tests/unit/diff/xps.rs"]
mod tests;
