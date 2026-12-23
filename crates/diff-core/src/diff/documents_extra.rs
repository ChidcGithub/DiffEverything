use crate::diff::package::Package;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use quick_xml::events::{BytesRef, Event};
use quick_xml::{Reader, XmlVersion};
use scraper::{ElementRef, Html, Node};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{Cursor, Read as _};
use zip::ZipArchive;

const MAX_ENTRY_BYTES: usize = 32 * 1024 * 1024;
const MAX_TOTAL_BYTES: usize = 256 * 1024 * 1024;
const MAX_RTF_GROUP_DEPTH: usize = 4096;
const MAX_MIME_PARTS: usize = 10_000;
const EPUB_MAX_HTML_DEPTH: usize = 128;
const EPUB_MAX_BLOCK_CHARS: usize = 16_384;

pub fn parse_odt(bytes: &[u8]) -> Result<Value, String> {
    parse_odf(bytes, "odt")
}

pub fn parse_odp(bytes: &[u8]) -> Result<Value, String> {
    parse_odf(bytes, "odp")
}

pub fn extract_odt_text(bytes: &[u8]) -> Result<String, String> {
    extract_odf_text(bytes, "odt")
}

pub fn extract_odp_text(bytes: &[u8]) -> Result<String, String> {
    extract_odf_text(bytes, "odp")
}

pub fn extract_epub_text(bytes: &[u8]) -> Result<String, String> {
    let value = parse_epub(bytes)?;
    let mut text = String::new();
    if let Some(chapters) = value.get("chapters").and_then(Value::as_array) {
        for chapter in chapters {
            let Some(chapter_text) = chapter.get("text").and_then(Value::as_str) else {
                continue;
            };
            if chapter_text.is_empty() {
                continue;
            }
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(chapter_text);
        }
    }
    Ok(text)
}

fn extract_odf_text(bytes: &[u8], format: &str) -> Result<String, String> {
    let value = parse_odf(bytes, format)?;
    Ok(value
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string())
}

fn parse_odf(bytes: &[u8], format: &str) -> Result<Value, String> {
    let files = unzip(bytes)?;
    let content = files
        .get("content.xml")
        .ok_or_else(|| format!("{format}: missing content.xml"))?;
    let (text, paragraphs, slides) = xml_text_counts(content)?;
    let metadata = files
        .get("meta.xml")
        .map(|xml| metadata_fields(xml))
        .transpose()?
        .unwrap_or_default();
    let entries = entry_inventory(&files);
    Ok(json!({
        "format": format,
        "mimetype": text_entry(&files, "mimetype"),
        "metadata": metadata,
        "text": text,
        "paragraphs": paragraphs,
        "slides": slides,
        "entries": entries,
    }))
}

pub fn parse_epub(bytes: &[u8]) -> Result<Value, String> {
    let files = unzip(bytes)?;
    let container = files
        .get("META-INF/container.xml")
        .ok_or_else(|| "epub: missing META-INF/container.xml".to_string())?;
    let rootfile = resolve_path("", &epub_rootfile(container)?);
    let opf = files
        .get(&rootfile)
        .ok_or_else(|| format!("epub: missing OPF {rootfile}"))?;
    let (metadata, manifest, spine) = epub_package(opf)?;
    let encryption = files
        .get("META-INF/encryption.xml")
        .map(|xml| epub_encryption(xml))
        .transpose()?
        .unwrap_or_default();
    let base = rootfile
        .rsplit_once('/')
        .map(|(directory, _)| directory)
        .unwrap_or("");
    let mut chapters = Vec::new();
    for idref in &spine {
        let Some(href) = manifest.get(idref) else {
            continue;
        };
        let path = resolve_path(base, href);
        let Some(data) = files.get(&path) else {
            continue;
        };
        let mut chapter = Map::new();
        chapter.insert("href".to_string(), Value::String(path.clone()));
        let algorithm = encryption.get(&path).cloned().or_else(|| {
            encryption.iter().find_map(|(uri, algorithm)| {
                (resolve_path(base, uri) == path).then(|| algorithm.clone())
            })
        });
        if let Some(algorithm) = algorithm {
            chapter.insert("encrypted".to_string(), Value::Bool(true));
            chapter.insert("algorithm".to_string(), Value::String(algorithm));
            chapter.insert("text".to_string(), Value::String(String::new()));
        } else {
            chapter.insert("text".to_string(), Value::String(html_text(data)));
        }
        chapters.push(Value::Object(chapter));
    }
    let entries = entry_inventory(&files);
    let mut value = Map::new();
    value.insert("format".to_string(), Value::String("epub".to_string()));
    value.insert("mimetype".to_string(), text_entry(&files, "mimetype"));
    value.insert("rootfile".to_string(), Value::String(rootfile));
    value.insert("metadata".to_string(), metadata);
    value.insert("spine".to_string(), json!(spine));
    value.insert("chapters".to_string(), Value::Array(chapters));
    value.insert("entries".to_string(), entries);
    if !encryption.is_empty() {
        value.insert(
            "encryption".to_string(),
            Value::Object(
                encryption
                    .into_iter()
                    .map(|(path, algorithm)| (path, Value::String(algorithm)))
                    .collect(),
            ),
        );
    }
    Ok(Value::Object(value))
}

/// Parse RTF into paragraphs plus the set of control words used.
pub fn parse_rtf(bytes: &[u8]) -> Result<Value, String> {
    let (text, control_words) = rtf_text(bytes)?;
    let paragraphs: Vec<Value> = text
        .split('\n')
        .map(str::trim)
        .filter(|paragraph| !paragraph.is_empty())
        .map(|paragraph| Value::String(paragraph.to_string()))
        .collect();
    Ok(json!({
        "format": "rtf",
        "paragraphs": paragraphs,
        "control_words": control_words.into_iter().collect::<Vec<_>>(),
        "characters": text.chars().count(),
    }))
}

/// Parse an RFC 5322 / MIME message into headers, text bodies, attachments and
/// a recursive part tree.
pub fn parse_eml(bytes: &[u8]) -> Result<Value, String> {
    let mut parts_left = MAX_MIME_PARTS;
    let root = parse_mime_entity(bytes, 0, &mut parts_left)?;
    let mut texts = Vec::new();
    let mut html = Vec::new();
    let mut attachments = Vec::new();
    collect_mail_parts(&root, &mut texts, &mut html, &mut attachments);
    let headers = root
        .get("headers")
        .cloned()
        .unwrap_or_else(|| Value::Object(Map::new()));
    Ok(json!({
        "format": "eml",
        "headers": headers,
        "text": texts.join("\n\n"),
        "html": html.join("\n\n"),
        "attachments": attachments,
        "parts": root,
    }))
}

pub(crate) fn unzip(bytes: &[u8]) -> Result<BTreeMap<String, Vec<u8>>, String> {
    const MAX_ZIP_ENTRIES: usize = 100_000;
    let cursor = Cursor::new(bytes);
    let mut archive = ZipArchive::new(cursor).map_err(|error| format!("zip: {error}"))?;
    if archive.len() > MAX_ZIP_ENTRIES {
        return Err(format!(
            "archive contains {} entries; limit is {MAX_ZIP_ENTRIES}",
            archive.len()
        ));
    }
    let mut files = BTreeMap::new();
    let mut total = 0usize;
    for index in 0..archive.len() {
        let mut entry = archive
            .by_index(index)
            .map_err(|error| format!("zip entry: {error}"))?;
        let name = entry.name().to_string();
        // The central directory size is only a claim. Read through a bounded
        // adapter and reject the package if the real payload is larger.
        let mut data = Vec::new();
        (&mut entry)
            .take(MAX_ENTRY_BYTES as u64 + 1)
            .read_to_end(&mut data)
            .map_err(|error| format!("zip read {name}: {error}"))?;
        if data.len() > MAX_ENTRY_BYTES {
            return Err(format!(
                "{name}: archive entry exceeds the {MAX_ENTRY_BYTES} byte limit"
            ));
        }
        total = total.saturating_add(data.len());
        if total > MAX_TOTAL_BYTES {
            return Err(format!(
                "archive expands beyond the {MAX_TOTAL_BYTES} byte limit"
            ));
        }
        files.insert(name, data);
    }
    Ok(files)
}

fn text_entry(files: &BTreeMap<String, Vec<u8>>, name: &str) -> Value {
    files
        .get(name)
        .map(|data| Value::String(String::from_utf8_lossy(data).trim().to_string()))
        .unwrap_or(Value::Null)
}

pub(crate) fn entry_inventory(files: &BTreeMap<String, Vec<u8>>) -> Value {
    Value::Array(
        files
            .iter()
            .map(|(name, data)| {
                json!({
                    "name": name,
                    "size": data.len(),
                    "sha256": hex(&Sha256::digest(data)),
                })
            })
            .collect(),
    )
}

fn xml_text_counts(xml: &[u8]) -> Result<(String, usize, usize), String> {
    let mut reader = Reader::from_reader(xml);
    reader.config_mut().trim_text(false);
    let mut text = String::new();
    let mut paragraphs = 0usize;
    let mut slides = 0usize;
    // Comments, tracked-change history and annotations are not part of the
    // visible document text even though they contain text:p elements.
    let mut skipped_depth = 0usize;
    let mut text_block_depth = 0usize;
    loop {
        match reader.read_event() {
            Ok(Event::Start(event)) => {
                if skipped_depth > 0 {
                    skipped_depth += 1;
                    continue;
                }
                match event.local_name().as_ref() {
                    "annotation" | "tracked-changes" => skipped_depth = 1,
                    "p" | "h" => {
                        paragraphs += 1;
                        text_block_depth += 1;
                        ensure_newline(&mut text);
                    }
                    "page" => {
                        slides += 1;
                        ensure_newline(&mut text);
                    }
                    "s" => append_odf_spaces(&event, &mut text),
                    "tab" => text.push('\t'),
                    "line-break" => text.push('\n'),
                    _ => {}
                }
            }
            Ok(Event::Empty(event)) => {
                if skipped_depth > 0 {
                    continue;
                }
                match event.local_name().as_ref() {
                    "p" | "h" => {
                        paragraphs += 1;
                        ensure_newline(&mut text);
                    }
                    "page" => {
                        slides += 1;
                        ensure_newline(&mut text);
                    }
                    "s" => append_odf_spaces(&event, &mut text),
                    "tab" => text.push('\t'),
                    "line-break" => text.push('\n'),
                    _ => {}
                }
            }
            Ok(Event::Text(event)) => {
                if skipped_depth == 0 {
                    let value = event.xml_content(XmlVersion::Implicit1_0);
                    if text_block_depth > 0 || !value.trim().is_empty() {
                        text.push_str(&value);
                    }
                }
            }
            Ok(Event::CData(event)) => {
                if skipped_depth == 0 {
                    let value = event.as_ref();
                    if text_block_depth > 0 || !value.trim().is_empty() {
                        text.push_str(value);
                    }
                }
            }
            Ok(Event::GeneralRef(event)) => {
                if skipped_depth == 0 {
                    let value = xml_reference_text(&event)?;
                    if text_block_depth > 0 || !value.trim().is_empty() {
                        text.push_str(&value);
                    }
                }
            }
            Ok(Event::End(event)) => {
                if skipped_depth > 0 {
                    skipped_depth -= 1;
                    continue;
                }
                if matches!(event.local_name().as_ref(), "p" | "h" | "page") {
                    ensure_newline(&mut text);
                    if matches!(event.local_name().as_ref(), "p" | "h") {
                        text_block_depth = text_block_depth.saturating_sub(1);
                    }
                }
            }
            Ok(Event::Eof) => break,
            Ok(_) => {}
            Err(error) => return Err(error.to_string()),
        }
    }
    Ok((text.trim().to_string(), paragraphs, slides))
}

pub(crate) fn append_odf_spaces(event: &quick_xml::events::BytesStart<'_>, text: &mut String) {
    let mut count = 1usize;
    for attribute in event.attributes().with_checks(false) {
        let Ok(attribute) = attribute else {
            continue;
        };
        if attribute.key.local_name().as_ref() == "c"
            && let Ok(value) = attribute.normalized_value(XmlVersion::Implicit1_0)
            && let Ok(parsed) = value.trim().parse::<usize>()
        {
            count = parsed.min(1024);
        }
    }
    text.push_str(&" ".repeat(count));
}

pub(crate) fn xml_reference_text(reference: &BytesRef<'_>) -> Result<String, String> {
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

fn append_metadata_text(map: &mut Map<String, Value>, name: &str, text: &str) {
    map.entry(name.to_string())
        .or_insert_with(|| Value::String(String::new()));
    if let Some(Value::String(existing)) = map.get_mut(name) {
        existing.push_str(text);
    }
}

fn trim_metadata_values(map: &mut Map<String, Value>) {
    for value in map.values_mut() {
        if let Value::String(text) = value {
            *text = text.trim().to_string();
        }
    }
}

pub(crate) fn metadata_fields(xml: &[u8]) -> Result<Value, String> {
    let keys: BTreeSet<&str> = [
        "title",
        "subject",
        "creator",
        "initial-creator",
        "description",
        "generator",
        "creation-date",
        "modification-date",
        "language",
        "keywords",
        "keyword",
        "editing-cycles",
        "editing-duration",
    ]
    .into_iter()
    .collect();
    let mut reader = Reader::from_reader(xml);
    reader.config_mut().trim_text(false);
    let mut map = Map::new();
    let mut depth = 0usize;
    let mut current: Option<(String, usize)> = None;
    loop {
        match reader.read_event() {
            Ok(Event::Start(event)) => {
                if current.is_none() {
                    let name = event.local_name().as_ref().to_string();
                    if keys.contains(name.as_str()) {
                        current = Some((name, depth));
                    }
                }
                depth += 1;
            }
            Ok(Event::Empty(_)) => {}
            Ok(Event::Text(event)) => {
                if let Some((name, _)) = &current {
                    let text = event.xml_content(XmlVersion::Implicit1_0);
                    append_metadata_text(&mut map, name, &text);
                }
            }
            Ok(Event::CData(event)) => {
                if let Some((name, _)) = &current {
                    append_metadata_text(&mut map, name, event.as_ref());
                }
            }
            Ok(Event::GeneralRef(event)) => {
                if let Some((name, _)) = &current {
                    let text = xml_reference_text(&event)?;
                    append_metadata_text(&mut map, name, &text);
                }
            }
            Ok(Event::End(_)) => {
                depth = depth.saturating_sub(1);
                if current.as_ref().is_some_and(|(_, at)| *at == depth) {
                    current = None;
                }
            }
            Ok(Event::Eof) => break,
            Ok(_) => {}
            Err(error) => return Err(error.to_string()),
        }
    }
    trim_metadata_values(&mut map);
    Ok(Value::Object(map))
}

fn attribute_local_value(
    event: &quick_xml::events::BytesStart<'_>,
    name: &str,
) -> Result<Option<String>, String> {
    for attribute in event.attributes().with_checks(false) {
        let attribute = attribute.map_err(|error| error.to_string())?;
        if attribute
            .key
            .local_name()
            .as_ref()
            .eq_ignore_ascii_case(name)
        {
            let value = attribute
                .normalized_value(XmlVersion::Implicit1_0)
                .map_err(|error| error.to_string())?
                .to_string();
            return Ok(Some(value));
        }
    }
    Ok(None)
}

fn epub_rootfile(xml: &[u8]) -> Result<String, String> {
    let mut reader = Reader::from_reader(xml);
    reader.config_mut().trim_text(true);
    loop {
        match reader.read_event() {
            Ok(Event::Start(event)) | Ok(Event::Empty(event)) => {
                if event.local_name().as_ref() == "rootfile"
                    && let Some(path) = attribute_local_value(&event, "full-path")?
                    && !path.trim().is_empty()
                {
                    return Ok(path);
                }
            }
            Ok(Event::Eof) => break,
            Ok(_) => {}
            Err(error) => return Err(error.to_string()),
        }
    }
    Err("epub: container.xml has no rootfile".to_string())
}

fn epub_manifest_item(
    event: &quick_xml::events::BytesStart<'_>,
) -> Result<Option<(String, String)>, String> {
    let id = attribute_local_value(event, "id")?;
    let href = attribute_local_value(event, "href")?;
    match (id, href) {
        (Some(id), Some(href)) if !id.is_empty() && !href.is_empty() => Ok(Some((id, href))),
        _ => Ok(None),
    }
}

fn epub_itemref(event: &quick_xml::events::BytesStart<'_>) -> Result<Option<String>, String> {
    attribute_local_value(event, "idref")
}

type EpubPackage = (Value, BTreeMap<String, String>, Vec<String>);

fn epub_package(xml: &[u8]) -> Result<EpubPackage, String> {
    let mut reader = Reader::from_reader(xml);
    reader.config_mut().trim_text(false);
    let mut metadata = Map::new();
    let mut manifest = BTreeMap::new();
    let mut spine = Vec::new();
    let mut depth = 0usize;
    let mut current_metadata: Option<(String, usize)> = None;
    let metadata_keys: BTreeSet<&str> = [
        "title",
        "creator",
        "language",
        "identifier",
        "date",
        "publisher",
        "description",
        "rights",
        "subject",
    ]
    .into_iter()
    .collect();
    loop {
        match reader.read_event() {
            Ok(Event::Start(event)) => {
                let local = event.local_name().as_ref().to_string();
                match local.as_str() {
                    "item" => {
                        if let Some((id, href)) = epub_manifest_item(&event)? {
                            manifest.insert(id, href);
                        }
                    }
                    "itemref" => {
                        if let Some(idref) = epub_itemref(&event)? {
                            spine.push(idref);
                        }
                    }
                    _ => {
                        if current_metadata.is_none() && metadata_keys.contains(local.as_str()) {
                            current_metadata = Some((local, depth));
                        }
                    }
                }
                depth += 1;
            }
            Ok(Event::Empty(event)) => {
                let local = event.local_name();
                match local.as_ref() {
                    "item" => {
                        if let Some((id, href)) = epub_manifest_item(&event)? {
                            manifest.insert(id, href);
                        }
                    }
                    "itemref" => {
                        if let Some(idref) = epub_itemref(&event)? {
                            spine.push(idref);
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::Text(event)) => {
                if let Some((name, _)) = &current_metadata {
                    let text = event.xml_content(XmlVersion::Implicit1_0);
                    append_metadata_text(&mut metadata, name, &text);
                }
            }
            Ok(Event::CData(event)) => {
                if let Some((name, _)) = &current_metadata {
                    append_metadata_text(&mut metadata, name, event.as_ref());
                }
            }
            Ok(Event::GeneralRef(event)) => {
                if let Some((name, _)) = &current_metadata {
                    let text = xml_reference_text(&event)?;
                    append_metadata_text(&mut metadata, name, &text);
                }
            }
            Ok(Event::End(_)) => {
                depth = depth.saturating_sub(1);
                if current_metadata
                    .as_ref()
                    .is_some_and(|(_, at)| *at == depth)
                {
                    current_metadata = None;
                }
            }
            Ok(Event::Eof) => break,
            Ok(_) => {}
            Err(error) => return Err(error.to_string()),
        }
    }
    trim_metadata_values(&mut metadata);
    Ok((Value::Object(metadata), manifest, spine))
}

fn epub_encryption(xml: &[u8]) -> Result<BTreeMap<String, String>, String> {
    let mut reader = Reader::from_reader(xml);
    reader.config_mut().trim_text(true);
    let mut encryption = BTreeMap::new();
    let mut algorithm = String::new();
    let mut uri: Option<String> = None;
    loop {
        match reader.read_event() {
            Ok(Event::Start(event)) | Ok(Event::Empty(event)) => {
                match event.local_name().as_ref() {
                    "EncryptedData" => {
                        algorithm.clear();
                        uri = None;
                    }
                    "EncryptionMethod" => {
                        if let Some(value) = attribute_local_value(&event, "Algorithm")? {
                            algorithm = value;
                        }
                    }
                    "CipherReference" => {
                        if let Some(value) = attribute_local_value(&event, "URI")? {
                            uri = Some(resolve_path("", value.trim()));
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::End(event)) => {
                if event.local_name().as_ref() == "EncryptedData"
                    && let Some(path) = uri.take()
                    && !path.is_empty()
                {
                    encryption.insert(path, algorithm.clone());
                }
            }
            Ok(Event::Eof) => break,
            Ok(_) => {}
            Err(error) => return Err(error.to_string()),
        }
    }
    Ok(encryption)
}

fn percent_decode(value: &str) -> Vec<u8> {
    let bytes = value.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && index + 2 < bytes.len()
            && let (Some(high), Some(low)) =
                (hex_digit(bytes[index + 1]), hex_digit(bytes[index + 2]))
        {
            output.push(high * 16 + low);
            index += 3;
            continue;
        }
        output.push(bytes[index]);
        index += 1;
    }
    output
}

fn resolve_path(base: &str, href: &str) -> String {
    let href = href.split(['#', '?']).next().unwrap_or(href);
    let decoded = String::from_utf8_lossy(&percent_decode(href)).into_owned();
    let mut parts: Vec<String> = if decoded.starts_with('/') {
        Vec::new()
    } else {
        base.split('/')
            .filter(|part| !part.is_empty())
            .map(str::to_string)
            .collect()
    };
    for part in decoded.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other.to_string()),
        }
    }
    parts.join("/")
}

fn html_text(data: &[u8]) -> String {
    let text = String::from_utf8_lossy(data);
    let text = text.trim_start_matches('\u{feff}');
    let document = Html::parse_document(text);
    let body = scraper::Selector::parse("body")
        .ok()
        .and_then(|selector| document.select(&selector).next());
    let root = body.unwrap_or_else(|| document.root_element());
    let mut raw = String::new();
    collect_html_element_text(root, &mut raw);
    raw.split('\n')
        .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

fn collect_html_element_text(element: ElementRef<'_>, output: &mut String) {
    let name = element.value().name();
    if matches!(name, "head" | "script" | "style" | "noscript" | "template") {
        return;
    }
    if name == "br" {
        output.push('\n');
        return;
    }
    let block = is_html_block(name);
    if block {
        output.push('\n');
    }
    for child in element.children() {
        match child.value() {
            Node::Text(text) => output.push_str(&text.text),
            Node::Element(_) => {
                if let Some(child_element) = ElementRef::wrap(child) {
                    collect_html_element_text(child_element, output);
                }
            }
            _ => {}
        }
    }
    if block {
        output.push('\n');
    }
}

fn is_html_block(name: &str) -> bool {
    matches!(
        name,
        "address"
            | "article"
            | "aside"
            | "blockquote"
            | "body"
            | "caption"
            | "dd"
            | "details"
            | "div"
            | "dl"
            | "dt"
            | "fieldset"
            | "figcaption"
            | "figure"
            | "footer"
            | "form"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "header"
            | "hgroup"
            | "hr"
            | "li"
            | "main"
            | "nav"
            | "ol"
            | "p"
            | "pre"
            | "section"
            | "summary"
            | "table"
            | "tbody"
            | "td"
            | "tfoot"
            | "th"
            | "thead"
            | "tr"
            | "ul"
    )
}

fn ensure_newline(text: &mut String) {
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
}

/// One extracted EPUB chapter block, using the same block granularity as the
/// DOCX/ODT/PPTX/PDF mixed-document mapper.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EpubBlock {
    pub(crate) path: String,
    pub(crate) kind: String,
    pub(crate) text: String,
}

#[derive(Debug, Default)]
pub(crate) struct ParsedEpubBlocks {
    pub(crate) blocks: Vec<EpubBlock>,
    pub(crate) metadata: BTreeMap<String, String>,
    pub(crate) truncated: bool,
}

#[allow(dead_code)]
pub(crate) fn extract_epub_blocks(
    bytes: &[u8],
    max_blocks: usize,
) -> Result<ParsedEpubBlocks, String> {
    let package = Package::new(bytes)?;
    parse_epub_document_blocks(&package, max_blocks)
}

/// Extracts chapter-scoped paragraph/heading blocks from an EPUB package so
/// EPUB can share the mixed-document block mapper in `documents.rs`.
pub(crate) fn parse_epub_document_blocks(
    package: &Package<'_>,
    max_blocks: usize,
) -> Result<ParsedEpubBlocks, String> {
    let container = package
        .read("META-INF/container.xml")
        .map_err(|_| "epub: missing META-INF/container.xml".to_string())?;
    let rootfile = resolve_path("", &epub_rootfile(&container)?);
    let opf = package
        .read(&rootfile)
        .map_err(|_| format!("epub: missing OPF {rootfile}"))?;
    let (metadata_value, manifest, spine) = epub_package(&opf)?;
    let encryption = if package.contains("META-INF/encryption.xml") {
        let data = package.read("META-INF/encryption.xml")?;
        epub_encryption(&data)?
    } else {
        BTreeMap::new()
    };
    let metadata = metadata_value
        .as_object()
        .map(|object| {
            object
                .iter()
                .filter_map(|(key, value)| {
                    value.as_str().map(|value| (key.clone(), value.to_string()))
                })
                .collect()
        })
        .unwrap_or_default();
    let base = rootfile
        .rsplit_once('/')
        .map(|(directory, _)| directory)
        .unwrap_or("");
    let mut parsed = ParsedEpubBlocks {
        blocks: Vec::new(),
        metadata,
        truncated: false,
    };
    let mut chapter_index = 0usize;
    for idref in &spine {
        let Some(href) = manifest.get(idref) else {
            continue;
        };
        let path = resolve_path(base, href);
        if !package.contains(&path) {
            continue;
        }
        chapter_index += 1;
        let algorithm = encryption.get(&path).cloned().or_else(|| {
            encryption.iter().find_map(|(uri, algorithm)| {
                (resolve_path(base, uri) == path).then(|| algorithm.clone())
            })
        });
        if algorithm.is_some() {
            continue;
        }
        if parsed.blocks.len() >= max_blocks {
            parsed.truncated = true;
            break;
        }
        let data = package.read(&path)?;
        let remaining = max_blocks.saturating_sub(parsed.blocks.len());
        let (chapter_blocks, chapter_truncated) = extract_epub_html_blocks(&data, remaining);
        if chapter_truncated {
            parsed.truncated = true;
        }
        let mut paragraph_index = 0usize;
        for (kind, text) in chapter_blocks {
            if parsed.blocks.len() >= max_blocks {
                parsed.truncated = true;
                break;
            }
            paragraph_index += 1;
            parsed.blocks.push(EpubBlock {
                path: format!("chapter[{chapter_index}]/p[{paragraph_index}]"),
                kind,
                text,
            });
        }
        if parsed.truncated && parsed.blocks.len() >= max_blocks {
            break;
        }
    }
    Ok(parsed)
}

struct EpubBlockCollector {
    blocks: Vec<(String, String)>,
    max_blocks: usize,
    truncated: bool,
}

fn extract_epub_html_blocks(data: &[u8], max_blocks: usize) -> (Vec<(String, String)>, bool) {
    let text = String::from_utf8_lossy(data);
    let text = text.trim_start_matches('\u{feff}');
    let document = Html::parse_document(text);
    let body = scraper::Selector::parse("body")
        .ok()
        .and_then(|selector| document.select(&selector).next());
    let root = body.unwrap_or_else(|| document.root_element());
    let mut collector = EpubBlockCollector {
        blocks: Vec::new(),
        max_blocks,
        truncated: false,
    };
    collect_epub_html_blocks(root, 0, &mut collector);
    (collector.blocks, collector.truncated)
}

fn collect_epub_html_blocks(
    element: ElementRef<'_>,
    depth: usize,
    collector: &mut EpubBlockCollector,
) {
    if collector.truncated && collector.blocks.len() >= collector.max_blocks {
        return;
    }
    if depth > EPUB_MAX_HTML_DEPTH {
        collector.truncated = true;
        return;
    }
    let name = element.value().name();
    if matches!(name, "head" | "script" | "style" | "noscript" | "template") {
        return;
    }
    if let Some(kind) = epub_html_block_kind(name) {
        let mut raw = String::new();
        let mut text_truncated = false;
        collect_html_text_bounded(
            element,
            0,
            &mut raw,
            EPUB_MAX_BLOCK_CHARS,
            &mut text_truncated,
        );
        if text_truncated {
            collector.truncated = true;
        }
        let text = normalize_epub_block_text(&raw);
        if !text.is_empty() {
            if collector.blocks.len() >= collector.max_blocks {
                collector.truncated = true;
                return;
            }
            collector.blocks.push((kind.to_string(), text));
        }
        return;
    }
    for child in element.children() {
        if let Some(child_element) = ElementRef::wrap(child) {
            collect_epub_html_blocks(child_element, depth + 1, collector);
        }
    }
}

fn epub_html_block_kind(name: &str) -> Option<&'static str> {
    match name {
        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => Some("heading"),
        "li" => Some("list-item"),
        "p" | "pre" | "blockquote" | "dt" | "dd" | "figcaption" | "caption" | "td" | "th" => {
            Some("paragraph")
        }
        _ => None,
    }
}

fn collect_html_text_bounded(
    element: ElementRef<'_>,
    depth: usize,
    output: &mut String,
    max_chars: usize,
    truncated: &mut bool,
) {
    if depth > EPUB_MAX_HTML_DEPTH {
        *truncated = true;
        return;
    }
    let name = element.value().name();
    if matches!(name, "head" | "script" | "style" | "noscript" | "template") {
        return;
    }
    if name == "br" {
        push_bounded_html(output, "\n", max_chars, truncated);
        return;
    }
    let block = is_html_block(name);
    if block {
        push_bounded_html(output, "\n", max_chars, truncated);
    }
    for child in element.children() {
        match child.value() {
            Node::Text(text) => push_bounded_html(output, &text.text, max_chars, truncated),
            Node::Element(_) => {
                if let Some(child_element) = ElementRef::wrap(child) {
                    collect_html_text_bounded(
                        child_element,
                        depth + 1,
                        output,
                        max_chars,
                        truncated,
                    );
                }
            }
            _ => {}
        }
    }
    if block {
        push_bounded_html(output, "\n", max_chars, truncated);
    }
}

fn push_bounded_html(output: &mut String, value: &str, max_chars: usize, truncated: &mut bool) {
    if value.is_empty() {
        return;
    }
    let count = output.chars().count();
    if count >= max_chars {
        *truncated = true;
        return;
    }
    let remaining = max_chars.saturating_sub(count);
    let mut chars = value.chars();
    for character in chars.by_ref().take(remaining) {
        output.push(character);
    }
    if chars.next().is_some() {
        *truncated = true;
    }
}

fn normalize_epub_block_text(raw: &str) -> String {
    raw.split('\n')
        .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

#[derive(Clone, Copy)]
struct RtfState {
    skip: bool,
    uc: usize,
    codepage: u32,
}

fn rtf_encoding(codepage: u32) -> &'static encoding_rs::Encoding {
    match codepage {
        65001 => encoding_rs::UTF_8,
        932 => encoding_rs::SHIFT_JIS,
        936 => encoding_rs::GBK,
        949 => encoding_rs::EUC_KR,
        950 => encoding_rs::BIG5,
        874 => encoding_rs::WINDOWS_874,
        1250 => encoding_rs::WINDOWS_1250,
        1251 => encoding_rs::WINDOWS_1251,
        1253 => encoding_rs::WINDOWS_1253,
        1254 => encoding_rs::WINDOWS_1254,
        1255 => encoding_rs::WINDOWS_1255,
        1256 => encoding_rs::WINDOWS_1256,
        1257 => encoding_rs::WINDOWS_1257,
        1258 => encoding_rs::WINDOWS_1258,
        1252 => encoding_rs::WINDOWS_1252,
        _ => encoding_rs::WINDOWS_1252,
    }
}

fn flush_rtf_output(
    output: &mut String,
    pending: &mut Vec<u8>,
    pending_high_surrogate: &mut Option<u16>,
    codepage: u32,
) {
    if pending_high_surrogate.take().is_some() {
        output.push('\u{fffd}');
    }
    if pending.is_empty() {
        return;
    }
    let encoding = rtf_encoding(codepage);
    let (text, _, _) = encoding.decode(pending);
    output.push_str(&text);
    pending.clear();
}

fn emit_rtf_char(
    output: &mut String,
    pending: &mut Vec<u8>,
    pending_high_surrogate: &mut Option<u16>,
    codepage: u32,
    character: char,
) {
    flush_rtf_output(output, pending, pending_high_surrogate, codepage);
    output.push(character);
}

fn rtf_special_char(word: &str) -> Option<char> {
    Some(match word {
        "emdash" => '\u{2014}',
        "endash" => '\u{2013}',
        "bullet" => '\u{2022}',
        "lquote" => '\u{2018}',
        "rquote" => '\u{2019}',
        "ldblquote" => '\u{201c}',
        "rdblquote" => '\u{201d}',
        "emspace" => '\u{2003}',
        "enspace" => '\u{2002}',
        "qmspace" => '\u{2005}',
        "zwj" => '\u{200d}',
        "zwnj" => '\u{200c}',
        "ltrmark" => '\u{200e}',
        "rtlmark" => '\u{200f}',
        _ => return None,
    })
}

fn rtf_text(bytes: &[u8]) -> Result<(String, BTreeSet<String>), String> {
    let mut output = String::new();
    let mut control_words = BTreeSet::new();
    let mut stack: Vec<RtfState> = Vec::new();
    let mut state = RtfState {
        skip: false,
        uc: 1,
        codepage: 1252,
    };
    let mut pending: Vec<u8> = Vec::new();
    let mut pending_high_surrogate: Option<u16> = None;
    let mut index = 0usize;
    while index < bytes.len() {
        match bytes[index] {
            b'{' => {
                if stack.len() >= MAX_RTF_GROUP_DEPTH {
                    return Err(format!(
                        "RTF: group nesting exceeds {MAX_RTF_GROUP_DEPTH} levels"
                    ));
                }
                flush_rtf_output(
                    &mut output,
                    &mut pending,
                    &mut pending_high_surrogate,
                    state.codepage,
                );
                stack.push(state);
                index += 1;
            }
            b'}' => {
                flush_rtf_output(
                    &mut output,
                    &mut pending,
                    &mut pending_high_surrogate,
                    state.codepage,
                );
                if let Some(previous) = stack.pop() {
                    state = previous;
                }
                index += 1;
            }
            b'\\' => {
                index += 1;
                if index >= bytes.len() {
                    break;
                }
                let next = bytes[index];
                if next == b'*' {
                    state.skip = true;
                    index += 1;
                    continue;
                }
                if next == b'\'' {
                    if index + 2 < bytes.len() {
                        if let (Some(high), Some(low)) =
                            (hex_digit(bytes[index + 1]), hex_digit(bytes[index + 2]))
                            && !state.skip
                        {
                            pending.push(high * 16 + low);
                        }
                        index += 3;
                    } else {
                        index = bytes.len();
                    }
                    continue;
                }
                if next == b'\\' || next == b'{' || next == b'}' {
                    if !state.skip {
                        pending.push(next);
                    }
                    index += 1;
                    continue;
                }
                if next == b'~' {
                    if !state.skip {
                        pending.push(b' ');
                    }
                    index += 1;
                    continue;
                }
                if next == b'-' {
                    index += 1;
                    continue;
                }
                if next == b'_' {
                    if !state.skip {
                        pending.push(b'-');
                    }
                    index += 1;
                    continue;
                }
                let word_start = index;
                while index < bytes.len() && bytes[index].is_ascii_alphabetic() {
                    index += 1;
                }
                let word = String::from_utf8_lossy(&bytes[word_start..index]).into_owned();
                if word.is_empty() {
                    index += 1;
                    continue;
                }
                let mut parameter = String::new();
                if index < bytes.len() && (bytes[index] == b'-' || bytes[index].is_ascii_digit()) {
                    if bytes[index] == b'-' {
                        parameter.push('-');
                        index += 1;
                    }
                    while index < bytes.len() && bytes[index].is_ascii_digit() {
                        parameter.push(char::from(bytes[index]));
                        index += 1;
                    }
                }
                control_words.insert(format!("{word}{parameter}"));
                if index < bytes.len() && bytes[index] == b' ' {
                    index += 1;
                }
                if word == "bin" {
                    let count = parameter.parse::<usize>().unwrap_or(0);
                    index = index.saturating_add(count).min(bytes.len());
                    continue;
                }
                if word == "ansicpg" {
                    if let Ok(codepage) = parameter.parse::<u32>()
                        && codepage != state.codepage
                    {
                        flush_rtf_output(
                            &mut output,
                            &mut pending,
                            &mut pending_high_surrogate,
                            state.codepage,
                        );
                        state.codepage = codepage;
                    }
                    continue;
                }
                if word == "uc" {
                    if let Ok(value) = parameter.parse::<i32>() {
                        state.uc = if value < 0 {
                            0
                        } else {
                            (value as usize).min(255)
                        };
                    }
                    continue;
                }
                if is_rtf_destination(&word) {
                    state.skip = true;
                }
                if state.skip {
                    continue;
                }
                match word.as_str() {
                    "par" | "line" | "page" | "sect" | "row" | "nestrow" => emit_rtf_char(
                        &mut output,
                        &mut pending,
                        &mut pending_high_surrogate,
                        state.codepage,
                        '\n',
                    ),
                    "cell" | "nestcell" | "tab" => emit_rtf_char(
                        &mut output,
                        &mut pending,
                        &mut pending_high_surrogate,
                        state.codepage,
                        '\t',
                    ),
                    "u" => {
                        let Ok(value) = parameter.parse::<i32>() else {
                            continue;
                        };
                        if !pending.is_empty() {
                            flush_rtf_output(
                                &mut output,
                                &mut pending,
                                &mut pending_high_surrogate,
                                state.codepage,
                            );
                        }
                        let code = (i64::from(value)).rem_euclid(65_536) as u32;
                        if (0xD800..=0xDBFF).contains(&code) {
                            if pending_high_surrogate.take().is_some() {
                                output.push('\u{fffd}');
                            }
                            pending_high_surrogate = Some(code as u16);
                        } else if (0xDC00..=0xDFFF).contains(&code) {
                            if let Some(high) = pending_high_surrogate.take() {
                                let combined =
                                    0x1_0000 + ((u32::from(high) - 0xD800) << 10) + (code - 0xDC00);
                                output.push(char::from_u32(combined).unwrap_or('\u{fffd}'));
                            } else {
                                output.push('\u{fffd}');
                            }
                        } else {
                            if pending_high_surrogate.take().is_some() {
                                output.push('\u{fffd}');
                            }
                            output.push(char::from_u32(code).unwrap_or('\u{fffd}'));
                        }
                        let mut remaining = state.uc;
                        while remaining > 0 && index < bytes.len() {
                            match bytes[index] {
                                b'\\' => {
                                    if index + 1 < bytes.len() && bytes[index + 1] == b'\'' {
                                        index = (index + 4).min(bytes.len());
                                        remaining -= 1;
                                    } else if index + 1 < bytes.len()
                                        && matches!(
                                            bytes[index + 1],
                                            b'\\' | b'{' | b'}' | b'~' | b'-' | b'_'
                                        )
                                    {
                                        index += 2;
                                        remaining -= 1;
                                    } else {
                                        break;
                                    }
                                }
                                b'{' | b'}' => break,
                                b'\r' | b'\n' => index += 1,
                                _ => {
                                    index += 1;
                                    remaining -= 1;
                                }
                            }
                        }
                    }
                    _ => {
                        if let Some(character) = rtf_special_char(&word) {
                            emit_rtf_char(
                                &mut output,
                                &mut pending,
                                &mut pending_high_surrogate,
                                state.codepage,
                                character,
                            );
                        }
                    }
                }
            }
            b'\r' | b'\n' => index += 1,
            byte => {
                if !state.skip {
                    pending.push(byte);
                }
                index += 1;
            }
        }
    }
    flush_rtf_output(
        &mut output,
        &mut pending,
        &mut pending_high_surrogate,
        state.codepage,
    );
    Ok((output, control_words))
}

fn is_rtf_destination(word: &str) -> bool {
    matches!(
        word,
        "fonttbl"
            | "colortbl"
            | "stylesheet"
            | "info"
            | "pict"
            | "object"
            | "header"
            | "headerl"
            | "headerr"
            | "headerf"
            | "footer"
            | "footerl"
            | "footerr"
            | "footerf"
            | "footnote"
            | "annotation"
            | "field"
            | "fldinst"
            | "listtable"
            | "listoverridetable"
            | "revtbl"
            | "rsidtbl"
            | "generator"
            | "xmlnstbl"
            | "themedata"
            | "colorschememapping"
            | "datastore"
            | "latentstyles"
            | "pgptbl"
            | "pnseclvl"
            | "filetbl"
            | "bkmkstart"
            | "bkmkend"
            | "xe"
            | "tc"
            | "shprslt"
            | "nonshppict"
            | "datafield"
            | "private"
    )
}

fn parse_mime_entity(data: &[u8], depth: usize, parts_left: &mut usize) -> Result<Value, String> {
    if depth > 32 {
        return Err("eml: MIME nesting too deep".to_string());
    }
    if *parts_left == 0 {
        return Err(format!("eml: part count exceeds {MAX_MIME_PARTS}"));
    }
    *parts_left -= 1;
    let (header_block, body) = split_headers(data);
    let headers = parse_headers(header_block);
    let (content_type, params) = headers
        .get("content-type")
        .map(|value| parse_content_type(value))
        .unwrap_or_else(|| ("text/plain".to_string(), BTreeMap::new()));
    let (disposition, disposition_params) = headers
        .get("content-disposition")
        .map(|value| parse_content_disposition(value))
        .unwrap_or_else(|| (String::new(), BTreeMap::new()));
    let filename = parameter_value(&disposition_params, "filename")
        .map(|value| decode_encoded_words(&value))
        .or_else(|| parameter_value(&params, "name").map(|value| decode_encoded_words(&value)))
        .filter(|name| !name.is_empty());
    let transfer = headers
        .get("content-transfer-encoding")
        .map(|value| value.trim().to_ascii_lowercase())
        .unwrap_or_default();
    let charset = parameter_value(&params, "charset");
    let attachment =
        filename.is_some() || disposition == "attachment" || !content_type.starts_with("text/");
    let mut part = Map::new();
    part.insert("headers".to_string(), json!(headers));
    part.insert(
        "content_type".to_string(),
        Value::String(content_type.clone()),
    );
    if let Some(filename) = &filename {
        part.insert("filename".to_string(), Value::String(filename.clone()));
    }
    if content_type.starts_with("multipart/") {
        let Some(boundary) = parameter_value(&params, "boundary").filter(|value| !value.is_empty())
        else {
            part.insert(
                "body".to_string(),
                Value::String(String::from_utf8_lossy(body).into_owned()),
            );
            return Ok(Value::Object(part));
        };
        let mut children = Vec::new();
        for piece in split_multipart(body, boundary.as_bytes()) {
            if piece.iter().all(u8::is_ascii_whitespace) {
                continue;
            }
            children.push(parse_mime_entity(piece, depth + 1, parts_left)?);
        }
        part.insert("parts".to_string(), Value::Array(children));
        return Ok(Value::Object(part));
    }
    let decoded = decode_body(body, &transfer);
    let text_body = if content_type.starts_with("text/") {
        Some(decode_text(&decoded, charset.as_deref()))
    } else {
        None
    };
    part.insert("size".to_string(), json!(decoded.len()));
    part.insert(
        "sha256".to_string(),
        Value::String(hex(&Sha256::digest(&decoded))),
    );
    if let Some(text_body) = text_body {
        part.insert(
            "text".to_string(),
            Value::String(text_body.trim().to_string()),
        );
    }
    if attachment {
        part.insert("attachment".to_string(), Value::Bool(true));
    }
    Ok(Value::Object(part))
}

fn collect_mail_parts(
    part: &Value,
    texts: &mut Vec<String>,
    html: &mut Vec<String>,
    attachments: &mut Vec<Value>,
) {
    if let Some(children) = part.get("parts").and_then(Value::as_array) {
        for child in children {
            collect_mail_parts(child, texts, html, attachments);
        }
        return;
    }
    let content_type = part
        .get("content_type")
        .and_then(Value::as_str)
        .unwrap_or("application/octet-stream");
    if part
        .get("attachment")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        attachments.push(json!({
            "filename": part.get("filename").cloned().unwrap_or(Value::Null),
            "content_type": content_type,
            "size": part.get("size").cloned().unwrap_or(Value::Null),
            "sha256": part.get("sha256").cloned().unwrap_or(Value::Null),
        }));
        return;
    }
    if let Some(text) = part.get("text").and_then(Value::as_str) {
        if content_type.starts_with("text/html") {
            html.push(text.to_string());
        } else if content_type.starts_with("text/") {
            texts.push(text.to_string());
        }
    }
}

fn split_headers(text: &[u8]) -> (&[u8], &[u8]) {
    let crlf = text.windows(4).position(|window| window == b"\r\n\r\n");
    let lf = text.windows(2).position(|window| window == b"\n\n");
    match (crlf, lf) {
        (Some(crlf), Some(lf)) if crlf <= lf => (&text[..crlf], &text[crlf + 4..]),
        (Some(crlf), _) => (&text[..crlf], &text[crlf + 4..]),
        (None, Some(lf)) => (&text[..lf], &text[lf + 2..]),
        (None, None) => (text, &[]),
    }
}

fn should_decode_header(key: &str) -> bool {
    !matches!(
        key,
        "content-type"
            | "content-transfer-encoding"
            | "content-disposition"
            | "content-id"
            | "mime-version"
            | "content-length"
    )
}

fn parse_headers(block: &[u8]) -> BTreeMap<String, String> {
    let text = match std::str::from_utf8(block) {
        Ok(text) => text.to_string(),
        Err(_) => decode_text(block, Some("windows-1252")),
    };
    let mut headers: BTreeMap<String, String> = BTreeMap::new();
    let mut current: Option<String> = None;
    for line in text.lines() {
        if line.starts_with(' ') || line.starts_with('\t') {
            if let Some(key) = &current
                && let Some(value) = headers.get_mut(key)
            {
                value.push(' ');
                value.push_str(line.trim());
            }
            continue;
        }
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let key = key.trim().to_ascii_lowercase();
        if key.is_empty() {
            continue;
        }
        headers.insert(key.clone(), value.trim().to_string());
        current = Some(key);
    }
    for (key, value) in &mut headers {
        if should_decode_header(key) {
            *value = decode_encoded_words(value);
        }
    }
    headers
}

fn decode_encoded_words(input: &str) -> String {
    if !input.contains("=?") {
        return input.to_string();
    }
    let mut output = String::new();
    let mut rest = input;
    let mut last_encoded = false;
    while !rest.is_empty() {
        let Some(start) = rest.find("=?") else {
            output.push_str(rest);
            break;
        };
        let (plain, after) = rest.split_at(start);
        if let Some((decoded, consumed)) = parse_encoded_word(after) {
            if !(last_encoded
                && plain
                    .chars()
                    .all(|ch| matches!(ch, ' ' | '\t' | '\r' | '\n')))
            {
                output.push_str(plain);
            }
            output.push_str(&decoded);
            rest = &after[consumed..];
            last_encoded = true;
        } else {
            output.push_str(plain);
            output.push_str("=?");
            rest = &after[2..];
            last_encoded = false;
        }
    }
    output
}

fn parse_encoded_word(input: &str) -> Option<(String, usize)> {
    let inner = input.strip_prefix("=?")?;
    let charset_end = inner.find('?')?;
    let charset = &inner[..charset_end];
    if charset.is_empty() || charset.chars().any(char::is_whitespace) {
        return None;
    }
    let rest = &inner[charset_end + 1..];
    let encoding_end = rest.find('?')?;
    let encoding = rest[..encoding_end].to_ascii_uppercase();
    let rest = &rest[encoding_end + 1..];
    let text_end = rest.find("?=")?;
    let encoded_text = &rest[..text_end];
    if encoded_text.chars().any(char::is_whitespace) {
        return None;
    }
    let bytes = match encoding.as_str() {
        "B" => {
            let compact: String = encoded_text
                .chars()
                .filter(|ch| !ch.is_whitespace())
                .collect();
            let mut padded = compact;
            while !padded.len().is_multiple_of(4) {
                padded.push('=');
            }
            BASE64.decode(padded.as_bytes()).ok()?
        }
        "Q" => decode_q_encoding(encoded_text),
        _ => return None,
    };
    let charset = charset.split('*').next().unwrap_or(charset);
    let decoded = decode_text(&bytes, (!charset.is_empty()).then_some(charset));
    let consumed = 2 + charset_end + 1 + encoding_end + 1 + text_end + 2;
    Some((decoded, consumed))
}

fn decode_q_encoding(text: &str) -> Vec<u8> {
    let bytes = text.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] == b'_' {
            output.push(b' ');
            index += 1;
        } else if bytes[index] == b'='
            && index + 2 < bytes.len()
            && let (Some(high), Some(low)) =
                (hex_digit(bytes[index + 1]), hex_digit(bytes[index + 2]))
        {
            output.push(high * 16 + low);
            index += 3;
        } else {
            output.push(bytes[index]);
            index += 1;
        }
    }
    output
}

fn split_parameter_parts(value: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut quoted = false;
    let mut escaped = false;
    for (index, character) in value.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match character {
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            ';' if !quoted => {
                parts.push(&value[start..index]);
                start = index + 1;
            }
            _ => {}
        }
    }
    parts.push(&value[start..]);
    parts
}

fn unquote_parameter(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"') {
        let inner = &trimmed[1..trimmed.len() - 1];
        let mut output = String::with_capacity(inner.len());
        let mut escaped = false;
        for character in inner.chars() {
            if escaped {
                output.push(character);
                escaped = false;
            } else if character == '\\' {
                escaped = true;
            } else {
                output.push(character);
            }
        }
        if escaped {
            output.push('\\');
        }
        output
    } else {
        trimmed.to_string()
    }
}

fn parse_header_parameters(value: &str) -> (String, BTreeMap<String, String>) {
    let parts = split_parameter_parts(value);
    let mut iter = parts.into_iter();
    let main = iter.next().unwrap_or("").trim().to_ascii_lowercase();
    let mut params = BTreeMap::new();
    for part in iter {
        let Some((key, value)) = part.split_once('=') else {
            continue;
        };
        let key = key.trim().to_ascii_lowercase();
        if key.is_empty() {
            continue;
        }
        params.insert(key, unquote_parameter(value));
    }
    (main, params)
}

fn parse_content_type(value: &str) -> (String, BTreeMap<String, String>) {
    let (content_type, params) = parse_header_parameters(value);
    if content_type.is_empty() {
        ("text/plain".to_string(), params)
    } else {
        (content_type, params)
    }
}

fn parse_content_disposition(value: &str) -> (String, BTreeMap<String, String>) {
    parse_header_parameters(value)
}

fn decode_rfc2231_single(value: &str) -> String {
    let parts: Vec<&str> = value.splitn(3, '\'').collect();
    let (charset, encoded) = if parts.len() == 3 {
        (parts[0], parts[2])
    } else {
        ("", value)
    };
    let bytes = percent_decode(encoded);
    let charset = (!charset.trim().is_empty()).then_some(charset.trim());
    decode_text(&bytes, charset)
}

fn decode_rfc2231_segments(segments: &BTreeMap<usize, (bool, &str)>) -> String {
    let mut bytes = Vec::new();
    let mut charset: Option<String> = None;
    for (index, (encoded, value)) in segments {
        if *encoded {
            let mut part = *value;
            if *index == 0 && charset.is_none() {
                let pieces: Vec<&str> = part.splitn(3, '\'').collect();
                if pieces.len() == 3 {
                    let label = pieces[0].trim();
                    if !label.is_empty() {
                        charset = Some(label.to_string());
                    }
                    part = pieces[2];
                }
            }
            bytes.extend_from_slice(&percent_decode(part));
        } else {
            bytes.extend_from_slice(value.as_bytes());
        }
    }
    decode_text(&bytes, charset.as_deref())
}

fn parameter_value(params: &BTreeMap<String, String>, key: &str) -> Option<String> {
    let extended_key = format!("{key}*");
    if let Some(value) = params.get(&extended_key) {
        return Some(decode_rfc2231_single(value));
    }
    let mut segments: BTreeMap<usize, (bool, &str)> = BTreeMap::new();
    for (name, value) in params {
        let Some(rest) = name.strip_prefix(&extended_key) else {
            continue;
        };
        if rest.is_empty() {
            continue;
        }
        let (digits, encoded) = match rest.strip_suffix('*') {
            Some(digits) => (digits, true),
            None => (rest, false),
        };
        if let Ok(index) = digits.parse::<usize>() {
            segments.insert(index, (encoded, value.as_str()));
        }
    }
    if !segments.is_empty() {
        return Some(decode_rfc2231_segments(&segments));
    }
    params.get(key).cloned()
}

fn split_multipart<'a>(body: &'a [u8], boundary: &[u8]) -> Vec<&'a [u8]> {
    let mut delimiter = Vec::with_capacity(boundary.len() + 2);
    delimiter.extend_from_slice(b"--");
    delimiter.extend_from_slice(boundary);
    let mut parts = Vec::new();
    let mut current_start: Option<usize> = None;
    let mut saw_delimiter = false;
    let mut index = 0usize;
    while index < body.len() {
        let line_start = index;
        let line_end = body[index..].iter().position(|&byte| byte == b'\n');
        let (content_end, next) = match line_end {
            Some(offset) => {
                let newline = index + offset;
                let content_end = if newline > index && body[newline - 1] == b'\r' {
                    newline - 1
                } else {
                    newline
                };
                (content_end, newline + 1)
            }
            None => (body.len(), body.len()),
        };
        let line = &body[line_start..content_end];
        if let Some(rest) = line.strip_prefix(delimiter.as_slice()) {
            let closing = rest
                .strip_prefix(b"--")
                .is_some_and(|trailing| trailing.iter().all(|b| *b == b' ' || *b == b'\t'));
            let valid =
                closing || rest.is_empty() || rest.iter().all(|b| *b == b' ' || *b == b'\t');
            if valid {
                saw_delimiter = true;
                if let Some(start) = current_start {
                    let mut end = line_start;
                    if end >= start + 2 && &body[end - 2..end] == b"\r\n" {
                        end -= 2;
                    } else if end > start && body[end - 1] == b'\n' {
                        end -= 1;
                    }
                    parts.push(&body[start..end]);
                }
                if closing {
                    current_start = None;
                    break;
                }
                current_start = Some(next);
            }
        }
        if line_end.is_none() {
            break;
        }
        index = next;
    }
    if !saw_delimiter {
        return vec![body];
    }
    if let Some(start) = current_start {
        parts.push(&body[start..]);
    }
    parts
}

fn decode_body(body: &[u8], transfer: &str) -> Vec<u8> {
    match transfer {
        "base64" => {
            let compact: Vec<u8> = body
                .iter()
                .copied()
                .filter(|byte| !byte.is_ascii_whitespace())
                .collect();
            BASE64
                .decode(compact.as_slice())
                .unwrap_or_else(|_| body.to_vec())
        }
        "quoted-printable" => decode_quoted_printable(body),
        _ => body.to_vec(),
    }
}

fn decode_quoted_printable(input: impl AsRef<[u8]>) -> Vec<u8> {
    let bytes = input.as_ref();
    let mut output = Vec::new();
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] == b'=' {
            let mut probe = index + 1;
            while probe < bytes.len() && matches!(bytes[probe], b' ' | b'\t') {
                probe += 1;
            }
            if probe < bytes.len() && bytes[probe] == b'\n' {
                index = probe + 1;
                continue;
            }
            if probe < bytes.len() && bytes[probe] == b'\r' {
                // Quoted-printable soft breaks normally use CRLF.
                index = if bytes.get(probe + 1) == Some(&b'\n') {
                    probe + 2
                } else {
                    probe + 1
                };
                continue;
            }
            if index + 2 < bytes.len()
                && let (Some(high), Some(low)) =
                    (hex_digit(bytes[index + 1]), hex_digit(bytes[index + 2]))
            {
                output.push(high * 16 + low);
                index += 3;
                continue;
            }
        }
        output.push(bytes[index]);
        index += 1;
    }
    output
}

fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn decode_text(bytes: &[u8], charset: Option<&str>) -> String {
    let encoding = charset
        .map(str::trim)
        .and_then(|name| encoding_rs::Encoding::for_label(name.as_bytes()))
        .unwrap_or(encoding_rs::UTF_8);
    let (text, _, _) = encoding.decode(bytes);
    text.into_owned()
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(output, "{byte:02x}");
    }
    output
}

#[cfg(test)]
#[path = "../../tests/unit/diff/documents_extra.rs"]
mod tests;
