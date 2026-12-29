use crate::diff::package::Package;
use crate::diff::{table, text};
use crate::engine::ResourceBudget;
use crate::model::{
    BlockChange, CellChange, ChangeKind, DocumentDiff, DocumentTableDiff, FieldChange, MediaChange,
    PresentationDiff, RowChangeKind, ShapeChange, SlideChange, TableDiff, TableRowChange,
};
use quick_xml::events::{BytesStart, Event};
use quick_xml::{Reader, XmlVersion};
use rayon::prelude::*;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

/// One open ZIP package per input side. DOCX/PPTX/ODT/ODP parsing and media
/// hashing share it, so the central directory is scanned once instead of once
/// per part.
type MediaHashes = BTreeMap<String, (String, u64)>;

pub fn extract_pdf_text(bytes: &[u8]) -> std::result::Result<String, String> {
    let page_aware = page_aware_pdf_text(bytes);
    if let Ok(Some(text)) = &page_aware {
        return Ok(text.clone());
    }
    #[cfg(feature = "pdf-fallback")]
    {
        pdf_extract::extract_text_from_mem(bytes).map_err(|error| error.to_string())
    }
    #[cfg(not(feature = "pdf-fallback"))]
    {
        match page_aware {
            Ok(_) => Err("PDF contains no extractable page text".to_string()),
            Err(error) => Err(error),
        }
    }
}

fn page_aware_pdf_text(bytes: &[u8]) -> std::result::Result<Option<String>, String> {
    let document = lopdf::Document::load_mem(bytes).map_err(|error| error.to_string())?;
    let pages: Vec<(u32, lopdf::ObjectId)> = document.get_pages().into_iter().collect();
    if pages.len() > PDF_MAX_PAGES {
        return Err(format!(
            "PDF: page count {} exceeds the {PDF_MAX_PAGES} page limit",
            pages.len()
        ));
    }
    if pages.is_empty() {
        return Ok(None);
    }

    let mut out = format!("# PDF pages: {}\n", pages.len());
    let mut extracted_chars = 0usize;
    for (page, page_id) in pages {
        let extraction = PdfPageWalker::extract(&document, page, page_id);
        let page_text = extraction.text;
        let page_text = page_text.trim();
        if page_text.is_empty() {
            continue;
        }
        out.push_str(&format!("# Page {page}\n{page_text}\n\n"));
        extracted_chars += page_text.chars().count();
    }

    if extracted_chars == 0 {
        return Ok(None);
    }
    Ok(Some(normalize_text(out)))
}

pub fn extract_ofd_text(bytes: &[u8]) -> std::result::Result<String, String> {
    let package = Package::new(bytes)?;
    extract_ofd_text_package(&package)
}

fn extract_ofd_text_package(package: &Package<'_>) -> std::result::Result<String, String> {
    let parsed = parse_ofd_package(package)?;
    let mut out = String::new();
    for (index, text) in parsed.pages.iter().enumerate() {
        if !text.trim().is_empty() {
            out.push_str(&format!("# Page {}\n{}\n\n", index + 1, text.trim()));
        }
    }
    if out.trim().is_empty() {
        return Err("OFD contains no extractable text".to_string());
    }
    Ok(normalize_text(out))
}

#[derive(Debug, Default)]
struct OfdManifest {
    metadata: BTreeMap<String, String>,
    doc_roots: Vec<String>,
    signature_parts: Vec<String>,
}

#[derive(Debug, Default)]
struct OfdDocumentManifest {
    pages: Vec<String>,
    template_pages: Vec<String>,
    default_size: Option<String>,
}

#[derive(Debug, Default)]
struct OfdPagePart {
    raw_text: String,
    blocks: Vec<OfdTextBlock>,
    size: Option<String>,
    templates: Vec<String>,
}

#[derive(Debug, Default)]
struct OfdTextBlock {
    text: String,
    style: Option<String>,
    position: Option<String>,
}

struct OfdTextObjectState {
    boundary: Option<(f64, f64)>,
    style: Option<String>,
}

impl OfdTextObjectState {
    fn from_event(event: &BytesStart<'_>) -> Self {
        let boundary = attribute_value(event, "Boundary").and_then(|value| ofd_xy(&value));
        let mut style_parts = Vec::new();
        for name in [
            "Font",
            "Size",
            "FillColor",
            "StrokeColor",
            "Weight",
            "Bold",
            "Italic",
        ] {
            if let Some(value) = attribute_value(event, name) {
                let value = value.trim();
                if !value.is_empty() {
                    style_parts.push(format!("{}={}", name.to_ascii_lowercase(), value));
                }
            }
        }
        Self {
            boundary,
            style: (!style_parts.is_empty()).then(|| style_parts.join(";")),
        }
    }

    fn block_meta(&self, code_xy: Option<(f64, f64)>) -> (Option<String>, Option<String>) {
        (self.style.clone(), ofd_position(self.boundary, code_xy))
    }
}

struct OfdPageTarget {
    part: String,
    doc_dir: String,
    default_size: Option<String>,
    document_templates: Vec<String>,
}

struct ParsedOfd {
    pages: Vec<String>,
    blocks: Vec<ParsedBlock>,
    metadata: BTreeMap<String, String>,
    truncated: bool,
}

fn parse_ofd_package(package: &Package<'_>) -> std::result::Result<ParsedOfd, String> {
    parse_ofd_package_limited(package, usize::MAX)
}

fn parse_ofd_package_limited(
    package: &Package<'_>,
    max_blocks: usize,
) -> std::result::Result<ParsedOfd, String> {
    let mut metadata = BTreeMap::new();
    let mut truncated = false;
    let mut doc_roots = Vec::new();
    let mut manifest_signatures = Vec::new();
    if let Some(manifest_name) = find_ofd_part(package, "OFD.xml") {
        let xml = package.read_text(&manifest_name)?;
        let manifest = parse_ofd_manifest(&xml)?;
        metadata.extend(manifest.metadata);
        doc_roots = manifest.doc_roots;
        manifest_signatures = manifest.signature_parts;
    }

    let mut targets = Vec::new();
    for doc_root in &doc_roots {
        let Some(doc_part) = resolve_ofd_part(package, &[""], doc_root) else {
            continue;
        };
        let xml = match package.read_text(&doc_part) {
            Ok(xml) => xml,
            Err(error) if is_budget_error(&error) => return Err(error),
            Err(_) => continue,
        };
        let manifest = match parse_ofd_document_manifest(&xml) {
            Ok(manifest) => manifest,
            // Keep the previous tolerant behavior: a missing or damaged
            // Document.xml falls back to scanning Pages/*/Content.xml.
            Err(_) => continue,
        };
        if manifest.pages.is_empty() {
            continue;
        }
        let doc_dir = ofd_parent_dir(&doc_part);
        for base_loc in manifest.pages {
            let Some(part) = resolve_ofd_part(package, &[doc_dir.as_str(), ""], &base_loc) else {
                return Err(format!("OFD page part not found: {base_loc}"));
            };
            targets.push(OfdPageTarget {
                part,
                doc_dir: doc_dir.clone(),
                default_size: manifest.default_size.clone(),
                document_templates: manifest.template_pages.clone(),
            });
        }
    }

    if targets.is_empty() {
        let fallback = ofd_fallback_page_parts(package);
        if fallback.is_empty() {
            return Err("no OFD page XML found".to_string());
        }
        for part in fallback {
            let doc_dir = ofd_doc_dir_from_page_part(&part);
            targets.push(OfdPageTarget {
                part,
                doc_dir,
                default_size: None,
                document_templates: Vec::new(),
            });
        }
    }

    add_ofd_signature_metadata(package, &manifest_signatures, &mut metadata)?;

    let mut pages = Vec::with_capacity(targets.len());
    let mut blocks = Vec::new();
    for (page_index, target) in targets.into_iter().enumerate() {
        let page_number = page_index + 1;
        let page_xml = package.read_text(&target.part)?;
        let main =
            parse_ofd_page_xml(&page_xml).map_err(|error| format!("{}: {error}", target.part))?;
        let OfdPagePart {
            raw_text: mut page_raw,
            blocks: mut page_blocks,
            size: page_size,
            templates: page_templates,
        } = main;

        let page_dir = ofd_parent_dir(&target.part);
        let mut pending_templates = page_templates;
        pending_templates.extend(target.document_templates.iter().cloned());
        let mut visited = BTreeSet::new();
        visited.insert(normalize_ofd_name(&target.part));
        let mut cursor = 0usize;
        while cursor < pending_templates.len() {
            let reference = pending_templates[cursor].clone();
            cursor += 1;
            let Some(part) = resolve_ofd_part(
                package,
                &[target.doc_dir.as_str(), page_dir.as_str(), ""],
                &reference,
            ) else {
                continue;
            };
            if !visited.insert(normalize_ofd_name(&part)) {
                continue;
            }
            let xml = package.read_text(&part)?;
            let template = parse_ofd_page_xml(&xml).map_err(|error| format!("{part}: {error}"))?;
            if !template.raw_text.trim().is_empty() {
                if !page_raw.trim().is_empty() {
                    page_raw.push('\n');
                }
                page_raw.push_str(template.raw_text.trim());
            }
            page_blocks.extend(template.blocks);
            pending_templates.extend(template.templates);
        }

        pages.push(normalize_text(page_raw));
        let mut block_number = 0usize;
        for block in page_blocks {
            if blocks.len() >= max_blocks {
                truncated = true;
                continue;
            }
            block_number += 1;
            blocks.push(ParsedBlock {
                path: format!("page[{page_number}]/block[{block_number}]"),
                kind: "text".to_string(),
                text: block.text,
                style: block.style,
                position: block.position,
            });
        }
        if let Some(size) = page_size.or(target.default_size) {
            metadata.insert(format!("page[{page_number}]/size"), size);
        }
    }

    Ok(ParsedOfd {
        pages,
        blocks,
        metadata,
        truncated,
    })
}

fn ofd_reference_text(reference: &quick_xml::events::BytesRef<'_>) -> String {
    if let Ok(Some(character)) = reference.resolve_char_ref() {
        return character.to_string();
    }
    let name: &str = reference;
    if let Some(resolved) = quick_xml::escape::resolve_predefined_entity(name) {
        return resolved.to_string();
    }
    format!("&{name};")
}

fn ofd_xy(value: &str) -> Option<(f64, f64)> {
    let mut values = value
        .split(|character: char| character.is_whitespace() || character == ',')
        .filter(|part| !part.is_empty());
    let x = values.next()?.parse::<f64>().ok()?;
    let y = values.next()?.parse::<f64>().ok()?;
    (x.is_finite() && y.is_finite()).then_some((x, y))
}

fn ofd_physical_box_size(value: &str) -> Option<String> {
    let mut values = Vec::with_capacity(4);
    for part in value
        .split(|character: char| character.is_whitespace() || character == ',')
        .filter(|part| !part.is_empty())
    {
        let number = part.parse::<f64>().ok()?;
        if !number.is_finite() {
            return None;
        }
        values.push(number);
        if values.len() == 4 {
            break;
        }
    }
    if values.len() < 4 {
        return None;
    }
    let width = (values[2] - values[0]).abs();
    let height = (values[3] - values[1]).abs();
    Some(format!("{width:.1}x{height:.1}"))
}

fn ofd_position(boundary: Option<(f64, f64)>, code: Option<(f64, f64)>) -> Option<String> {
    let (x, y) = match (boundary, code) {
        (Some((bx, by)), Some((cx, cy))) => (bx + cx, by + cy),
        (Some((bx, by)), None) => (bx, by),
        (None, Some((cx, cy))) => (cx, cy),
        (None, None) => return None,
    };
    Some(format!("x={x:.1},y={y:.1}"))
}

fn parse_ofd_page_xml(xml: &str) -> std::result::Result<OfdPagePart, String> {
    let xml = xml.strip_prefix('\u{feff}').unwrap_or(xml);
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut part = OfdPagePart::default();
    let mut depth = 0usize;
    let mut saw_root = false;
    let mut in_text_code = false;
    let mut code_text = String::new();
    let mut code_xy: Option<(f64, f64)> = None;
    let mut current_object: Option<OfdTextObjectState> = None;
    let mut physical_capture: Option<(usize, String)> = None;

    loop {
        match reader.read_event() {
            Ok(Event::Start(event)) => {
                let local_name = event.local_name();
                let local = local_name.as_ref();
                if !saw_root {
                    if local != "Page" {
                        return Err(format!("OFD page root is not Page: {local}"));
                    }
                    saw_root = true;
                }
                match local {
                    "TextObject" => {
                        current_object = Some(OfdTextObjectState::from_event(&event));
                    }
                    "TextCode" => {
                        in_text_code = true;
                        code_text.clear();
                        let x = attribute_value(&event, "X")
                            .and_then(|value| value.trim().parse::<f64>().ok());
                        let y = attribute_value(&event, "Y")
                            .and_then(|value| value.trim().parse::<f64>().ok());
                        code_xy = x.zip(y).filter(|(x, y)| x.is_finite() && y.is_finite());
                    }
                    "PhysicalBox" if physical_capture.is_none() => {
                        physical_capture = Some((depth, String::new()));
                    }
                    "TemplatePage" => {
                        if let Some(base_loc) = attribute_value(&event, "BaseLoc") {
                            let base_loc = base_loc.trim();
                            if !base_loc.is_empty() {
                                part.templates.push(base_loc.to_string());
                            }
                        }
                    }
                    _ => {}
                }
                depth += 1;
            }
            Ok(Event::Empty(event)) => {
                let local_name = event.local_name();
                let local = local_name.as_ref();
                if !saw_root {
                    if local != "Page" {
                        return Err(format!("OFD page root is not Page: {local}"));
                    }
                    saw_root = true;
                }
                if local == "TemplatePage"
                    && let Some(base_loc) = attribute_value(&event, "BaseLoc")
                {
                    let base_loc = base_loc.trim();
                    if !base_loc.is_empty() {
                        part.templates.push(base_loc.to_string());
                    }
                }
            }
            Ok(Event::Text(event)) => {
                let value = event.xml_content(XmlVersion::Implicit1_0);
                if in_text_code {
                    code_text.push_str(&value);
                }
                if let Some((_, buffer)) = physical_capture.as_mut() {
                    buffer.push_str(&value);
                }
            }
            Ok(Event::CData(event)) => {
                let value = event.as_ref();
                if in_text_code {
                    code_text.push_str(value);
                }
                if let Some((_, buffer)) = physical_capture.as_mut() {
                    buffer.push_str(value);
                }
            }
            Ok(Event::GeneralRef(event)) => {
                let value = ofd_reference_text(&event);
                if in_text_code {
                    code_text.push_str(&value);
                }
                if let Some((_, buffer)) = physical_capture.as_mut() {
                    buffer.push_str(&value);
                }
            }
            Ok(Event::End(event)) => {
                depth = depth.saturating_sub(1);
                let local_name = event.local_name();
                let local = local_name.as_ref();
                match local {
                    "TextCode" if in_text_code => {
                        in_text_code = false;
                        part.raw_text.push_str(&code_text);
                        part.raw_text.push('\n');
                        let text = code_text.trim();
                        if !text.is_empty() {
                            let (style, position) = match &current_object {
                                Some(object) => object.block_meta(code_xy),
                                None => (None, ofd_position(None, code_xy)),
                            };
                            part.blocks.push(OfdTextBlock {
                                text: text.to_string(),
                                style,
                                position,
                            });
                        }
                    }
                    "TextObject" => {
                        part.raw_text.push('\n');
                        current_object = None;
                    }
                    "PhysicalBox"
                        if physical_capture
                            .as_ref()
                            .is_some_and(|(at, _)| *at == depth) =>
                    {
                        if let Some((_, buffer)) = physical_capture.take()
                            && part.size.is_none()
                        {
                            part.size = ofd_physical_box_size(&buffer);
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::Eof) => break,
            Ok(_) => {}
            Err(error) => return Err(error.to_string()),
        }
    }
    if !saw_root {
        return Err("OFD page has no root element".to_string());
    }
    Ok(part)
}

#[allow(dead_code)]
fn extract_ofd_xml(xml: &str) -> std::result::Result<String, String> {
    Ok(parse_ofd_page_xml(xml)?.raw_text.trim().to_string())
}

fn parse_ofd_manifest(xml: &str) -> std::result::Result<OfdManifest, String> {
    let xml = xml.strip_prefix('\u{feff}').unwrap_or(xml);
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut manifest = OfdManifest::default();
    let mut depth = 0usize;
    let mut saw_root = false;
    let mut doc_info_depth: Option<usize> = None;
    let mut leaf: Option<(String, usize, String)> = None;
    let mut capture: Option<(&'static str, usize, String)> = None;

    loop {
        match reader.read_event() {
            Ok(Event::Start(event)) => {
                let local_name = event.local_name();
                let local = local_name.as_ref().to_string();
                if !saw_root {
                    if local != "OFD" {
                        return Err(format!("OFD.xml root is not OFD: {local}"));
                    }
                    saw_root = true;
                    if let Some(version) = attribute_value(&event, "Version") {
                        let version = version.trim();
                        if !version.is_empty() {
                            manifest
                                .metadata
                                .insert("ofd/version".to_string(), version.to_string());
                        }
                    }
                }
                if local == "DocInfo" {
                    doc_info_depth = Some(depth);
                } else if local == "DocRoot" {
                    capture = Some(("docroot", depth, String::new()));
                } else if local == "Signatures" {
                    capture = Some(("signatures", depth, String::new()));
                } else if doc_info_depth.is_some() && leaf.is_none() && local != "CustomDatas" {
                    let key = if local == "CustomData" {
                        match attribute_value(&event, "Name") {
                            Some(name) if !name.trim().is_empty() => {
                                format!("CustomData/{}", name.trim())
                            }
                            _ => "CustomData".to_string(),
                        }
                    } else {
                        local
                    };
                    leaf = Some((key, depth, String::new()));
                }
                depth += 1;
            }
            Ok(Event::Empty(event)) => {
                let local_name = event.local_name();
                let local = local_name.as_ref();
                if !saw_root {
                    if local != "OFD" {
                        return Err(format!("OFD.xml root is not OFD: {local}"));
                    }
                    saw_root = true;
                    if let Some(version) = attribute_value(&event, "Version") {
                        let version = version.trim();
                        if !version.is_empty() {
                            manifest
                                .metadata
                                .insert("ofd/version".to_string(), version.to_string());
                        }
                    }
                }
            }
            Ok(Event::Text(event)) => {
                let value = event.xml_content(XmlVersion::Implicit1_0);
                if let Some((_, _, buffer)) = capture.as_mut() {
                    buffer.push_str(&value);
                }
                if let Some((_, _, buffer)) = leaf.as_mut() {
                    buffer.push_str(&value);
                }
            }
            Ok(Event::CData(event)) => {
                let value = event.as_ref();
                if let Some((_, _, buffer)) = capture.as_mut() {
                    buffer.push_str(value);
                }
                if let Some((_, _, buffer)) = leaf.as_mut() {
                    buffer.push_str(value);
                }
            }
            Ok(Event::GeneralRef(event)) => {
                let value = ofd_reference_text(&event);
                if let Some((_, _, buffer)) = capture.as_mut() {
                    buffer.push_str(&value);
                }
                if let Some((_, _, buffer)) = leaf.as_mut() {
                    buffer.push_str(&value);
                }
            }
            Ok(Event::End(event)) => {
                depth = depth.saturating_sub(1);
                let local_name = event.local_name();
                let local = local_name.as_ref();
                let finish_capture = capture.as_ref().is_some_and(|(kind, at, _)| {
                    *at == depth
                        && ((*kind == "docroot" && local == "DocRoot")
                            || (*kind == "signatures" && local == "Signatures"))
                });
                if finish_capture && let Some((kind, _, buffer)) = capture.take() {
                    let trimmed = buffer.trim();
                    if !trimmed.is_empty() {
                        match kind {
                            "docroot" => manifest.doc_roots.push(trimmed.to_string()),
                            _ => manifest.signature_parts.push(trimmed.to_string()),
                        }
                    }
                }
                if leaf.as_ref().is_some_and(|(_, at, _)| *at == depth)
                    && let Some((key, _, buffer)) = leaf.take()
                {
                    let trimmed = buffer.trim();
                    if !trimmed.is_empty() {
                        manifest
                            .metadata
                            .insert(format!("docinfo/{key}"), trimmed.to_string());
                    }
                }
                if doc_info_depth == Some(depth) && local == "DocInfo" {
                    doc_info_depth = None;
                }
            }
            Ok(Event::Eof) => break,
            Ok(_) => {}
            Err(error) => return Err(error.to_string()),
        }
    }
    if !saw_root {
        return Err("OFD.xml has no root element".to_string());
    }
    Ok(manifest)
}

fn parse_ofd_document_manifest(xml: &str) -> std::result::Result<OfdDocumentManifest, String> {
    let xml = xml.strip_prefix('\u{feff}').unwrap_or(xml);
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut manifest = OfdDocumentManifest::default();
    let mut depth = 0usize;
    let mut saw_root = false;
    let mut physical_capture: Option<(usize, String)> = None;

    loop {
        match reader.read_event() {
            Ok(Event::Start(event)) => {
                let local_name = event.local_name();
                let local = local_name.as_ref();
                if !saw_root {
                    if local != "Document" {
                        return Err(format!("document root is not Document: {local}"));
                    }
                    saw_root = true;
                }
                match local {
                    "Page" => {
                        if let Some(base_loc) = attribute_value(&event, "BaseLoc") {
                            let base_loc = base_loc.trim();
                            if !base_loc.is_empty() {
                                manifest.pages.push(base_loc.to_string());
                            }
                        }
                    }
                    "TemplatePage" => {
                        if let Some(base_loc) = attribute_value(&event, "BaseLoc") {
                            let base_loc = base_loc.trim();
                            if !base_loc.is_empty() {
                                manifest.template_pages.push(base_loc.to_string());
                            }
                        }
                    }
                    "PhysicalBox" if physical_capture.is_none() => {
                        physical_capture = Some((depth, String::new()));
                    }
                    _ => {}
                }
                depth += 1;
            }
            Ok(Event::Empty(event)) => {
                let local_name = event.local_name();
                let local = local_name.as_ref();
                if !saw_root {
                    if local != "Document" {
                        return Err(format!("document root is not Document: {local}"));
                    }
                    saw_root = true;
                }
                match local {
                    "Page" => {
                        if let Some(base_loc) = attribute_value(&event, "BaseLoc") {
                            let base_loc = base_loc.trim();
                            if !base_loc.is_empty() {
                                manifest.pages.push(base_loc.to_string());
                            }
                        }
                    }
                    "TemplatePage" => {
                        if let Some(base_loc) = attribute_value(&event, "BaseLoc") {
                            let base_loc = base_loc.trim();
                            if !base_loc.is_empty() {
                                manifest.template_pages.push(base_loc.to_string());
                            }
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::Text(event)) => {
                if let Some((_, buffer)) = physical_capture.as_mut() {
                    buffer.push_str(&event.xml_content(XmlVersion::Implicit1_0));
                }
            }
            Ok(Event::CData(event)) => {
                if let Some((_, buffer)) = physical_capture.as_mut() {
                    buffer.push_str(event.as_ref());
                }
            }
            Ok(Event::GeneralRef(event)) => {
                if let Some((_, buffer)) = physical_capture.as_mut() {
                    buffer.push_str(&ofd_reference_text(&event));
                }
            }
            Ok(Event::End(event)) => {
                depth = depth.saturating_sub(1);
                let local_name = event.local_name();
                let local = local_name.as_ref();
                if local == "PhysicalBox"
                    && physical_capture
                        .as_ref()
                        .is_some_and(|(at, _)| *at == depth)
                    && let Some((_, buffer)) = physical_capture.take()
                    && manifest.default_size.is_none()
                {
                    manifest.default_size = ofd_physical_box_size(&buffer);
                }
            }
            Ok(Event::Eof) => break,
            Ok(_) => {}
            Err(error) => return Err(error.to_string()),
        }
    }
    if !saw_root {
        return Err("Document.xml has no root element".to_string());
    }
    Ok(manifest)
}

fn normalize_ofd_name(name: &str) -> String {
    name.replace('\\', "/")
}

fn ofd_parent_dir(part: &str) -> String {
    let normalized = normalize_ofd_name(part);
    match normalized.rsplit_once('/') {
        Some((dir, _)) if !dir.is_empty() => dir.to_string(),
        _ => String::new(),
    }
}

fn find_ofd_part(package: &Package<'_>, candidate: &str) -> Option<String> {
    if package.contains(candidate) {
        return Some(candidate.to_string());
    }
    let normalized = normalize_ofd_name(candidate);
    if normalized != candidate && package.contains(&normalized) {
        return Some(normalized);
    }
    package
        .names
        .iter()
        .find(|name| {
            let normalized_name = normalize_ofd_name(name);
            normalized_name == normalized || normalized_name.eq_ignore_ascii_case(&normalized)
        })
        .cloned()
}

fn resolve_ofd_part(package: &Package<'_>, bases: &[&str], raw: &str) -> Option<String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    let normalized_raw = normalize_ofd_name(raw);
    let mut candidates = Vec::new();
    if normalized_raw.starts_with('/') {
        candidates.push(resolve_part_path("", &normalized_raw));
    } else {
        for base in bases {
            let base = normalize_ofd_name(base);
            let base = base.trim_matches('/');
            candidates.push(resolve_part_path(base, &normalized_raw));
        }
        candidates.push(resolve_part_path("", &normalized_raw));
    }
    let mut tried = BTreeSet::new();
    for candidate in candidates {
        if !tried.insert(candidate.clone()) {
            continue;
        }
        if let Some(found) = find_ofd_part(package, &candidate) {
            return Some(found);
        }
    }
    None
}

fn ofd_part_is_page_content(name: &str) -> bool {
    let normalized = normalize_ofd_name(name);
    if normalized.ends_with('/') {
        return false;
    }
    let has_pages = normalized
        .split('/')
        .any(|segment| segment.eq_ignore_ascii_case("Pages"));
    if !has_pages {
        return false;
    }
    normalized
        .rsplit('/')
        .next()
        .is_some_and(|file| file.eq_ignore_ascii_case("Content.xml"))
}

fn ofd_part_is_any_page_xml(name: &str) -> bool {
    let normalized = normalize_ofd_name(name);
    if normalized.ends_with('/') {
        return false;
    }
    let has_pages = normalized
        .split('/')
        .any(|segment| segment.eq_ignore_ascii_case("Pages"));
    has_pages && normalized.to_ascii_lowercase().ends_with(".xml")
}

fn natural_cmp(left: &str, right: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let left_chars: Vec<char> = left.chars().collect();
    let right_chars: Vec<char> = right.chars().collect();
    let (mut left_index, mut right_index) = (0usize, 0usize);
    while left_index < left_chars.len() && right_index < right_chars.len() {
        if left_chars[left_index].is_ascii_digit() && right_chars[right_index].is_ascii_digit() {
            let left_start = left_index;
            while left_index < left_chars.len() && left_chars[left_index].is_ascii_digit() {
                left_index += 1;
            }
            let right_start = right_index;
            while right_index < right_chars.len() && right_chars[right_index].is_ascii_digit() {
                right_index += 1;
            }
            let left_digits = &left_chars[left_start..left_index];
            let right_digits = &right_chars[right_start..right_index];
            let left_zeroes = left_digits
                .iter()
                .position(|character| *character != '0')
                .unwrap_or(left_digits.len());
            let right_zeroes = right_digits
                .iter()
                .position(|character| *character != '0')
                .unwrap_or(right_digits.len());
            let left_significant = &left_digits[left_zeroes..];
            let right_significant = &right_digits[right_zeroes..];
            let ordering = left_significant
                .len()
                .cmp(&right_significant.len())
                .then_with(|| left_significant.cmp(right_significant));
            if ordering != Ordering::Equal {
                return ordering;
            }
        } else {
            let ordering = left_chars[left_index].cmp(&right_chars[right_index]);
            if ordering != Ordering::Equal {
                return ordering;
            }
            left_index += 1;
            right_index += 1;
        }
    }
    left_chars
        .len()
        .saturating_sub(left_index)
        .cmp(&right_chars.len().saturating_sub(right_index))
        .then_with(|| left.cmp(right))
}

fn ofd_fallback_page_parts(package: &Package<'_>) -> Vec<String> {
    let mut parts: Vec<String> = package
        .names
        .iter()
        .filter(|name| ofd_part_is_page_content(name))
        .cloned()
        .collect();
    if parts.is_empty() {
        parts = package
            .names
            .iter()
            .filter(|name| ofd_part_is_any_page_xml(name))
            .cloned()
            .collect();
    }
    parts.sort_by(|left, right| {
        let left = normalize_ofd_name(left);
        let right = normalize_ofd_name(right);
        natural_cmp(&left, &right).then_with(|| left.cmp(&right))
    });
    let mut seen = BTreeSet::new();
    parts.retain(|name| seen.insert(normalize_ofd_name(name)));
    parts
}

fn ofd_doc_dir_from_page_part(part: &str) -> String {
    let normalized = normalize_ofd_name(part);
    let segments: Vec<&str> = normalized.split('/').collect();
    if let Some(index) = segments
        .iter()
        .position(|segment| segment.eq_ignore_ascii_case("Pages"))
        && index > 0
    {
        return segments[..index].join("/");
    }
    ofd_parent_dir(&normalized)
}

fn ofd_media_part(name: &str) -> bool {
    let normalized = normalize_ofd_name(name);
    if normalized.ends_with('/') {
        return false;
    }
    let lower = normalized.to_ascii_lowercase();
    let in_resources = normalized
        .split('/')
        .any(|segment| segment.eq_ignore_ascii_case("Res"));
    if in_resources {
        return !lower.ends_with(".xml");
    }
    let extension = lower.rsplit('.').next().unwrap_or("");
    matches!(
        extension,
        "png"
            | "jpg"
            | "jpeg"
            | "gif"
            | "bmp"
            | "tif"
            | "tiff"
            | "webp"
            | "svg"
            | "ttf"
            | "otf"
            | "ttc"
            | "woff"
            | "woff2"
            | "emf"
            | "wmf"
            | "mp3"
            | "mp4"
            | "wav"
            | "ogg"
    )
}

fn ofd_media_hashes(package: &Package<'_>) -> std::result::Result<(MediaHashes, bool), String> {
    let mut hashes = MediaHashes::new();
    let mut incomplete = false;
    for name in package.names.iter().filter(|name| ofd_media_part(name)) {
        match package.hash_entry(name) {
            Ok(Some((hash, size))) => {
                hashes.insert(name.clone(), (hash, size));
            }
            Ok(None) => incomplete = true,
            Err(error) if error.contains("expanded-bytes budget exhausted") => {
                return Err(error);
            }
            Err(_) => incomplete = true,
        }
    }
    Ok((hashes, incomplete))
}

fn add_ofd_signature_metadata(
    package: &Package<'_>,
    manifest_signatures: &[String],
    metadata: &mut BTreeMap<String, String>,
) -> std::result::Result<(), String> {
    let mut names = BTreeSet::new();
    for name in &package.names {
        if name.ends_with('/') {
            continue;
        }
        let normalized = normalize_ofd_name(name);
        let in_signs = normalized
            .split('/')
            .any(|segment| segment.eq_ignore_ascii_case("Signs"));
        let signatures_file = normalized
            .rsplit('/')
            .next()
            .is_some_and(|file| file.eq_ignore_ascii_case("Signatures.xml"));
        if in_signs || signatures_file {
            names.insert(name.clone());
        }
    }
    for raw in manifest_signatures {
        if let Some(part) = resolve_ofd_part(package, &[""], raw) {
            names.insert(part);
        }
    }
    for name in names {
        match package.hash_entry(&name) {
            Ok(Some((hash, size))) => {
                metadata.insert(
                    format!("signature/{}", normalize_ofd_name(&name)),
                    format!("{hash}:{size}"),
                );
            }
            Ok(None) => {}
            Err(error) if error.contains("expanded-bytes budget exhausted") => {
                return Err(error);
            }
            Err(_) => {}
        }
    }
    Ok(())
}

pub fn extract_docx_text(bytes: &[u8]) -> std::result::Result<String, String> {
    let package = Package::new(bytes)?;
    extract_docx_text_package(&package)
}

fn extract_docx_text_package(package: &Package<'_>) -> std::result::Result<String, String> {
    let mut part_names: Vec<&String> = package
        .names
        .iter()
        .filter(|name| is_word_text_part(name))
        .collect();
    part_names.sort();
    if !part_names.iter().any(|name| *name == "word/document.xml") {
        return Err("DOCX has no word/document.xml".to_string());
    }

    let mut out = String::new();
    for name in part_names {
        let xml = package.read_text(name)?;
        let text = extract_word_xml(&xml)?;
        if text.trim().is_empty() {
            continue;
        }
        if name != "word/document.xml" {
            let label = name.rsplit('/').next().unwrap_or(name);
            out.push_str(&format!("# {label}\n"));
        }
        out.push_str(&text);
        out.push_str("\n\n");
    }
    Ok(normalize_text(out))
}

pub fn extract_pptx_text(bytes: &[u8]) -> std::result::Result<String, String> {
    let package = Package::new(bytes)?;
    extract_pptx_text_package(&package)
}

fn extract_pptx_text_package(package: &Package<'_>) -> std::result::Result<String, String> {
    let slides = slide_part_order(package)?;
    if slides.is_empty() {
        return Err("no slides found in PPTX".to_string());
    }

    let mut out = String::new();
    for (index, (name, _)) in slides.iter().enumerate() {
        let xml = package.read_text(name)?;
        let text = extract_slide_text(&xml)?;
        // Use the presentation order, not the slideN.xml file number: a
        // reordered deck keeps its file names but changes slide order.
        out.push_str(&format!("# Slide {}\n{text}\n\n", index + 1));
        if let Some(notes_name) = slide_notes_part(package, name)? {
            let notes_xml = package.read_text(&notes_name)?;
            let notes = extract_notes_text(&notes_xml)?;
            if !notes.is_empty() {
                out.push_str(&format!("# Notes {}\n{notes}\n\n", index + 1));
            }
        }
    }
    if out.trim().is_empty() {
        return Err("PPTX contains no extractable slide text".to_string());
    }
    Ok(normalize_text(out))
}

/// Returns slide parts in presentation order, resolved through
/// `ppt/presentation.xml` and its relationships. Falls back to numeric file
/// names when the package does not expose a usable slide list.
fn slide_part_order(package: &Package<'_>) -> std::result::Result<Vec<(String, bool)>, String> {
    if package.contains("ppt/presentation.xml") {
        let presentation_xml = match package.read_text("ppt/presentation.xml") {
            Ok(xml) => Some(xml),
            Err(error) if is_budget_error(&error) => return Err(error),
            Err(_) => None,
        };
        if let Some(xml) = presentation_xml
            && let Ok(ids) = presentation_slide_ids(&xml)
            && !ids.is_empty()
            && package.contains("ppt/_rels/presentation.xml.rels")
        {
            let rels_xml = match package.read_text("ppt/_rels/presentation.xml.rels") {
                Ok(rels_xml) => Some(rels_xml),
                Err(error) if is_budget_error(&error) => return Err(error),
                Err(_) => None,
            };
            if let Some(rels_xml) = rels_xml {
                let rels = relationships(&rels_xml)?;
                let targets: std::collections::BTreeMap<String, String> = rels
                    .into_iter()
                    .filter(|(_, kind, _)| kind.ends_with("/slide"))
                    .map(|(id, _, target)| (id, resolve_part_path("ppt", &target)))
                    .collect();
                let mut ordered = Vec::new();
                for (id, hidden) in ids {
                    if let Some(target) = targets.get(&id)
                        && package.contains(target)
                    {
                        ordered.push((target.clone(), hidden));
                    }
                }
                if !ordered.is_empty() {
                    // Keep slides whose relationship was not resolvable instead of
                    // silently dropping them.
                    let mut numbered = numbered_parts(&package.names, "ppt/slides/slide", ".xml");
                    numbered.sort_by_key(|(number, _)| *number);
                    for (_, name) in numbered {
                        if !ordered.iter().any(|(existing, _)| existing == &name) {
                            ordered.push((name, false));
                        }
                    }
                    return Ok(ordered);
                }
            }
        }
    }

    let mut slides = numbered_parts(&package.names, "ppt/slides/slide", ".xml");
    slides.sort_by_key(|(number, _)| *number);
    Ok(slides.into_iter().map(|(_, name)| (name, false)).collect())
}

fn presentation_slide_ids(xml: &str) -> std::result::Result<Vec<(String, bool)>, String> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);
    let mut in_slide_list = false;
    let mut ids = Vec::new();
    loop {
        match reader.read_event() {
            Ok(Event::Start(event)) | Ok(Event::Empty(event)) => {
                let name = event.local_name();
                match name.as_ref() {
                    "sldIdLst" => in_slide_list = true,
                    "sldId" if in_slide_list => {
                        if let Some(id) = relationship_id(&event)? {
                            let hidden = attribute_value(&event, "show")
                                .is_some_and(|value| matches!(value.as_str(), "0" | "false"));
                            ids.push((id, hidden));
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::End(event)) => {
                if event.local_name().as_ref() == "sldIdLst" {
                    in_slide_list = false;
                }
            }
            Ok(Event::Eof) => break,
            Ok(_) => {}
            Err(error) => return Err(error.to_string()),
        }
    }
    Ok(ids)
}

fn relationship_id(event: &BytesStart<'_>) -> std::result::Result<Option<String>, String> {
    for attribute in event.attributes().with_checks(false) {
        let attribute = attribute.map_err(|error| error.to_string())?;
        let key = attribute.key.as_ref();
        if key.ends_with(":id") && !key.starts_with("xmlns") {
            let value = attribute
                .normalized_value(XmlVersion::Implicit1_0)
                .map_err(|error| error.to_string())?;
            return Ok(Some(value.into_owned()));
        }
    }
    Ok(None)
}

const MAX_RELATIONSHIPS: usize = 16_384;

#[derive(Debug, Clone)]
struct Relationship {
    id: String,
    kind: String,
    target: String,
    external: bool,
}

/// Parses an OPC relationships part including external hyperlink targets.
fn relationships_full(xml: &str) -> std::result::Result<Vec<Relationship>, String> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);
    let mut rels = Vec::new();
    loop {
        match reader.read_event() {
            Ok(Event::Start(event)) | Ok(Event::Empty(event)) => {
                if event.local_name().as_ref() != "Relationship" {
                    continue;
                }
                if rels.len() >= MAX_RELATIONSHIPS {
                    break;
                }
                let mut id = String::new();
                let mut kind = String::new();
                let mut target = String::new();
                let mut external = false;
                for attribute in event.attributes().with_checks(false) {
                    let attribute = attribute.map_err(|error| error.to_string())?;
                    let value = attribute
                        .normalized_value(XmlVersion::Implicit1_0)
                        .map_err(|error| error.to_string())?
                        .into_owned();
                    match attribute.key.as_ref() {
                        "Id" => id = value,
                        "Type" => kind = value,
                        "Target" => target = value,
                        "TargetMode" => external = value.eq_ignore_ascii_case("External"),
                        _ => {}
                    }
                }
                if !id.is_empty() && !target.is_empty() {
                    rels.push(Relationship {
                        id,
                        kind,
                        target,
                        external,
                    });
                }
            }
            Ok(Event::Eof) => break,
            Ok(_) => {}
            Err(error) => return Err(error.to_string()),
        }
    }
    Ok(rels)
}

/// Parses an OPC relationships part into `(id, type, target)` tuples, keeping
/// the historical internal-only behavior.
fn relationships(xml: &str) -> std::result::Result<Vec<(String, String, String)>, String> {
    Ok(relationships_full(xml)?
        .into_iter()
        .filter(|relationship| !relationship.external)
        .map(|relationship| (relationship.id, relationship.kind, relationship.target))
        .collect())
}

#[derive(Debug, Default)]
struct SlideRelations {
    targets: BTreeMap<String, String>,
    notes: Option<String>,
    layout: Option<String>,
}

fn part_directory(part: &str) -> &str {
    part.rsplit_once('/').map(|(dir, _)| dir).unwrap_or("")
}

fn part_rels_name(part: &str) -> String {
    let file = part.rsplit('/').next().unwrap_or(part);
    match part.rsplit_once('/') {
        Some((dir, _)) => format!("{dir}/_rels/{file}.rels"),
        None => format!("_rels/{part}.rels"),
    }
}

/// Resolves a slide's relationship targets, notes part and layout part from
/// the slide's own location in the package rather than assuming `ppt/slides`.
fn slide_relations(
    package: &Package<'_>,
    slide: &str,
) -> std::result::Result<SlideRelations, String> {
    let rels_name = part_rels_name(slide);
    let rels_xml = match package.read_text(&rels_name) {
        Ok(xml) => Some(xml),
        Err(error) if is_budget_error(&error) => return Err(error),
        Err(_) => None,
    };
    let base = part_directory(slide);
    let mut relations = SlideRelations::default();
    if let Some(xml) = rels_xml {
        for (id, kind, target) in relationships(&xml)? {
            if kind.ends_with("/notesSlide") && relations.notes.is_none() {
                let resolved = resolve_part_path(base, &target);
                if package.contains(&resolved) {
                    relations.notes = Some(resolved);
                }
            } else if kind.ends_with("/slideLayout") && relations.layout.is_none() {
                let resolved = resolve_part_path(base, &target);
                if package.contains(&resolved) {
                    relations.layout = Some(resolved);
                }
            }
            relations.targets.insert(id, target);
        }
    }

    // Minimal decks and hand-built fixtures often omit relationships; keep
    // the old numeric mapping as a fallback.
    if relations.notes.is_none() {
        let number = slide
            .strip_prefix("ppt/slides/slide")
            .and_then(|rest| rest.strip_suffix(".xml"));
        if let Some(number) = number {
            let fallback = format!("ppt/notesSlides/notesSlide{number}.xml");
            if package.contains(&fallback) {
                relations.notes = Some(fallback);
            }
        }
    }
    Ok(relations)
}

fn slide_notes_part(
    package: &Package<'_>,
    slide: &str,
) -> std::result::Result<Option<String>, String> {
    Ok(slide_relations(package, slide)?.notes)
}

fn is_budget_error(error: &str) -> bool {
    error.contains("expanded-bytes budget exhausted")
}

fn resolve_part_path(base: &str, target: &str) -> String {
    let absolute = target.starts_with('/');
    let mut parts: Vec<&str> = if absolute {
        Vec::new()
    } else {
        base.split('/').filter(|part| !part.is_empty()).collect()
    };
    for part in target.trim_start_matches('/').split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    parts.join("/")
}

#[derive(Debug, Default, Clone)]
struct PdfPageGeometry {
    crop_box: Option<String>,
    rotation: Option<String>,
    size: Option<String>,
}

impl PdfPageGeometry {
    fn get(&self, key: &str) -> Option<&str> {
        match key {
            "crop-box" => self.crop_box.as_deref(),
            "rotation" => self.rotation.as_deref(),
            "size" => self.size.as_deref(),
            _ => None,
        }
    }
}

struct PdfParsed {
    pages: Vec<String>,
    blocks: Vec<ParsedBlock>,
    metadata: BTreeMap<String, String>,
    page_geometry: Vec<PdfPageGeometry>,
}

pub fn compare_pdf_documents(
    left: &[u8],
    right: &[u8],
) -> std::result::Result<DocumentDiff, String> {
    // Parse both sides concurrently, but keep one Document per side. The old
    // implementation loaded each PDF three times (text, blocks and metadata).
    let (left_parsed, right_parsed) =
        crate::parallel::join(|| parse_pdf(left), || parse_pdf(right));
    let left_parsed = left_parsed?;
    let right_parsed = right_parsed?;
    // Positioned blocks decode content strings as UTF-8/UTF-16. Ordinary PDF
    // text is often a font byte string (WinAnsi/PDFDocEncoding), so invalid
    // bytes become U+FFFD and distinct characters can collapse into the same
    // block text. Fall back to the font-decoded page text only when the block
    // text falsely matches while the page text differs; otherwise keep the
    // positioned blocks and their layout information.
    let left_blocks_text: String = left_parsed
        .blocks
        .iter()
        .map(|block| block.text.as_str())
        .collect();
    let right_blocks_text: String = right_parsed
        .blocks
        .iter()
        .map(|block| block.text.as_str())
        .collect();
    let use_page_text = !left_parsed.blocks.is_empty()
        && !right_parsed.blocks.is_empty()
        && left_blocks_text == right_blocks_text
        && normalize_text(left_parsed.pages.concat())
            != normalize_text(right_parsed.pages.concat());
    let left_blocks = if use_page_text || left_parsed.blocks.is_empty() {
        pages_to_blocks(&left_parsed.pages)
    } else {
        left_parsed.blocks
    };
    let right_blocks = if use_page_text || right_parsed.blocks.is_empty() {
        pages_to_blocks(&right_parsed.pages)
    } else {
        right_parsed.blocks
    };
    let mut diff = compare_page_blocks(
        "pdf",
        &left_parsed.pages,
        &right_parsed.pages,
        left_blocks,
        right_blocks,
    )?;
    diff.metadata.extend(compare_pdf_file_metadata(
        &left_parsed.metadata,
        &right_parsed.metadata,
    ));
    diff.metadata.extend(compare_pdf_page_geometry(
        &left_parsed.pages,
        &right_parsed.pages,
        &left_parsed.page_geometry,
        &right_parsed.page_geometry,
    ));
    Ok(diff)
}

fn compare_pdf_page_geometry(
    left_pages: &[String],
    right_pages: &[String],
    left_geometry: &[PdfPageGeometry],
    right_geometry: &[PdfPageGeometry],
) -> Vec<FieldChange> {
    const GEOMETRY_KEYS: [&str; 3] = ["crop-box", "rotation", "size"];
    let (left_match, right_match, _) = align_keys(left_pages, right_pages);
    let mut changes = Vec::new();
    for (left_index, matched) in left_match.iter().enumerate() {
        match matched {
            Some(right_index) => {
                let left_page = left_geometry.get(left_index);
                let right_page = right_geometry.get(*right_index);
                for key in GEOMETRY_KEYS {
                    let left_value = left_page.and_then(|page| page.get(key));
                    let right_value = right_page.and_then(|page| page.get(key));
                    if left_value != right_value {
                        changes.push(FieldChange {
                            path: format!("metadata/page[{}]/{key}", right_index + 1),
                            left: left_value.map(str::to_owned),
                            right: right_value.map(str::to_owned),
                        });
                    }
                }
            }
            None => {
                if let Some(page) = left_geometry.get(left_index) {
                    for key in GEOMETRY_KEYS {
                        if let Some(value) = page.get(key) {
                            changes.push(FieldChange {
                                path: format!("metadata/page[{}]/{key}", left_index + 1),
                                left: Some(value.to_string()),
                                right: None,
                            });
                        }
                    }
                }
            }
        }
    }
    for (right_index, matched) in right_match.iter().enumerate() {
        if matched.is_some() {
            continue;
        }
        if let Some(page) = right_geometry.get(right_index) {
            for key in GEOMETRY_KEYS {
                if let Some(value) = page.get(key) {
                    changes.push(FieldChange {
                        path: format!("metadata/page[{}]/{key}", right_index + 1),
                        left: None,
                        right: Some(value.to_string()),
                    });
                }
            }
        }
    }
    changes.sort_by(|left, right| left.path.cmp(&right.path));
    changes
}

const PDF_MAX_FORM_DEPTH: usize = 8;
const PDF_MAX_PAGE_OPERATIONS: usize = 2_000_000;
const PDF_MAX_PAGES: usize = 10_000;
const PDF_MAX_OPERAND_DEPTH: usize = 32;
const PDF_MAX_XMP_BYTES: usize = 512 * 1024;
const PDF_MAX_XMP_FIELDS: usize = 512;
const PDF_MAX_XMP_DEPTH: usize = 64;
const PDF_MAX_METADATA_VALUE_CHARS: usize = 4096;
const PDF_MAX_DESCRIPTOR_CHARS: usize = 2048;
const PDF_MAX_FONTS: usize = 1024;
const PDF_MAX_FONT_XOBJECTS: usize = 4096;

#[derive(Clone, Copy, Debug)]
struct PdfMatrix {
    a: f32,
    b: f32,
    c: f32,
    d: f32,
    e: f32,
    f: f32,
}

impl PdfMatrix {
    const IDENTITY: Self = Self {
        a: 1.0,
        b: 0.0,
        c: 0.0,
        d: 1.0,
        e: 0.0,
        f: 0.0,
    };

    fn translation(x: f32, y: f32) -> Self {
        Self {
            a: 1.0,
            b: 0.0,
            c: 0.0,
            d: 1.0,
            e: x,
            f: y,
        }
    }

    /// Concatenates two PDF matrices in row-vector order (`self` first, then
    /// `other`).
    fn concat(self, other: Self) -> Self {
        Self {
            a: self.a * other.a + self.b * other.c,
            b: self.a * other.b + self.b * other.d,
            c: self.c * other.a + self.d * other.c,
            d: self.c * other.b + self.d * other.d,
            e: self.e * other.a + self.f * other.c + other.e,
            f: self.e * other.b + self.f * other.d + other.f,
        }
    }
}

#[derive(Clone, Debug)]
struct PdfTextState {
    ctm: PdfMatrix,
    tm: PdfMatrix,
    tlm: PdfMatrix,
    leading: f32,
    font_name: Option<Vec<u8>>,
}

impl Default for PdfTextState {
    fn default() -> Self {
        Self {
            ctm: PdfMatrix::IDENTITY,
            tm: PdfMatrix::IDENTITY,
            tlm: PdfMatrix::IDENTITY,
            leading: 0.0,
            font_name: None,
        }
    }
}

#[derive(Debug)]
struct PdfCodeSpace {
    low: Vec<u8>,
    high: Vec<u8>,
}

#[derive(Debug)]
struct PdfCodeRange {
    len: u8,
    low: u32,
    high: u32,
    target: PdfCodeRangeTarget,
}

#[derive(Debug)]
enum PdfCodeRangeTarget {
    Increment(Vec<u16>),
    Values(Vec<Vec<u16>>),
}

#[derive(Debug)]
struct PdfToUnicode {
    codespaces: Vec<PdfCodeSpace>,
    chars: BTreeMap<(u8, u32), String>,
    ranges: Vec<PdfCodeRange>,
    lengths: Vec<u8>,
}

impl PdfToUnicode {
    fn parse(content: &[u8]) -> Option<Self> {
        let tokens = pdf_cmap_tokens(content);
        let mut map = Self {
            codespaces: Vec::new(),
            chars: BTreeMap::new(),
            ranges: Vec::new(),
            lengths: Vec::new(),
        };
        let mut index = 0usize;
        while index < tokens.len() {
            match &tokens[index] {
                PdfCMapToken::Word(word) if word == "begincodespacerange" => {
                    index += 1;
                    while index < tokens.len() {
                        if matches!(&tokens[index], PdfCMapToken::Word(word) if word == "endcodespacerange")
                        {
                            index += 1;
                            break;
                        }
                        let (Some(PdfCMapToken::Hex(low)), Some(PdfCMapToken::Hex(high))) =
                            (tokens.get(index), tokens.get(index + 1))
                        else {
                            index += 1;
                            continue;
                        };
                        if low.len() == high.len() && !low.is_empty() && low.len() <= 4 {
                            map.codespaces.push(PdfCodeSpace {
                                low: low.clone(),
                                high: high.clone(),
                            });
                        }
                        index += 2;
                    }
                }
                PdfCMapToken::Word(word) if word == "beginbfchar" => {
                    index += 1;
                    while index < tokens.len() {
                        if matches!(&tokens[index], PdfCMapToken::Word(word) if word == "endbfchar")
                        {
                            index += 1;
                            break;
                        }
                        let (Some(PdfCMapToken::Hex(source)), Some(PdfCMapToken::Hex(destination))) =
                            (tokens.get(index), tokens.get(index + 1))
                        else {
                            index += 1;
                            continue;
                        };
                        if !source.is_empty() && source.len() <= 4 && !destination.is_empty() {
                            let len = source.len() as u8;
                            map.chars.insert(
                                (len, pdf_bytes_code(source)),
                                pdf_utf16be_string(destination),
                            );
                            map.lengths.push(len);
                        }
                        index += 2;
                    }
                }
                PdfCMapToken::Word(word) if word == "beginbfrange" => {
                    index += 1;
                    while index < tokens.len() {
                        if matches!(&tokens[index], PdfCMapToken::Word(word) if word == "endbfrange")
                        {
                            index += 1;
                            break;
                        }
                        let (Some(PdfCMapToken::Hex(low)), Some(PdfCMapToken::Hex(high))) =
                            (tokens.get(index), tokens.get(index + 1))
                        else {
                            index += 1;
                            continue;
                        };
                        if low.is_empty() || low.len() > 4 || low.len() != high.len() {
                            index += 1;
                            continue;
                        }
                        let low_code = pdf_bytes_code(low);
                        let high_code = pdf_bytes_code(high);
                        let len = low.len() as u8;
                        index += 2;
                        match tokens.get(index) {
                            Some(PdfCMapToken::Hex(destination)) => {
                                let units = pdf_utf16be_units(destination);
                                if !units.is_empty() && high_code >= low_code {
                                    map.ranges.push(PdfCodeRange {
                                        len,
                                        low: low_code,
                                        high: high_code,
                                        target: PdfCodeRangeTarget::Increment(units),
                                    });
                                    map.lengths.push(len);
                                }
                                index += 1;
                            }
                            Some(PdfCMapToken::ArrayStart) => {
                                index += 1;
                                let mut values = Vec::new();
                                while index < tokens.len() {
                                    match &tokens[index] {
                                        PdfCMapToken::ArrayEnd => {
                                            index += 1;
                                            break;
                                        }
                                        PdfCMapToken::Hex(destination) => {
                                            values.push(pdf_utf16be_units(destination));
                                            index += 1;
                                        }
                                        _ => index += 1,
                                    }
                                }
                                if !values.is_empty() && high_code >= low_code {
                                    map.ranges.push(PdfCodeRange {
                                        len,
                                        low: low_code,
                                        high: high_code,
                                        target: PdfCodeRangeTarget::Values(values),
                                    });
                                    map.lengths.push(len);
                                }
                            }
                            _ => index += 1,
                        }
                    }
                }
                _ => index += 1,
            }
        }
        if map.chars.is_empty() && map.ranges.is_empty() {
            return None;
        }
        if map.lengths.is_empty() {
            map.lengths = map
                .codespaces
                .iter()
                .filter_map(|space| u8::try_from(space.low.len()).ok())
                .collect();
        }
        map.lengths.sort_unstable();
        map.lengths.dedup();
        (!map.lengths.is_empty()).then_some(map)
    }

    fn decode_into(&self, bytes: &[u8], fallback: Option<&PdfFontDecoder<'_>>, out: &mut String) {
        let mut index = 0usize;
        while index < bytes.len() {
            let remaining = &bytes[index..];
            let mut matched: Option<(u8, u32)> = None;
            for &len in &self.lengths {
                let len = len as usize;
                if len == 0 || remaining.len() < len {
                    continue;
                }
                let code_bytes = &remaining[..len];
                if self.codespaces.is_empty() {
                    let code = pdf_bytes_code(code_bytes);
                    if self.lookup(len as u8, code).is_some() {
                        matched = Some((len as u8, code));
                        break;
                    }
                } else if self.codespace_matches(code_bytes) {
                    matched = Some((len as u8, pdf_bytes_code(code_bytes)));
                    break;
                }
            }
            if let Some((len, code)) = matched {
                if let Some(text) = self.lookup(len, code) {
                    out.push_str(&text);
                } else if len == 1
                    && let Some(fallback) = fallback
                {
                    fallback.decode_into(&remaining[..1], out);
                } else {
                    out.push('\u{FFFD}');
                }
                index += len as usize;
            } else {
                if let Some(fallback) = fallback {
                    fallback.decode_into(&remaining[..1], out);
                } else {
                    out.push('\u{FFFD}');
                }
                index += 1;
            }
        }
    }

    fn codespace_matches(&self, bytes: &[u8]) -> bool {
        self.codespaces.iter().any(|space| {
            space.low.len() == bytes.len()
                && space
                    .low
                    .iter()
                    .zip(bytes)
                    .zip(&space.high)
                    .all(|((low, byte), high)| low <= byte && byte <= high)
        })
    }

    fn lookup(&self, len: u8, code: u32) -> Option<String> {
        if let Some(value) = self.chars.get(&(len, code)) {
            return Some(value.clone());
        }
        for range in &self.ranges {
            if range.len == len && code >= range.low && code <= range.high {
                let offset = code - range.low;
                return Some(match &range.target {
                    PdfCodeRangeTarget::Increment(units) => {
                        let mut units = units.clone();
                        if let Some(last) = units.last_mut() {
                            *last = last.wrapping_add(offset as u16);
                        }
                        pdf_units_to_string(&units)
                    }
                    PdfCodeRangeTarget::Values(values) => values
                        .get(offset as usize)
                        .map(|units| pdf_units_to_string(units))
                        .unwrap_or_else(|| "\u{FFFD}".to_string()),
                });
            }
        }
        None
    }
}

#[derive(Debug)]
enum PdfCMapToken {
    Hex(Vec<u8>),
    ArrayStart,
    ArrayEnd,
    Word(String),
}

fn pdf_cmap_tokens(data: &[u8]) -> Vec<PdfCMapToken> {
    let mut tokens = Vec::new();
    let mut index = 0usize;
    while index < data.len() {
        let byte = data[index];
        if byte.is_ascii_whitespace() || byte == 0 {
            index += 1;
            continue;
        }
        if byte == b'%' {
            while index < data.len() && !matches!(data[index], b'\n' | b'\r') {
                index += 1;
            }
            continue;
        }
        match byte {
            b'<' => {
                if data.get(index + 1) == Some(&b'<') {
                    index += 2;
                    continue;
                }
                index += 1;
                let mut bytes = Vec::new();
                let mut high_nibble: Option<u8> = None;
                while index < data.len() && data[index] != b'>' {
                    let current = data[index];
                    index += 1;
                    if current.is_ascii_whitespace() {
                        continue;
                    }
                    if let Some(value) = pdf_hex_nibble(current) {
                        if let Some(high) = high_nibble.take() {
                            bytes.push((high << 4) | value);
                        } else {
                            high_nibble = Some(value);
                        }
                    }
                }
                if index < data.len() && data[index] == b'>' {
                    index += 1;
                }
                if let Some(high) = high_nibble {
                    bytes.push(high << 4);
                }
                tokens.push(PdfCMapToken::Hex(bytes));
            }
            b'>' => {
                index += if data.get(index + 1) == Some(&b'>') {
                    2
                } else {
                    1
                };
            }
            b'[' => {
                tokens.push(PdfCMapToken::ArrayStart);
                index += 1;
            }
            b']' => {
                tokens.push(PdfCMapToken::ArrayEnd);
                index += 1;
            }
            b'(' => {
                index += 1;
                let mut depth = 0usize;
                while index < data.len() {
                    match data[index] {
                        b'\\' => index += 2,
                        b'(' => {
                            depth += 1;
                            index += 1;
                        }
                        b')' => {
                            if depth == 0 {
                                index += 1;
                                break;
                            }
                            depth -= 1;
                            index += 1;
                        }
                        _ => index += 1,
                    }
                }
            }
            _ => {
                let start = index;
                while index < data.len() {
                    let current = data[index];
                    if current.is_ascii_whitespace()
                        || matches!(
                            current,
                            b'<' | b'>' | b'[' | b']' | b'(' | b')' | b'%' | b'/' | b'{' | b'}'
                        )
                    {
                        break;
                    }
                    index += 1;
                }
                if index == start {
                    index += 1;
                } else {
                    tokens.push(PdfCMapToken::Word(
                        String::from_utf8_lossy(&data[start..index]).into_owned(),
                    ));
                }
            }
        }
    }
    tokens
}

fn pdf_hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn pdf_bytes_code(bytes: &[u8]) -> u32 {
    bytes
        .iter()
        .fold(0u32, |code, byte| (code << 8) | u32::from(*byte))
}

fn pdf_utf16be_units(bytes: &[u8]) -> Vec<u16> {
    bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_be_bytes(*pair))
        .collect()
}

fn pdf_units_to_string(units: &[u16]) -> String {
    String::from_utf16_lossy(units)
}

fn pdf_utf16be_string(bytes: &[u8]) -> String {
    pdf_units_to_string(&pdf_utf16be_units(bytes))
}

enum PdfFontDecoder<'a> {
    ToUnicode {
        cmap: PdfToUnicode,
        fallback: Option<Box<PdfFontDecoder<'a>>>,
    },
    Lopdf(lopdf::Encoding<'a>),
    Windows1252,
    MacRoman,
    Utf16Be,
}

impl PdfFontDecoder<'_> {
    fn decode_into(&self, bytes: &[u8], out: &mut String) {
        if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
            out.push_str(encoding_rs::UTF_16BE.decode(rest).0.as_ref());
            return;
        }
        if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
            out.push_str(encoding_rs::UTF_16LE.decode(rest).0.as_ref());
            return;
        }
        match self {
            Self::ToUnicode { cmap, fallback } => cmap.decode_into(bytes, fallback.as_deref(), out),
            Self::Lopdf(encoding) => {
                if encoding.write_to_string(bytes, out).is_err() {
                    out.push_str(encoding_rs::WINDOWS_1252.decode(bytes).0.as_ref());
                }
            }
            Self::Windows1252 => out.push_str(encoding_rs::WINDOWS_1252.decode(bytes).0.as_ref()),
            Self::MacRoman => out.push_str(encoding_rs::MACINTOSH.decode(bytes).0.as_ref()),
            Self::Utf16Be => out.push_str(&pdf_utf16be_string(bytes)),
        }
    }
}

fn pdf_font_decoder<'a>(
    document: &'a lopdf::Document,
    font: &'a lopdf::Dictionary,
) -> PdfFontDecoder<'a> {
    let is_type0 = font
        .get(b"Subtype")
        .ok()
        .and_then(|object| object.as_name().ok())
        .is_some_and(|name| name == b"Type0");
    let fallback = if is_type0 {
        Some(PdfFontDecoder::Utf16Be)
    } else {
        pdf_base_font_decoder(document, font)
    };
    if let Ok(to_unicode) = font.get_deref(b"ToUnicode", document)
        && let Ok(stream) = to_unicode.as_stream()
        && let Ok(content) =
            stream.get_plain_content_with_limit(lopdf::DEFAULT_MAX_DECOMPRESSED_SIZE)
        && let Some(cmap) = PdfToUnicode::parse(&content)
    {
        return PdfFontDecoder::ToUnicode {
            cmap,
            fallback: fallback.map(Box::new),
        };
    }
    fallback.unwrap_or(PdfFontDecoder::Windows1252)
}

fn pdf_base_font_decoder<'a>(
    document: &'a lopdf::Document,
    font: &'a lopdf::Dictionary,
) -> Option<PdfFontDecoder<'a>> {
    if let Ok(encoding) =
        font.get_font_encoding_with_limit(document, lopdf::DEFAULT_MAX_DECOMPRESSED_SIZE)
    {
        return Some(PdfFontDecoder::Lopdf(encoding));
    }
    if let Ok(encoding) = font.get_deref(b"Encoding", document)
        && let Ok(name) = encoding.as_name()
    {
        return Some(match name {
            b"MacRomanEncoding" => PdfFontDecoder::MacRoman,
            b"Identity-H" | b"Identity-V" => PdfFontDecoder::Utf16Be,
            _ => PdfFontDecoder::Windows1252,
        });
    }
    Some(PdfFontDecoder::Windows1252)
}

fn decode_pdf_text_operands(
    text: &mut String,
    decoder: &PdfFontDecoder<'_>,
    operands: &[lopdf::Object],
    depth: usize,
) {
    if depth > PDF_MAX_OPERAND_DEPTH {
        return;
    }
    for operand in operands {
        match operand {
            lopdf::Object::String(bytes, _) => decoder.decode_into(bytes, text),
            lopdf::Object::Array(values) => {
                decode_pdf_text_operands(text, decoder, values, depth + 1);
                text.push(' ');
            }
            lopdf::Object::Integer(value) if *value < -100 => text.push(' '),
            lopdf::Object::Real(value) if *value < -100.0 => text.push(' '),
            _ => {}
        }
    }
}

fn pdf_resolve_dict<'a>(
    document: &'a lopdf::Document,
    object: &'a lopdf::Object,
) -> Option<&'a lopdf::Dictionary> {
    document
        .dereference(object)
        .ok()
        .and_then(|(_, object)| object.as_dict().ok())
}

fn pdf_resolve_array<'a>(
    document: &'a lopdf::Document,
    object: &'a lopdf::Object,
) -> Option<&'a Vec<lopdf::Object>> {
    document
        .dereference(object)
        .ok()
        .and_then(|(_, object)| object.as_array().ok())
}

fn page_resource_dicts(
    document: &lopdf::Document,
    page_id: lopdf::ObjectId,
) -> Vec<&lopdf::Dictionary> {
    let Ok((inline, ids)) = document.get_page_resources(page_id) else {
        return Vec::new();
    };
    let mut resources = Vec::new();
    if let Some(dictionary) = inline {
        resources.push(dictionary);
    }
    for id in ids {
        if let Ok(dictionary) = document.get_dictionary(id) {
            resources.push(dictionary);
        }
    }
    resources
}

fn fonts_from_resources<'a>(
    document: &'a lopdf::Document,
    resources: &[&'a lopdf::Dictionary],
) -> BTreeMap<&'a [u8], PdfFontDecoder<'a>> {
    let mut decoders = BTreeMap::new();
    for resource in resources {
        let Ok(font_entry) = resource.get(b"Font") else {
            continue;
        };
        let Some(fonts) = pdf_resolve_dict(document, font_entry) else {
            continue;
        };
        for (name, value) in fonts.iter() {
            if decoders.contains_key(name.as_slice()) {
                continue;
            }
            let Some(font) = pdf_resolve_dict(document, value) else {
                continue;
            };
            decoders.insert(name.as_slice(), pdf_font_decoder(document, font));
        }
    }
    decoders
}

fn xobjects_from_resources<'a>(
    document: &'a lopdf::Document,
    resources: &[&'a lopdf::Dictionary],
) -> BTreeMap<&'a [u8], lopdf::ObjectId> {
    let mut xobjects = BTreeMap::new();
    for resource in resources {
        let Ok(xobject_entry) = resource.get(b"XObject") else {
            continue;
        };
        let Some(dictionary) = pdf_resolve_dict(document, xobject_entry) else {
            continue;
        };
        for (name, value) in dictionary.iter() {
            if xobjects.contains_key(name.as_slice()) {
                continue;
            }
            if let Ok((Some(id), _)) = document.dereference(value) {
                xobjects.insert(name.as_slice(), id);
            }
        }
    }
    xobjects
}

fn pdf_matrix_from_values(values: &[f32]) -> Option<PdfMatrix> {
    if values.len() < 6 {
        return None;
    }
    Some(PdfMatrix {
        a: values[0],
        b: values[1],
        c: values[2],
        d: values[3],
        e: values[4],
        f: values[5],
    })
}

fn pdf_block_position(state: &PdfTextState) -> String {
    let render = state.tm.concat(state.ctm);
    let mut position = format!("x={:.1},y={:.1}", render.e, render.f);
    let mut rotation = render.b.atan2(render.a).to_degrees();
    if rotation < 0.0 {
        rotation += 360.0;
    }
    if rotation >= 359.95 {
        rotation = 0.0;
    }
    if rotation.abs() >= 0.05 {
        position.push_str(&format!(",rotate={rotation:.1}"));
    }
    let scale_x = (render.a * render.a + render.b * render.b).sqrt();
    let scale_y = (render.c * render.c + render.d * render.d).sqrt();
    if (scale_x - 1.0).abs() > 0.005 || (scale_y - 1.0).abs() > 0.005 {
        position.push_str(&format!(",scale={scale_x:.2}x{scale_y:.2}"));
    }
    position
}

struct PdfPageExtraction {
    text: String,
    blocks: Vec<ParsedBlock>,
}

struct PdfPageWalker<'a> {
    document: &'a lopdf::Document,
    page_number: u32,
    blocks: Vec<ParsedBlock>,
    block_index: usize,
    text: String,
    form_stack: Vec<lopdf::ObjectId>,
    operations_left: usize,
}

impl<'a> PdfPageWalker<'a> {
    fn extract(
        document: &'a lopdf::Document,
        page_number: u32,
        page_id: lopdf::ObjectId,
    ) -> PdfPageExtraction {
        let resources = page_resource_dicts(document, page_id);
        let fonts = fonts_from_resources(document, &resources);
        let mut walker = Self {
            document,
            page_number,
            blocks: Vec::new(),
            block_index: 0,
            text: String::new(),
            form_stack: Vec::new(),
            operations_left: PDF_MAX_PAGE_OPERATIONS,
        };
        if let Ok(content_data) =
            document.get_page_content_with_limit(page_id, lopdf::DEFAULT_MAX_DECOMPRESSED_SIZE)
        {
            walker.process_content(
                &content_data,
                &resources,
                &fonts,
                PdfTextState::default(),
                0,
            );
        }
        PdfPageExtraction {
            text: walker.text,
            blocks: walker.blocks,
        }
    }

    fn process_content(
        &mut self,
        content_data: &[u8],
        resources: &[&'a lopdf::Dictionary],
        fonts: &BTreeMap<&'a [u8], PdfFontDecoder<'a>>,
        mut state: PdfTextState,
        depth: usize,
    ) {
        let Ok(content) = lopdf::content::Content::decode(content_data) else {
            return;
        };
        let xobjects = xobjects_from_resources(self.document, resources);
        let default_decoder = PdfFontDecoder::Windows1252;
        let mut graphics_stack: Vec<PdfTextState> = Vec::new();
        for operation in &content.operations {
            if self.operations_left == 0 {
                break;
            }
            self.operations_left -= 1;
            match operation.operator.as_str() {
                "q" => graphics_stack.push(state.clone()),
                "Q" => {
                    if let Some(saved) = graphics_stack.pop() {
                        state = saved;
                    }
                }
                "cm" => {
                    if let Some(values) = operation_f32_prefix::<6>(&operation.operands)
                        && let Some(matrix) = pdf_matrix_from_values(&values)
                    {
                        state.ctm = matrix.concat(state.ctm);
                    }
                }
                "BT" => {
                    state.tm = PdfMatrix::IDENTITY;
                    state.tlm = PdfMatrix::IDENTITY;
                }
                "Tf" => {
                    if let Some(name) = operation
                        .operands
                        .first()
                        .and_then(|operand| operand.as_name().ok())
                    {
                        state.font_name = Some(name.to_vec());
                    }
                }
                "TL" => {
                    if let Some(value) = operation
                        .operands
                        .first()
                        .and_then(|operand| operand.as_float().ok())
                    {
                        state.leading = value;
                    }
                }
                "Tm" => {
                    if let Some(values) = operation_f32_prefix::<6>(&operation.operands)
                        && let Some(matrix) = pdf_matrix_from_values(&values)
                    {
                        state.tm = matrix;
                        state.tlm = matrix;
                    }
                }
                "Td" | "TD" => {
                    if let Some(values) = operation_f32_prefix::<2>(&operation.operands) {
                        if operation.operator == "TD" {
                            state.leading = -values[1];
                        }
                        let translate = PdfMatrix::translation(values[0], values[1]);
                        state.tlm = translate.concat(state.tlm);
                        state.tm = state.tlm;
                    }
                }
                "T*" => {
                    let translate = PdfMatrix::translation(0.0, -state.leading);
                    state.tlm = translate.concat(state.tlm);
                    state.tm = state.tlm;
                    if !self.text.ends_with('\n') {
                        self.text.push('\n');
                    }
                }
                "Tj" | "TJ" => {
                    let decoder = state
                        .font_name
                        .as_ref()
                        .and_then(|name| fonts.get(name.as_slice()))
                        .unwrap_or(&default_decoder);
                    let mut shown = String::new();
                    decode_pdf_text_operands(&mut shown, decoder, &operation.operands, 0);
                    if !shown.is_empty() {
                        let position = pdf_block_position(&state);
                        self.text.push_str(&shown);
                        self.push_block(shown, position);
                    }
                }
                "'" => {
                    let translate = PdfMatrix::translation(0.0, -state.leading);
                    state.tlm = translate.concat(state.tlm);
                    state.tm = state.tlm;
                    if !self.text.ends_with('\n') {
                        self.text.push('\n');
                    }
                    let decoder = state
                        .font_name
                        .as_ref()
                        .and_then(|name| fonts.get(name.as_slice()))
                        .unwrap_or(&default_decoder);
                    let mut shown = String::new();
                    decode_pdf_text_operands(&mut shown, decoder, &operation.operands, 0);
                    if !shown.is_empty() {
                        let position = pdf_block_position(&state);
                        self.text.push_str(&shown);
                        self.push_block(shown, position);
                    }
                }
                "\"" => {
                    let translate = PdfMatrix::translation(0.0, -state.leading);
                    state.tlm = translate.concat(state.tlm);
                    state.tm = state.tlm;
                    if !self.text.ends_with('\n') {
                        self.text.push('\n');
                    }
                    if let Some(operand) = operation.operands.get(2) {
                        let decoder = state
                            .font_name
                            .as_ref()
                            .and_then(|name| fonts.get(name.as_slice()))
                            .unwrap_or(&default_decoder);
                        let mut shown = String::new();
                        decode_pdf_text_operands(
                            &mut shown,
                            decoder,
                            std::slice::from_ref(operand),
                            0,
                        );
                        if !shown.is_empty() {
                            let position = pdf_block_position(&state);
                            self.text.push_str(&shown);
                            self.push_block(shown, position);
                        }
                    }
                }
                "ET" => {
                    if !self.text.ends_with('\n') {
                        self.text.push('\n');
                    }
                }
                "Do" => {
                    if depth < PDF_MAX_FORM_DEPTH
                        && let Some(name) = operation
                            .operands
                            .first()
                            .and_then(|operand| operand.as_name().ok())
                        && let Some(id) = xobjects.get(name).copied()
                    {
                        self.process_form(id, resources, &state, depth + 1);
                    }
                }
                _ => {}
            }
        }
    }

    fn process_form(
        &mut self,
        id: lopdf::ObjectId,
        inherited_resources: &[&'a lopdf::Dictionary],
        state: &PdfTextState,
        depth: usize,
    ) {
        if depth > PDF_MAX_FORM_DEPTH || self.form_stack.contains(&id) {
            return;
        }
        let document = self.document;
        let Ok(stream_object) = document.get_object(id) else {
            return;
        };
        let Ok(stream) = stream_object.as_stream() else {
            return;
        };
        let is_form = stream
            .dict
            .get(b"Subtype")
            .ok()
            .and_then(|object| object.as_name().ok())
            .is_some_and(|name| name == b"Form");
        if !is_form {
            return;
        }
        let Ok(content_data) =
            stream.get_plain_content_with_limit(lopdf::DEFAULT_MAX_DECOMPRESSED_SIZE)
        else {
            return;
        };
        let resources: Vec<&'a lopdf::Dictionary> = stream
            .dict
            .get(b"Resources")
            .ok()
            .and_then(|object| pdf_resolve_dict(document, object))
            .map(|dictionary| vec![dictionary])
            .unwrap_or_else(|| inherited_resources.to_vec());
        let fonts = fonts_from_resources(document, &resources);
        let matrix = stream
            .dict
            .get(b"Matrix")
            .ok()
            .and_then(|object| pdf_resolve_array(document, object))
            .and_then(|array| {
                array
                    .iter()
                    .map(|value| value.as_float().ok())
                    .collect::<Option<Vec<f32>>>()
            })
            .and_then(|values| pdf_matrix_from_values(&values))
            .unwrap_or(PdfMatrix::IDENTITY);
        let mut form_state = state.clone();
        form_state.ctm = matrix.concat(form_state.ctm);
        form_state.tm = PdfMatrix::IDENTITY;
        form_state.tlm = PdfMatrix::IDENTITY;
        self.form_stack.push(id);
        self.process_content(&content_data, &resources, &fonts, form_state, depth);
        self.form_stack.pop();
    }

    fn push_block(&mut self, text: String, position: String) {
        if text.trim().is_empty() {
            return;
        }
        let needs_trim = text.trim().len() != text.len();
        let text = if needs_trim {
            text.trim().to_string()
        } else {
            text
        };
        self.block_index += 1;
        self.blocks.push(ParsedBlock {
            path: format!("page[{}]/block[{}]", self.page_number, self.block_index),
            kind: "text".to_string(),
            text,
            style: None,
            position: Some(position),
        });
    }
}

fn pdf_xmp_text(bytes: &[u8]) -> String {
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        return encoding_rs::UTF_16BE.decode(rest).0.into_owned();
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        return encoding_rs::UTF_16LE.decode(rest).0.into_owned();
    }
    String::from_utf8_lossy(bytes)
        .trim_start_matches('\u{feff}')
        .to_string()
}

fn append_xmp_value(
    values: &mut BTreeMap<String, String>,
    key: &str,
    value: &str,
    truncated: &mut bool,
) {
    let value = value.trim();
    if value.is_empty() || key.is_empty() {
        return;
    }
    if values.len() >= PDF_MAX_XMP_FIELDS && !values.contains_key(key) {
        *truncated = true;
        return;
    }
    let entry = values.entry(key.to_string()).or_default();
    if !entry.is_empty() && bounded_push_chars(entry, " | ", PDF_MAX_METADATA_VALUE_CHARS) {
        *truncated = true;
    }
    if bounded_push_chars(entry, value, PDF_MAX_METADATA_VALUE_CHARS) {
        *truncated = true;
    }
}

fn flush_xmp_pending(
    values: &mut BTreeMap<String, String>,
    pending: &mut Option<(String, String, usize)>,
    truncated: &mut bool,
) {
    let Some((key, text, _)) = pending.take() else {
        return;
    };
    let text = text.trim();
    if text.is_empty() || key.is_empty() {
        return;
    }
    if values.len() >= PDF_MAX_XMP_FIELDS && !values.contains_key(&key) {
        *truncated = true;
        return;
    }
    let entry = values.entry(key).or_default();
    if !entry.is_empty() && bounded_push_chars(entry, " | ", PDF_MAX_METADATA_VALUE_CHARS) {
        *truncated = true;
    }
    if bounded_push_chars(entry, text, PDF_MAX_METADATA_VALUE_CHARS) {
        *truncated = true;
    }
}

fn append_xmp_pending_text(
    stack: &[String],
    pending: &mut Option<(String, String, usize)>,
    values: &mut BTreeMap<String, String>,
    value: &str,
    truncated: &mut bool,
) {
    let Some((stack_index, key)) = stack
        .iter()
        .enumerate()
        .rev()
        .find(|(_, name)| !is_xmp_structural(name))
    else {
        return;
    };
    if pending
        .as_ref()
        .is_some_and(|(pending_key, _, _)| pending_key != key)
    {
        flush_xmp_pending(values, pending, truncated);
    }
    if pending.is_none() {
        *pending = Some((key.clone(), String::new(), stack_index + 1));
    }
    if let Some((_, buffer, _)) = pending.as_mut()
        && bounded_push_chars(buffer, value, PDF_MAX_METADATA_VALUE_CHARS)
    {
        *truncated = true;
    }
}

fn is_xmp_structural(key: &str) -> bool {
    matches!(
        key.to_ascii_lowercase().as_str(),
        "xmpmeta" | "rdf" | "description" | "alt" | "seq" | "bag" | "li" | "order" | "langalt"
    )
}

fn parse_pdf_xmp_xml(xml: &str) -> std::result::Result<(BTreeMap<String, String>, bool), String> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut stack: Vec<String> = Vec::new();
    let mut values: BTreeMap<String, String> = BTreeMap::new();
    let mut pending: Option<(String, String, usize)> = None;
    let mut truncated = false;
    let mut depth = 0usize;
    let mut skip_until: Option<usize> = None;

    loop {
        match reader.read_event() {
            Ok(Event::Start(event)) => {
                depth += 1;
                if skip_until.is_some() {
                    continue;
                }
                if depth > PDF_MAX_XMP_DEPTH {
                    truncated = true;
                    skip_until = Some(depth);
                    continue;
                }
                let local_name = event.local_name();
                let local = local_name.as_ref().to_string();
                if local.eq_ignore_ascii_case("Description") {
                    for attribute in event.attributes().with_checks(false) {
                        let attribute = attribute.map_err(|error| error.to_string())?;
                        let raw_key = attribute.key.as_ref().to_string();
                        if raw_key.starts_with("xmlns") || raw_key.starts_with("xml:") {
                            continue;
                        }
                        let key = attribute.key.local_name().as_ref().to_string();
                        if key.is_empty()
                            || key.eq_ignore_ascii_case("about")
                            || key.eq_ignore_ascii_case("parseType")
                            || key.eq_ignore_ascii_case("lang")
                            || key.eq_ignore_ascii_case("base")
                            || key.eq_ignore_ascii_case("space")
                        {
                            continue;
                        }
                        let value = attribute
                            .normalized_value(XmlVersion::Implicit1_0)
                            .map_err(|error| error.to_string())?;
                        append_xmp_value(&mut values, &key, &value, &mut truncated);
                    }
                }
                if stack.len() < PDF_MAX_XMP_DEPTH {
                    stack.push(local);
                } else {
                    truncated = true;
                }
            }
            Ok(Event::Empty(event)) => {
                if skip_until.is_some() {
                    continue;
                }
                let local_name = event.local_name();
                let local = local_name.as_ref().to_string();
                if local.eq_ignore_ascii_case("Description") {
                    for attribute in event.attributes().with_checks(false) {
                        let attribute = attribute.map_err(|error| error.to_string())?;
                        let raw_key = attribute.key.as_ref().to_string();
                        if raw_key.starts_with("xmlns") || raw_key.starts_with("xml:") {
                            continue;
                        }
                        let key = attribute.key.local_name().as_ref().to_string();
                        if key.is_empty()
                            || key.eq_ignore_ascii_case("about")
                            || key.eq_ignore_ascii_case("parseType")
                            || key.eq_ignore_ascii_case("lang")
                            || key.eq_ignore_ascii_case("base")
                            || key.eq_ignore_ascii_case("space")
                        {
                            continue;
                        }
                        let value = attribute
                            .normalized_value(XmlVersion::Implicit1_0)
                            .map_err(|error| error.to_string())?;
                        append_xmp_value(&mut values, &key, &value, &mut truncated);
                    }
                }
            }
            Ok(Event::Text(event)) => {
                if skip_until.is_none() {
                    let value = event.xml_content(XmlVersion::Implicit1_0);
                    append_xmp_pending_text(
                        &stack,
                        &mut pending,
                        &mut values,
                        &value,
                        &mut truncated,
                    );
                }
            }
            Ok(Event::CData(event)) => {
                if skip_until.is_none() {
                    append_xmp_pending_text(
                        &stack,
                        &mut pending,
                        &mut values,
                        event.as_ref(),
                        &mut truncated,
                    );
                }
            }
            Ok(Event::GeneralRef(event)) => {
                if skip_until.is_none() {
                    let value = ofd_reference_text(&event);
                    append_xmp_pending_text(
                        &stack,
                        &mut pending,
                        &mut values,
                        &value,
                        &mut truncated,
                    );
                }
            }
            Ok(Event::End(event)) => {
                if let Some(at) = skip_until {
                    if at == depth {
                        skip_until = None;
                    }
                    depth = depth.saturating_sub(1);
                    continue;
                }
                let local_name = event.local_name();
                let local = local_name.as_ref();
                if stack.len() >= depth {
                    stack.pop();
                }
                if local == "li"
                    || pending
                        .as_ref()
                        .is_some_and(|(_, _, key_depth)| stack.len() < *key_depth)
                {
                    flush_xmp_pending(&mut values, &mut pending, &mut truncated);
                }
                depth = depth.saturating_sub(1);
            }
            Ok(Event::Eof) => break,
            Ok(_) => {}
            Err(error) => return Err(error.to_string()),
        }
    }
    flush_xmp_pending(&mut values, &mut pending, &mut truncated);
    Ok((values, truncated))
}

fn pdf_xmp_metadata(
    document: &lopdf::Document,
) -> std::result::Result<BTreeMap<String, String>, String> {
    let Some(root) = document.trailer.get(b"Root").ok() else {
        return Ok(BTreeMap::new());
    };
    let Ok((_, root_object)) = document.dereference(root) else {
        return Ok(BTreeMap::new());
    };
    let Ok(catalog) = root_object.as_dict() else {
        return Ok(BTreeMap::new());
    };
    let Ok(metadata) = catalog.get(b"Metadata") else {
        return Ok(BTreeMap::new());
    };
    let Ok((_, metadata_object)) = document.dereference(metadata) else {
        return Ok(BTreeMap::new());
    };
    let Ok(stream) = metadata_object.as_stream() else {
        return Ok(BTreeMap::new());
    };
    let Ok(bytes) = stream.get_plain_content_with_limit(PDF_MAX_XMP_BYTES) else {
        return Ok(BTreeMap::new());
    };
    let text = pdf_xmp_text(&bytes);
    let (values, truncated) =
        parse_pdf_xmp_xml(&text).map_err(|error| format!("PDF XMP metadata: {error}"))?;
    let mut metadata = BTreeMap::new();
    for (key, value) in values {
        metadata.insert(format!("xmp/{key}"), value);
    }
    if truncated {
        metadata.insert("xmp/truncated".to_string(), "true".to_string());
    }
    Ok(metadata)
}

fn pdf_object_display(document: &lopdf::Document, object: &lopdf::Object) -> Option<String> {
    let (_, resolved) = document.dereference(object).ok()?;
    if let Ok(bytes) = resolved.as_str() {
        return Some(decode_pdf_string(bytes));
    }
    if let Ok(name) = resolved.as_name() {
        return Some(String::from_utf8_lossy(name).into_owned());
    }
    if let Ok(value) = resolved.as_i64() {
        return Some(value.to_string());
    }
    if let Ok(value) = resolved.as_float() {
        return Some(format_ppt_measure(value as f64));
    }
    None
}

fn pdf_dict_display(
    document: &lopdf::Document,
    dictionary: &lopdf::Dictionary,
    key: &[u8],
) -> Option<String> {
    let object = dictionary.get(key).ok()?;
    pdf_object_display(document, object)
}

fn pdf_dict_name(
    document: &lopdf::Document,
    dictionary: &lopdf::Dictionary,
    key: &[u8],
) -> Option<String> {
    let object = dictionary.get_deref(key, document).ok()?;
    let name = object.as_name().ok()?;
    Some(bounded_string(&String::from_utf8_lossy(name), 256))
}

fn pdf_font_encoding(document: &lopdf::Document, font: &lopdf::Dictionary) -> Option<String> {
    let object = font.get_deref(b"Encoding", document).ok()?;
    if let Ok(name) = object.as_name() {
        return Some(bounded_string(&String::from_utf8_lossy(name), 128));
    }
    if let Ok(dictionary) = object.as_dict() {
        if let Some(base) = pdf_dict_name(document, dictionary, b"BaseEncoding") {
            return Some(base);
        }
        return Some("custom".to_string());
    }
    None
}

fn pdf_font_descriptor<'a>(
    document: &'a lopdf::Document,
    font: &'a lopdf::Dictionary,
) -> Option<&'a lopdf::Dictionary> {
    let is_type0 = font
        .get(b"Subtype")
        .ok()
        .and_then(|object| object.as_name().ok())
        .is_some_and(|name| name == b"Type0");
    if is_type0
        && let Ok(descendants) = font.get_deref(b"DescendantFonts", document)
        && let Ok(array) = descendants.as_array()
        && let Some(first) = array.first()
        && let Some(descendant) = pdf_resolve_dict(document, first)
        && let Ok(descriptor) = descendant.get(b"FontDescriptor")
        && let Some(dictionary) = pdf_resolve_dict(document, descriptor)
    {
        return Some(dictionary);
    }
    font.get(b"FontDescriptor")
        .ok()
        .and_then(|object| pdf_resolve_dict(document, object))
}

struct PdfFontDescriptorInfo {
    summary: String,
    embedded: bool,
}

fn pdf_font_descriptor_info(
    document: &lopdf::Document,
    descriptor: &lopdf::Dictionary,
    font: &lopdf::Dictionary,
) -> PdfFontDescriptorInfo {
    let mut parts = Vec::new();
    for (key, label) in [
        (b"FontName".as_slice(), "name"),
        (b"FontFamily".as_slice(), "family"),
        (b"FontStretch".as_slice(), "stretch"),
        (b"FontWeight".as_slice(), "weight"),
        (b"Flags".as_slice(), "flags"),
        (b"ItalicAngle".as_slice(), "italic-angle"),
        (b"Ascent".as_slice(), "ascent"),
        (b"Descent".as_slice(), "descent"),
        (b"CapHeight".as_slice(), "cap-height"),
        (b"XHeight".as_slice(), "x-height"),
        (b"StemV".as_slice(), "stem-v"),
    ] {
        if let Some(value) = pdf_dict_display(document, descriptor, key) {
            parts.push(format!("{label}:{}", bounded_string(&value, 128)));
        }
    }
    let font_file = ["FontFile", "FontFile2", "FontFile3"]
        .into_iter()
        .find(|key| descriptor.get(key.as_bytes()).is_ok());
    if let Some(key) = font_file {
        parts.push(format!("embedded:{key}"));
    }
    let type3_embedded = font.get(b"CharProcs").is_ok();
    if type3_embedded {
        parts.push("embedded:CharProcs".to_string());
    }
    PdfFontDescriptorInfo {
        summary: bounded_string(&parts.join(";"), PDF_MAX_DESCRIPTOR_CHARS),
        embedded: font_file.is_some() || type3_embedded,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct PdfFontInfo {
    name: String,
    subtype: Option<String>,
    encoding: Option<String>,
    descriptor: Option<String>,
    embedded: bool,
    has_to_unicode: bool,
}

fn pdf_font_info(
    document: &lopdf::Document,
    font: &lopdf::Dictionary,
    resource_name: &str,
) -> PdfFontInfo {
    let descriptor = pdf_font_descriptor(document, font);
    let descriptor_info =
        descriptor.map(|descriptor| pdf_font_descriptor_info(document, descriptor, font));
    let name = pdf_dict_name(document, font, b"BaseFont")
        .or_else(|| {
            descriptor.and_then(|descriptor| pdf_dict_name(document, descriptor, b"FontName"))
        })
        .unwrap_or_else(|| resource_name.to_string());
    let embedded = descriptor_info.as_ref().is_some_and(|info| info.embedded)
        || font.get(b"CharProcs").is_ok();
    PdfFontInfo {
        name: bounded_string(&name, 256),
        subtype: pdf_dict_name(document, font, b"Subtype"),
        encoding: pdf_font_encoding(document, font),
        descriptor: descriptor_info
            .map(|info| info.summary)
            .filter(|summary| !summary.is_empty()),
        embedded,
        has_to_unicode: font.get(b"ToUnicode").is_ok(),
    }
}

#[allow(clippy::too_many_arguments)]
fn pdf_font_has_stable_name(document: &lopdf::Document, font: &lopdf::Dictionary) -> bool {
    let direct = font
        .get_deref(b"BaseFont", document)
        .ok()
        .and_then(|object| object.as_name().ok())
        .is_some();
    let descriptor_name = pdf_font_descriptor(document, font)
        .and_then(|descriptor| descriptor.get_deref(b"FontName", document).ok())
        .and_then(|object| object.as_name().ok())
        .is_some();
    direct || descriptor_name
}

#[allow(clippy::too_many_arguments)]
fn collect_pdf_fonts_from_resources<'a>(
    document: &'a lopdf::Document,
    resources: &[&'a lopdf::Dictionary],
    depth: usize,
    visited_fonts: &mut BTreeSet<lopdf::ObjectId>,
    visited_xobjects: &mut BTreeSet<lopdf::ObjectId>,
    fonts: &mut BTreeSet<PdfFontInfo>,
    font_count: &mut usize,
    truncated: &mut bool,
) {
    for resource in resources {
        if let Ok(font_entry) = resource.get(b"Font")
            && let Some(font_dictionary) = pdf_resolve_dict(document, font_entry)
        {
            for (name, value) in font_dictionary.iter() {
                let Some(font) = pdf_resolve_dict(document, value) else {
                    continue;
                };
                let stable_id = document
                    .dereference(value)
                    .ok()
                    .and_then(|(id, _)| id)
                    .filter(|_| pdf_font_has_stable_name(document, font));
                if let Some(id) = stable_id
                    && visited_fonts.contains(&id)
                {
                    continue;
                }
                if *font_count >= PDF_MAX_FONTS {
                    *truncated = true;
                    break;
                }
                *font_count += 1;
                if let Some(id) = stable_id {
                    visited_fonts.insert(id);
                }
                let resource_name = String::from_utf8_lossy(name);
                fonts.insert(pdf_font_info(document, font, &resource_name));
            }
        }
        if depth >= PDF_MAX_FORM_DEPTH {
            continue;
        }
        if let Ok(xobject_entry) = resource.get(b"XObject")
            && let Some(xobject_dictionary) = pdf_resolve_dict(document, xobject_entry)
        {
            for (_, value) in xobject_dictionary.iter() {
                if visited_xobjects.len() >= PDF_MAX_FONT_XOBJECTS {
                    *truncated = true;
                    break;
                }
                let Ok((Some(id), _)) = document.dereference(value) else {
                    continue;
                };
                if !visited_xobjects.insert(id) {
                    continue;
                }
                let Ok(stream_object) = document.get_object(id) else {
                    continue;
                };
                let Ok(stream) = stream_object.as_stream() else {
                    continue;
                };
                let is_form = stream
                    .dict
                    .get(b"Subtype")
                    .ok()
                    .and_then(|object| object.as_name().ok())
                    .is_some_and(|name| name == b"Form");
                if !is_form {
                    continue;
                }
                if let Ok(resources_entry) = stream.dict.get(b"Resources")
                    && let Some(form_resources) = pdf_resolve_dict(document, resources_entry)
                {
                    collect_pdf_fonts_from_resources(
                        document,
                        &[form_resources],
                        depth + 1,
                        visited_fonts,
                        visited_xobjects,
                        fonts,
                        font_count,
                        truncated,
                    );
                }
            }
        }
    }
}

fn pdf_font_metadata(
    document: &lopdf::Document,
    pages: &BTreeMap<u32, lopdf::ObjectId>,
) -> BTreeMap<String, String> {
    let mut fonts = BTreeSet::new();
    let mut visited_fonts = BTreeSet::new();
    let mut visited_xobjects = BTreeSet::new();
    let mut font_count = 0usize;
    let mut truncated = false;
    for page_id in pages.values() {
        let resources = page_resource_dicts(document, *page_id);
        collect_pdf_fonts_from_resources(
            document,
            &resources,
            0,
            &mut visited_fonts,
            &mut visited_xobjects,
            &mut fonts,
            &mut font_count,
            &mut truncated,
        );
    }
    let mut metadata = BTreeMap::new();
    for (index, font) in fonts.iter().enumerate() {
        let prefix = format!("font[{}]", index + 1);
        metadata.insert(format!("{prefix}/name"), font.name.clone());
        if let Some(subtype) = &font.subtype {
            metadata.insert(format!("{prefix}/subtype"), subtype.clone());
        }
        if let Some(encoding) = &font.encoding {
            metadata.insert(format!("{prefix}/encoding"), encoding.clone());
        }
        if let Some(descriptor) = &font.descriptor {
            metadata.insert(format!("{prefix}/descriptor"), descriptor.clone());
        }
        metadata.insert(format!("{prefix}/embedded"), font.embedded.to_string());
        metadata.insert(
            format!("{prefix}/to-unicode"),
            font.has_to_unicode.to_string(),
        );
    }
    if truncated {
        metadata.insert("font/truncated".to_string(), "true".to_string());
    }
    metadata
}

const PDF_MAX_PARALLEL_PAGE_EXTRACTIONS: usize = 4;

struct PdfPageExtractionPermit;

static PDF_PAGE_EXTRACTION_ACTIVE: OnceLock<(Mutex<usize>, Condvar)> = OnceLock::new();

fn pdf_page_extraction_slots() -> &'static (Mutex<usize>, Condvar) {
    PDF_PAGE_EXTRACTION_ACTIVE.get_or_init(|| (Mutex::new(0), Condvar::new()))
}

impl PdfPageExtractionPermit {
    fn acquire() -> Self {
        let (lock, available) = pdf_page_extraction_slots();
        let mut active = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while *active >= PDF_MAX_PARALLEL_PAGE_EXTRACTIONS {
            active = available
                .wait(active)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        *active += 1;
        Self
    }
}

impl Drop for PdfPageExtractionPermit {
    fn drop(&mut self) {
        let (lock, available) = pdf_page_extraction_slots();
        let mut active = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *active = active.saturating_sub(1);
        available.notify_one();
    }
}

fn parse_pdf(bytes: &[u8]) -> std::result::Result<PdfParsed, String> {
    let document = lopdf::Document::load_mem(bytes).map_err(|error| error.to_string())?;
    let page_map = document.get_pages();
    if page_map.len() > PDF_MAX_PAGES {
        return Err(format!(
            "PDF: page count {} exceeds the {PDF_MAX_PAGES} page limit",
            page_map.len()
        ));
    }
    let mut pages = Vec::new();
    let mut blocks = Vec::new();
    let mut metadata = pdf_info_metadata(&document);
    metadata.extend(pdf_xmp_metadata(&document)?);
    metadata.extend(pdf_font_metadata(&document, &page_map));
    let mut page_geometry = Vec::new();
    let mut page_numbers = Vec::new();

    struct ExtractedPdfPage {
        page_number: u32,
        text: String,
        blocks: Vec<ParsedBlock>,
        geometry: PdfPageGeometry,
    }
    let page_entries: Vec<(u32, lopdf::ObjectId)> = page_map.into_iter().collect();
    let extract_page = |&(page_number, page_id): &(u32, lopdf::ObjectId)| {
        let _permit = PdfPageExtractionPermit::acquire();
        // One decoded content-stream pass derives both the page text layer and
        // the positioned text blocks, including font decoding and Form XObjects.
        let extraction = PdfPageWalker::extract(&document, page_number, page_id);
        let mut geometry = PdfPageGeometry::default();
        let media_box = pdf_page_box(&document, page_id, b"MediaBox")
            .or_else(|| pdf_page_box(&document, page_id, b"CropBox"));
        if let Some(media_box) = media_box {
            let width = (media_box[2] - media_box[0]).abs();
            let height = (media_box[3] - media_box[1]).abs();
            geometry.size = Some(format!("{width:.1}x{height:.1}"));
            if let Some(crop_box) = pdf_page_box(&document, page_id, b"CropBox")
                && !pdf_boxes_match(&media_box, &crop_box)
            {
                geometry.crop_box = Some(format!(
                    "{:.1},{:.1},{:.1},{:.1}",
                    crop_box[0], crop_box[1], crop_box[2], crop_box[3]
                ));
            }
        }
        let rotation = pdf_page_rotation(&document, page_id);
        if rotation != 0 {
            geometry.rotation = Some(rotation.to_string());
        }
        ExtractedPdfPage {
            page_number,
            text: normalize_text(extraction.text),
            blocks: extraction.blocks,
            geometry,
        }
    };
    let page_results: Vec<ExtractedPdfPage> = if crate::parallel::enabled() {
        crate::parallel::run(|| {
            page_entries
                .par_iter()
                .map(extract_page)
                .collect::<Vec<_>>()
        })
    } else {
        page_entries.iter().map(extract_page).collect()
    };

    for page in page_results {
        let page_number = page.page_number;
        page_numbers.push(page_number);
        pages.push(page.text);
        blocks.extend(page.blocks);
        for key in ["crop-box", "rotation", "size"] {
            if let Some(value) = page.geometry.get(key) {
                metadata.insert(format!("page[{page_number}]/{key}"), value.to_string());
            }
        }
        page_geometry.push(page.geometry);
    }

    if page_numbers.is_empty() {
        return Err("PDF has no pages".to_string());
    }
    if pages.iter().all(|text| text.is_empty()) {
        return Err("PDF has no extractable text".to_string());
    }
    Ok(PdfParsed {
        pages,
        blocks,
        metadata,
        page_geometry,
    })
}

fn pdf_inherited_page_value<'a>(
    document: &'a lopdf::Document,
    page_id: lopdf::ObjectId,
    key: &[u8],
) -> Option<&'a lopdf::Object> {
    let mut current = Some(page_id);
    let mut small_seen = [page_id; 32];
    let mut small_count = 0usize;
    let mut spilled: Option<Vec<lopdf::ObjectId>> = None;
    while let Some(id) = current {
        if let Some(seen) = &mut spilled {
            if seen.contains(&id) {
                break;
            }
            seen.push(id);
        } else if small_seen[..small_count].contains(&id) {
            break;
        } else if small_count < small_seen.len() {
            small_seen[small_count] = id;
            small_count += 1;
        } else {
            let mut seen = small_seen.to_vec();
            seen.push(id);
            spilled = Some(seen);
        }
        let Ok(page) = document.get_dictionary(id) else {
            break;
        };
        if let Ok(value) = page.get(key) {
            return Some(value);
        }
        current = page
            .get(b"Parent")
            .ok()
            .and_then(|parent| parent.as_reference().ok());
    }
    None
}

fn pdf_page_box(
    document: &lopdf::Document,
    page_id: lopdf::ObjectId,
    key: &[u8],
) -> Option<[f32; 4]> {
    let value = pdf_inherited_page_value(document, page_id, key)?;
    let (_, object) = document.dereference(value).ok()?;
    let array = object.as_array().ok()?;
    if array.len() < 4 {
        return None;
    }
    let mut numbers = [0.0f32; 4];
    for (slot, item) in numbers.iter_mut().zip(array.iter()) {
        let (_, resolved) = document.dereference(item).ok()?;
        *slot = resolved.as_float().ok()?;
    }
    Some(numbers)
}

fn pdf_boxes_match(left: &[f32; 4], right: &[f32; 4]) -> bool {
    left.iter()
        .zip(right.iter())
        .all(|(left, right)| (left - right).abs() < 0.05)
}

fn pdf_page_rotation(document: &lopdf::Document, page_id: lopdf::ObjectId) -> i64 {
    let Some(value) = pdf_inherited_page_value(document, page_id, b"Rotate") else {
        return 0;
    };
    let Some((_, object)) = document.dereference(value).ok() else {
        return 0;
    };
    let rotation = object
        .as_i64()
        .ok()
        .or_else(|| object.as_float().ok().map(|value| value.round() as i64))
        .unwrap_or(0);
    rotation.rem_euclid(360)
}

fn pdf_info_metadata(document: &lopdf::Document) -> BTreeMap<String, String> {
    let mut values = BTreeMap::new();
    if let Ok(info) = document.trailer.get(b"Info")
        && let Ok((_, info_object)) = document.dereference(info)
        && let Ok(dictionary) = info_object.as_dict()
    {
        let keys: [&[u8]; 8] = [
            b"Title",
            b"Author",
            b"Subject",
            b"Keywords",
            b"Creator",
            b"Producer",
            b"CreationDate",
            b"ModDate",
        ];
        for key in keys {
            if let Ok(value) = dictionary.get(key)
                && let Ok((_, object)) = document.dereference(value)
                && let Ok(text) = object.as_str()
            {
                values.insert(
                    format!("info/{}", String::from_utf8_lossy(key)),
                    decode_pdf_string(text),
                );
            }
        }
    }
    values
}

fn operation_f32_prefix<const N: usize>(operands: &[lopdf::Object]) -> Option<[f32; N]> {
    if operands.len() < N {
        return None;
    }
    let mut values = [0.0f32; N];
    for (slot, object) in values.iter_mut().zip(&operands[..N]) {
        *slot = object.as_float().ok()?;
    }
    Some(values)
}

#[allow(clippy::too_many_arguments)]
pub fn compare_mixed_documents_with_budget(
    left_kind: crate::model::FileKind,
    left: &[u8],
    right_kind: crate::model::FileKind,
    right: &[u8],
    max_blocks: usize,
    max_table_rows: usize,
    budget: Arc<ResourceBudget>,
    max_entry_bytes: u64,
) -> std::result::Result<DocumentDiff, String> {
    let left_doc = parse_mixed_side(
        left_kind,
        left,
        max_blocks,
        max_table_rows,
        budget.clone(),
        max_entry_bytes,
    )?;
    let right_doc = parse_mixed_side(
        right_kind,
        right,
        max_blocks,
        max_table_rows,
        budget,
        max_entry_bytes,
    )?;
    if left_doc.blocks.is_empty()
        && left_doc.tables.is_empty()
        && right_doc.blocks.is_empty()
        && right_doc.tables.is_empty()
    {
        return Err("no comparable document blocks".to_string());
    }
    Ok(DocumentDiff {
        format: format!("{}-to-{}", left_kind.label(), right_kind.label()),
        left_pages: None,
        right_pages: None,
        metadata: compare_metadata(&left_doc.metadata, &right_doc.metadata),
        blocks: compare_blocks(&left_doc.blocks, &right_doc.blocks),
        tables: compare_docx_tables(&left_doc.tables, &right_doc.tables, max_table_rows),
        media: Vec::new(),
        visual: None,
        truncated: left_doc.truncated || right_doc.truncated,
        input_truncated: false,
    })
}

struct MixedDocument {
    blocks: Vec<ParsedBlock>,
    tables: Vec<ParsedTableRows>,
    metadata: BTreeMap<String, String>,
    truncated: bool,
}

fn parse_mixed_side(
    kind: crate::model::FileKind,
    bytes: &[u8],
    max_blocks: usize,
    max_table_rows: usize,
    budget: Arc<ResourceBudget>,
    max_entry_bytes: u64,
) -> std::result::Result<MixedDocument, String> {
    match kind {
        crate::model::FileKind::Docx => {
            let package = Package::with_limits(bytes, Some(budget.clone()), max_entry_bytes)?;
            let parsed = parse_docx(&package, max_blocks, max_table_rows)?;
            Ok(MixedDocument {
                blocks: parsed.blocks,
                tables: parsed.tables,
                metadata: parsed.metadata,
                truncated: parsed.truncated,
            })
        }
        crate::model::FileKind::Odt => {
            let package = Package::with_limits(bytes, Some(budget.clone()), max_entry_bytes)?;
            let parsed = parse_odf_document(&package, "odt", max_blocks)?;
            Ok(MixedDocument {
                blocks: parsed.blocks,
                tables: parsed.tables,
                metadata: parsed.metadata,
                truncated: parsed.truncated,
            })
        }
        crate::model::FileKind::Pdf => {
            let PdfParsed {
                pages,
                blocks: parsed_blocks,
                metadata,
                page_geometry: _,
            } = parse_pdf(bytes)?;
            let mut blocks = if parsed_blocks.is_empty() {
                pages_to_blocks(&pages)
            } else {
                parsed_blocks
            };
            let truncated = blocks.len() > max_blocks;
            blocks.truncate(max_blocks);
            Ok(MixedDocument {
                blocks,
                tables: Vec::new(),
                metadata,
                truncated,
            })
        }
        crate::model::FileKind::Ofd => {
            let package = Package::with_limits(bytes, Some(budget.clone()), max_entry_bytes)?;
            let parsed = parse_ofd_package(&package)?;
            if parsed.blocks.is_empty() {
                return Err("OFD contains no extractable text".to_string());
            }
            let mut blocks = parsed.blocks;
            let truncated = blocks.len() > max_blocks;
            blocks.truncate(max_blocks);
            Ok(MixedDocument {
                blocks,
                tables: Vec::new(),
                metadata: parsed.metadata,
                truncated,
            })
        }
        crate::model::FileKind::Pptx => {
            let package = Package::with_limits(bytes, Some(budget.clone()), max_entry_bytes)?;
            let parsed = parse_pptx_slides(&package, max_blocks)?;
            let mut blocks = Vec::new();
            let mut tables = Vec::new();
            for (index, slide) in parsed.slides.iter().enumerate() {
                let mut paragraph_index = 0usize;
                let mut table_index = 0usize;
                for shape in &slide.shapes {
                    if !shape.text.trim().is_empty() {
                        if blocks.len() >= max_blocks {
                            return Ok(MixedDocument {
                                blocks,
                                tables,
                                metadata: parsed.metadata.values,
                                truncated: true,
                            });
                        }
                        paragraph_index += 1;
                        blocks.push(ParsedBlock {
                            path: format!("slide[{}]/p[{paragraph_index}]", index + 1),
                            kind: "paragraph".to_string(),
                            text: shape.text.clone(),
                            style: None,
                            position: None,
                        });
                    }
                    if let Some(rows) = &shape.table
                        && !rows.is_empty()
                    {
                        table_index += 1;
                        tables.push(ParsedTableRows {
                            path: format!("slide[{}]/tbl[{table_index}]", index + 1),
                            rows: rows.clone(),
                        });
                    }
                }
            }
            Ok(MixedDocument {
                blocks,
                tables,
                metadata: parsed.metadata.values,
                truncated: parsed.truncated || parsed.input_truncated,
            })
        }
        crate::model::FileKind::Odp => {
            let package = Package::with_limits(bytes, Some(budget.clone()), max_entry_bytes)?;
            let parsed = parse_odf_document(&package, "odp", max_blocks)?;
            Ok(MixedDocument {
                blocks: parsed.blocks,
                tables: parsed.tables,
                metadata: parsed.metadata,
                truncated: parsed.truncated,
            })
        }
        crate::model::FileKind::Epub => {
            let package = Package::with_limits(bytes, Some(budget.clone()), max_entry_bytes)?;
            let parsed =
                crate::diff::documents_extra::parse_epub_document_blocks(&package, max_blocks)?;
            let blocks = parsed
                .blocks
                .into_iter()
                .map(|block| ParsedBlock {
                    path: block.path,
                    kind: block.kind,
                    text: block.text,
                    style: None,
                    position: None,
                })
                .collect();
            Ok(MixedDocument {
                blocks,
                tables: Vec::new(),
                metadata: parsed.metadata,
                truncated: parsed.truncated,
            })
        }
        other => Err(format!(
            "no block mapper for {} in cross-format mode",
            other.label()
        )),
    }
}

pub fn compare_odf_documents_with_budget(
    left: &[u8],
    right: &[u8],
    format: &str,
    max_blocks: usize,
    max_table_rows: usize,
    budget: Arc<ResourceBudget>,
    max_entry_bytes: u64,
) -> std::result::Result<DocumentDiff, String> {
    let (left_result, right_result) = crate::parallel::join(
        || -> std::result::Result<(ParsedOdf, MediaHashes, bool), String> {
            let package = Package::with_limits(left, Some(budget.clone()), max_entry_bytes)?;
            let parsed = parse_odf_document(&package, format, max_blocks)?;
            let (media, incomplete) = media_hashes(&package, "Pictures/")?;
            Ok((parsed, media, incomplete))
        },
        || -> std::result::Result<(ParsedOdf, MediaHashes, bool), String> {
            let package = Package::with_limits(right, Some(budget.clone()), max_entry_bytes)?;
            let parsed = parse_odf_document(&package, format, max_blocks)?;
            let (media, incomplete) = media_hashes(&package, "Pictures/")?;
            Ok((parsed, media, incomplete))
        },
    );
    let (left_doc, left_media, left_incomplete) = left_result?;
    let (right_doc, right_media, right_incomplete) = right_result?;
    Ok(DocumentDiff {
        format: format.to_string(),
        left_pages: None,
        right_pages: None,
        metadata: compare_metadata(&left_doc.metadata, &right_doc.metadata),
        blocks: compare_blocks(&left_doc.blocks, &right_doc.blocks),
        tables: compare_docx_tables(&left_doc.tables, &right_doc.tables, max_table_rows),
        media: compare_media_maps(&left_media, &right_media, "image"),
        visual: None,
        truncated: left_doc.truncated || right_doc.truncated,
        input_truncated: left_incomplete || right_incomplete,
    })
}

struct ParsedOdf {
    blocks: Vec<ParsedBlock>,
    tables: Vec<ParsedTableRows>,
    metadata: BTreeMap<String, String>,
    truncated: bool,
}

fn parse_odf_document(
    package: &Package<'_>,
    format: &str,
    max_blocks: usize,
) -> std::result::Result<ParsedOdf, String> {
    if !package.contains("content.xml") {
        return Err(format!("{format}: missing content.xml"));
    }
    let xml = package.read_text("content.xml")?;
    let mut parsed = ParsedOdf {
        blocks: Vec::new(),
        tables: Vec::new(),
        metadata: odf_metadata(package),
        truncated: false,
    };
    parse_odf_content(&xml, format, max_blocks, &mut parsed)?;
    Ok(parsed)
}

fn parse_odf_content(
    xml: &str,
    format: &str,
    max_blocks: usize,
    parsed: &mut ParsedOdf,
) -> std::result::Result<(), String> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut in_paragraph = false;
    let mut in_heading = false;
    let mut in_table = false;
    let mut in_cell = false;
    let mut paragraph_index = 0usize;
    let mut table_index = 0usize;
    let mut slide_index = 0usize;
    let mut current_text = String::new();
    let mut current_style = String::new();
    let mut table_rows: Vec<Vec<String>> = Vec::new();
    let mut row: Vec<String> = Vec::new();
    let mut cell = String::new();
    // Match the structured ODT/ODP extractor: annotations and tracked-change
    // history are not part of the visible block content.
    let mut skipped_depth = 0usize;

    loop {
        match reader.read_event() {
            Ok(Event::Start(event)) => {
                if skipped_depth > 0 {
                    skipped_depth += 1;
                    continue;
                }
                let local_name = event.local_name();
                let local = local_name.as_ref();
                if matches!(local, "annotation" | "tracked-changes") {
                    skipped_depth = 1;
                    continue;
                }
                match local {
                    "page" if format == "odp" => {
                        slide_index += 1;
                        paragraph_index = 0;
                    }
                    "p" | "h" if !in_table => {
                        in_paragraph = true;
                        in_heading = local == "h";
                        current_text.clear();
                        current_style.clear();
                        if let Some(style) = attribute_value(&event, "style-name") {
                            current_style = style;
                        }
                    }
                    "table" if !in_table => {
                        in_table = true;
                        table_rows.clear();
                    }
                    "table-row" if in_table => row.clear(),
                    "table-cell" if in_table => {
                        cell.clear();
                        in_cell = true;
                    }
                    "tab" if in_cell => cell.push('\t'),
                    "line-break" if in_cell => cell.push('\n'),
                    "s" if in_cell => {
                        crate::diff::documents_extra::append_odf_spaces(&event, &mut cell)
                    }
                    "tab" if in_paragraph => current_text.push('\t'),
                    "line-break" if in_paragraph => current_text.push('\n'),
                    "s" if in_paragraph => {
                        crate::diff::documents_extra::append_odf_spaces(&event, &mut current_text)
                    }
                    _ => {}
                }
            }
            Ok(Event::Empty(event)) => {
                if skipped_depth > 0 {
                    continue;
                }
                match event.local_name().as_ref() {
                    "tab" if in_cell => cell.push('\t'),
                    "tab" if in_paragraph => current_text.push('\t'),
                    "line-break" if in_cell => cell.push('\n'),
                    "line-break" if in_paragraph => current_text.push('\n'),
                    "s" if in_cell => {
                        crate::diff::documents_extra::append_odf_spaces(&event, &mut cell)
                    }
                    "s" if in_paragraph => {
                        crate::diff::documents_extra::append_odf_spaces(&event, &mut current_text)
                    }
                    _ => {}
                }
            }
            Ok(Event::Text(event)) => {
                if skipped_depth == 0 {
                    let value = event.xml_content(XmlVersion::Implicit1_0);
                    if in_table {
                        if in_cell {
                            cell.push_str(&value);
                        }
                    } else if in_paragraph {
                        current_text.push_str(&value);
                    }
                }
            }
            Ok(Event::CData(event)) => {
                if skipped_depth == 0 {
                    if in_table {
                        if in_cell {
                            cell.push_str(event.as_ref());
                        }
                    } else if in_paragraph {
                        current_text.push_str(event.as_ref());
                    }
                }
            }
            Ok(Event::GeneralRef(event)) => {
                if skipped_depth == 0 {
                    let value = crate::diff::documents_extra::xml_reference_text(&event)?;
                    if in_table {
                        if in_cell {
                            cell.push_str(&value);
                        }
                    } else if in_paragraph {
                        current_text.push_str(&value);
                    }
                }
            }
            Ok(Event::End(event)) => {
                if skipped_depth > 0 {
                    skipped_depth -= 1;
                    continue;
                }
                match event.local_name().as_ref() {
                    "p" | "h" if !in_table => {
                        let text = current_text.trim().to_string();
                        if !text.is_empty() {
                            paragraph_index += 1;
                            if parsed.blocks.len() < max_blocks {
                                let path = if format == "odp" {
                                    format!("slide[{slide_index}]/p[{paragraph_index}]")
                                } else {
                                    format!("body/p[{paragraph_index}]")
                                };
                                let mut style = current_style.clone();
                                if in_heading {
                                    style = format!("heading {style}").trim().to_string();
                                }
                                parsed.blocks.push(ParsedBlock {
                                    path,
                                    kind: if in_heading {
                                        "heading".to_string()
                                    } else {
                                        "paragraph".to_string()
                                    },
                                    text,
                                    style: (!style.is_empty()).then_some(style),
                                    position: None,
                                });
                            } else {
                                parsed.truncated = true;
                            }
                        }
                        in_paragraph = false;
                        in_heading = false;
                    }
                    "p" if in_table && in_cell && !cell.ends_with('\n') => cell.push('\n'),
                    "table-cell" if in_table => {
                        row.push(cell.trim().to_string());
                        in_cell = false;
                    }
                    "table-row" if in_table => {
                        if !row.is_empty() {
                            table_rows.push(std::mem::take(&mut row));
                        }
                    }
                    "table" if in_table => {
                        in_table = false;
                        table_index += 1;
                        let path = if format == "odp" {
                            format!("slide[{slide_index}]/tbl[{table_index}]")
                        } else {
                            format!("body/tbl[{table_index}]")
                        };
                        if !table_rows.is_empty() {
                            let columns = table_rows.iter().map(Vec::len).max().unwrap_or(0);
                            if parsed.blocks.len() < max_blocks {
                                parsed.blocks.push(ParsedBlock {
                                    path: path.clone(),
                                    kind: "table".to_string(),
                                    text: format!(
                                        "table {} row(s) x {columns} column(s)",
                                        table_rows.len()
                                    ),
                                    style: None,
                                    position: None,
                                });
                            } else {
                                parsed.truncated = true;
                            }
                            parsed.tables.push(ParsedTableRows {
                                path,
                                rows: std::mem::take(&mut table_rows),
                            });
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::Eof) => break,
            Ok(_) => {}
            Err(error) => return Err(error.to_string()),
        }
    }
    Ok(())
}

fn odf_metadata(package: &Package<'_>) -> BTreeMap<String, String> {
    let Ok(xml) = package.read_text("meta.xml") else {
        return BTreeMap::new();
    };
    crate::diff::documents_extra::metadata_fields(xml.as_bytes())
        .ok()
        .and_then(|value| value.as_object().cloned())
        .map(|object| {
            object
                .into_iter()
                .filter_map(|(key, value)| value.as_str().map(|value| (key, value.to_string())))
                .collect()
        })
        .unwrap_or_default()
}

fn compare_pdf_file_metadata(
    left: &BTreeMap<String, String>,
    right: &BTreeMap<String, String>,
) -> Vec<FieldChange> {
    let keys: BTreeSet<&String> = left
        .keys()
        .chain(right.keys())
        .filter(|key| !key.starts_with("page["))
        .collect();
    keys.into_iter()
        .filter(|key| left.get(*key) != right.get(*key))
        .map(|key| FieldChange {
            path: format!("metadata/{key}"),
            left: left.get(key).cloned(),
            right: right.get(key).cloned(),
        })
        .collect()
}

fn compare_metadata(
    left: &BTreeMap<String, String>,
    right: &BTreeMap<String, String>,
) -> Vec<FieldChange> {
    let keys: BTreeSet<&String> = left.keys().chain(right.keys()).collect();
    keys.into_iter()
        .filter(|key| left.get(*key) != right.get(*key))
        .map(|key| FieldChange {
            path: format!("metadata/{key}"),
            left: left.get(key).cloned(),
            right: right.get(key).cloned(),
        })
        .collect()
}

pub fn compare_ofd_documents(
    left: &[u8],
    right: &[u8],
) -> std::result::Result<DocumentDiff, String> {
    let (left_result, right_result) =
        crate::parallel::join(|| parse_ofd_side(left), || parse_ofd_side(right));
    let (left_doc, left_media, left_incomplete) = left_result?;
    let (right_doc, right_media, right_incomplete) = right_result?;
    let mut diff = compare_page_blocks(
        "ofd",
        &left_doc.pages,
        &right_doc.pages,
        left_doc.blocks,
        right_doc.blocks,
    )?;
    diff.metadata = compare_metadata(&left_doc.metadata, &right_doc.metadata);
    diff.media = compare_media_maps(&left_media, &right_media, "image");
    diff.truncated = left_doc.truncated || right_doc.truncated;
    diff.input_truncated = left_incomplete || right_incomplete;
    Ok(diff)
}

pub fn compare_ofd_documents_with_budget(
    left: &[u8],
    right: &[u8],
    max_blocks: usize,
    budget: Arc<ResourceBudget>,
    max_entry_bytes: u64,
) -> std::result::Result<DocumentDiff, String> {
    let (left_result, right_result) = crate::parallel::join(
        || parse_ofd_side_with_budget(left, max_blocks, budget.clone(), max_entry_bytes),
        || parse_ofd_side_with_budget(right, max_blocks, budget.clone(), max_entry_bytes),
    );
    let (left_doc, left_media, left_incomplete) = left_result?;
    let (right_doc, right_media, right_incomplete) = right_result?;
    let mut diff = compare_page_blocks(
        "ofd",
        &left_doc.pages,
        &right_doc.pages,
        left_doc.blocks,
        right_doc.blocks,
    )?;
    diff.metadata = compare_metadata(&left_doc.metadata, &right_doc.metadata);
    diff.media = compare_media_maps(&left_media, &right_media, "image");
    diff.truncated = left_doc.truncated || right_doc.truncated;
    diff.input_truncated = left_incomplete || right_incomplete;
    Ok(diff)
}

fn parse_ofd_side(bytes: &[u8]) -> std::result::Result<(ParsedOfd, MediaHashes, bool), String> {
    let package = Package::new(bytes)?;
    let parsed = parse_ofd_package(&package)?;
    let (media, incomplete) = ofd_media_hashes(&package)?;
    Ok((parsed, media, incomplete))
}

fn parse_ofd_side_with_budget(
    bytes: &[u8],
    max_blocks: usize,
    budget: Arc<ResourceBudget>,
    max_entry_bytes: u64,
) -> std::result::Result<(ParsedOfd, MediaHashes, bool), String> {
    let package = Package::with_limits(bytes, Some(budget), max_entry_bytes)?;
    let parsed = parse_ofd_package_limited(&package, max_blocks)?;
    let (media, incomplete) = ofd_media_hashes(&package)?;
    Ok((parsed, media, incomplete))
}

#[allow(dead_code)]
fn compare_page_documents(
    format: &str,
    left_pages: &[String],
    right_pages: &[String],
) -> std::result::Result<DocumentDiff, String> {
    let left_blocks = pages_to_blocks(left_pages);
    let right_blocks = pages_to_blocks(right_pages);
    compare_page_blocks(format, left_pages, right_pages, left_blocks, right_blocks)
}

fn compare_page_blocks(
    format: &str,
    left_pages: &[String],
    right_pages: &[String],
    left_blocks: Vec<ParsedBlock>,
    right_blocks: Vec<ParsedBlock>,
) -> std::result::Result<DocumentDiff, String> {
    Ok(DocumentDiff {
        format: format.to_string(),
        left_pages: Some(left_pages.len()),
        right_pages: Some(right_pages.len()),
        metadata: Vec::new(),
        blocks: compare_blocks(&left_blocks, &right_blocks),
        tables: Vec::new(),
        media: Vec::new(),
        visual: None,
        truncated: false,
        input_truncated: false,
    })
}

fn pages_to_blocks(pages: &[String]) -> Vec<ParsedBlock> {
    pages
        .iter()
        .enumerate()
        .map(|(index, text)| ParsedBlock {
            path: format!("page[{}]", index + 1),
            kind: "page".to_string(),
            text: text.clone(),
            style: None,
            position: None,
        })
        .collect()
}

fn decode_pdf_string(bytes: &[u8]) -> String {
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        return encoding_rs::UTF_16BE.decode(rest).0.into_owned();
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        return encoding_rs::UTF_16LE.decode(rest).0.into_owned();
    }
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(rest).into_owned();
    }
    let object = lopdf::Object::String(bytes.to_vec(), lopdf::StringFormat::Literal);
    lopdf::decode_text_string(&object)
        .unwrap_or_else(|_| String::from_utf8_lossy(bytes).into_owned())
}

#[allow(dead_code)]
fn ofd_page_texts(bytes: &[u8]) -> std::result::Result<Vec<String>, String> {
    let package = Package::new(bytes)?;
    ofd_page_texts_package(&package)
}

#[allow(dead_code)]
fn ofd_page_texts_package(package: &Package<'_>) -> std::result::Result<Vec<String>, String> {
    let parsed = parse_ofd_package(package)?;
    if parsed.pages.iter().all(|text| text.is_empty()) {
        return Err("OFD contains no extractable text".to_string());
    }
    Ok(parsed.pages)
}

#[derive(Debug, Clone)]
struct ParsedBlock {
    path: String,
    kind: String,
    text: String,
    style: Option<String>,
    position: Option<String>,
}

#[derive(Debug, Clone)]
struct ParsedTableRows {
    path: String,
    rows: Vec<Vec<String>>,
}

#[derive(Debug, Clone)]
struct WordLink {
    target: String,
    text: String,
}

#[derive(Debug, Default)]
struct ParsedPart {
    blocks: Vec<ParsedBlock>,
    tables: Vec<ParsedTableRows>,
    links: Vec<WordLink>,
    truncated: bool,
}

#[derive(Debug, Default)]
struct ParsedDocx {
    blocks: Vec<ParsedBlock>,
    tables: Vec<ParsedTableRows>,
    metadata: BTreeMap<String, String>,
    truncated: bool,
}

const WORD_MAX_STYLES: usize = 4096;
const WORD_MAX_STYLE_DEPTH: usize = 16;
const WORD_MAX_THEME_ENTRIES: usize = 64;
const WORD_MAX_THEME_VALUE_CHARS: usize = 256;
const WORD_MAX_NUMBERING_DEFS: usize = 4096;
const WORD_MAX_NUMBERING_LEVELS: usize = 9;
const WORD_MAX_NUMBERING_RESOLVED: usize = 8192;
const WORD_MAX_SECTIONS: usize = 1024;
const WORD_MAX_SECTION_REFS: usize = 8;
const WORD_MAX_HYPERLINKS: usize = 4096;
const WORD_MAX_HYPERLINK_TAG_CHARS: usize = 512;
const WORD_MAX_METADATA_VALUE_CHARS: usize = 2048;

fn bounded_push_chars(target: &mut String, value: &str, max_chars: usize) -> bool {
    if value.is_empty() {
        return false;
    }
    let count = target.chars().count();
    if count >= max_chars {
        return true;
    }
    let remaining = max_chars.saturating_sub(count);
    let mut chars = value.chars();
    for character in chars.by_ref().take(remaining) {
        target.push(character);
    }
    chars.next().is_some()
}

fn bounded_string(value: &str, max_chars: usize) -> String {
    let mut output = String::new();
    let _ = bounded_push_chars(&mut output, value, max_chars);
    output
}

#[derive(Debug, Default, Clone)]
struct WordTheme {
    fonts: BTreeMap<String, String>,
    colors: BTreeMap<String, String>,
}

impl WordTheme {
    fn font_for(&self, value: &str) -> Option<&str> {
        let key = match value.trim() {
            "major" | "majorAscii" | "majorHAnsi" => "major",
            "minor" | "minorAscii" | "minorHAnsi" => "minor",
            "majorEastAsia" => "majorEastAsia",
            "minorEastAsia" => "minorEastAsia",
            "majorBidi" => "majorBidi",
            "minorBidi" => "minorBidi",
            _ => return None,
        };
        self.fonts.get(key).map(String::as_str)
    }

    fn color_for(&self, value: &str) -> Option<&str> {
        let lower = value.trim().to_ascii_lowercase();
        let key = match lower.as_str() {
            "dark1" | "text1" => "dark1",
            "light1" | "background1" => "light1",
            "dark2" | "text2" => "dark2",
            "light2" | "background2" => "light2",
            "accent1" => "accent1",
            "accent2" => "accent2",
            "accent3" => "accent3",
            "accent4" => "accent4",
            "accent5" => "accent5",
            "accent6" => "accent6",
            "hyperlink" => "hyperlink",
            "followedhyperlink" => "followedHyperlink",
            _ => return None,
        };
        self.colors.get(key).map(String::as_str)
    }
}

fn word_theme_color_slot(local: &str) -> Option<&'static str> {
    match local {
        "dk1" => Some("dark1"),
        "lt1" => Some("light1"),
        "dk2" => Some("dark2"),
        "lt2" => Some("light2"),
        "accent1" => Some("accent1"),
        "accent2" => Some("accent2"),
        "accent3" => Some("accent3"),
        "accent4" => Some("accent4"),
        "accent5" => Some("accent5"),
        "accent6" => Some("accent6"),
        "hlink" => Some("hyperlink"),
        "folHlink" => Some("followedHyperlink"),
        _ => None,
    }
}

fn parse_word_theme(xml: &str) -> std::result::Result<(WordTheme, bool), String> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);
    let mut theme = WordTheme::default();
    let mut truncated = false;
    let mut depth = 0usize;
    let mut major_depth: Option<usize> = None;
    let mut minor_depth: Option<usize> = None;
    let mut color_slot: Option<(String, usize)> = None;

    loop {
        match reader.read_event() {
            Ok(Event::Start(event)) => {
                depth += 1;
                let local_name = event.local_name();
                let local = local_name.as_ref();
                match local {
                    "majorFont" => {
                        major_depth = Some(depth);
                        minor_depth = None;
                    }
                    "minorFont" => {
                        minor_depth = Some(depth);
                        major_depth = None;
                    }
                    "latin" | "ea" | "cs" if major_depth.is_some() || minor_depth.is_some() => {
                        let prefix = if major_depth.is_some() {
                            "major"
                        } else {
                            "minor"
                        };
                        let key = match local {
                            "latin" => prefix.to_string(),
                            "ea" => format!("{prefix}EastAsia"),
                            _ => format!("{prefix}Bidi"),
                        };
                        if let Some(typeface) = attribute_value(&event, "typeface") {
                            let typeface = typeface.trim();
                            if !typeface.is_empty()
                                && (theme.fonts.len() < WORD_MAX_THEME_ENTRIES
                                    || theme.fonts.contains_key(&key))
                            {
                                theme.fonts.insert(
                                    key,
                                    bounded_string(typeface, WORD_MAX_THEME_VALUE_CHARS),
                                );
                            } else if !typeface.is_empty() {
                                truncated = true;
                            }
                        }
                    }
                    local if word_theme_color_slot(local).is_some() && color_slot.is_none() => {
                        if let Some(slot) = word_theme_color_slot(local) {
                            color_slot = Some((slot.to_string(), depth));
                        }
                    }
                    "srgbClr" | "sysClr" => {
                        if let Some((slot, _)) = &color_slot {
                            let value = if local == "srgbClr" {
                                attribute_value(&event, "val")
                            } else {
                                attribute_value(&event, "lastClr")
                                    .or_else(|| attribute_value(&event, "val"))
                            };
                            if let Some(value) = value {
                                let value = value.trim();
                                if !value.is_empty()
                                    && (theme.colors.len() < WORD_MAX_THEME_ENTRIES
                                        || theme.colors.contains_key(slot))
                                {
                                    theme.colors.insert(
                                        slot.clone(),
                                        bounded_string(value, WORD_MAX_THEME_VALUE_CHARS),
                                    );
                                } else if !value.is_empty() {
                                    truncated = true;
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::Empty(event)) => {
                let local_name = event.local_name();
                let local = local_name.as_ref();
                match local {
                    "latin" | "ea" | "cs" if major_depth.is_some() || minor_depth.is_some() => {
                        let prefix = if major_depth.is_some() {
                            "major"
                        } else {
                            "minor"
                        };
                        let key = match local {
                            "latin" => prefix.to_string(),
                            "ea" => format!("{prefix}EastAsia"),
                            _ => format!("{prefix}Bidi"),
                        };
                        if let Some(typeface) = attribute_value(&event, "typeface") {
                            let typeface = typeface.trim();
                            if !typeface.is_empty()
                                && (theme.fonts.len() < WORD_MAX_THEME_ENTRIES
                                    || theme.fonts.contains_key(&key))
                            {
                                theme.fonts.insert(
                                    key,
                                    bounded_string(typeface, WORD_MAX_THEME_VALUE_CHARS),
                                );
                            } else if !typeface.is_empty() {
                                truncated = true;
                            }
                        }
                    }
                    "srgbClr" | "sysClr" => {
                        if let Some((slot, _)) = &color_slot {
                            let value = if local == "srgbClr" {
                                attribute_value(&event, "val")
                            } else {
                                attribute_value(&event, "lastClr")
                                    .or_else(|| attribute_value(&event, "val"))
                            };
                            if let Some(value) = value {
                                let value = value.trim();
                                if !value.is_empty()
                                    && (theme.colors.len() < WORD_MAX_THEME_ENTRIES
                                        || theme.colors.contains_key(slot))
                                {
                                    theme.colors.insert(
                                        slot.clone(),
                                        bounded_string(value, WORD_MAX_THEME_VALUE_CHARS),
                                    );
                                } else if !value.is_empty() {
                                    truncated = true;
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::End(_)) => {
                if major_depth == Some(depth) {
                    major_depth = None;
                }
                if minor_depth == Some(depth) {
                    minor_depth = None;
                }
                if color_slot.as_ref().is_some_and(|(_, at)| *at == depth) {
                    color_slot = None;
                }
                depth = depth.saturating_sub(1);
            }
            Ok(Event::Eof) => break,
            Ok(_) => {}
            Err(error) => return Err(error.to_string()),
        }
    }
    Ok((theme, truncated))
}

#[derive(Debug, Default, Clone)]
struct WordStyleRaw {
    name: String,
    kind: Option<String>,
    based_on: Option<String>,
    outline_level: Option<String>,
    paragraph_tags: BTreeSet<String>,
    run_tags: BTreeSet<String>,
    num_id: Option<String>,
    ilvl: Option<String>,
}

impl WordStyleRaw {
    fn numbering_tuple(&self) -> Option<(String, String)> {
        let num_id = self.num_id.as_deref()?;
        if num_id.is_empty() || num_id == "0" {
            return None;
        }
        Some((
            num_id.to_string(),
            self.ilvl.clone().unwrap_or_else(|| "0".to_string()),
        ))
    }
}

#[derive(Debug, Default, Clone)]
struct WordStyleResolved {
    name: String,
    kind: Option<String>,
    based_on: Option<String>,
    outline_level: Option<String>,
    paragraph_tags: BTreeSet<String>,
    run_tags: BTreeSet<String>,
    numbering: Option<(String, String)>,
}

#[derive(Debug, Default, Clone)]
struct WordStyles {
    styles: BTreeMap<String, WordStyleResolved>,
}

fn parse_word_styles(
    xml: &str,
    theme: &WordTheme,
) -> std::result::Result<(WordStyles, bool), String> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut raw_styles: BTreeMap<String, WordStyleRaw> = BTreeMap::new();
    let mut truncated = false;
    let mut depth = 0usize;
    let mut skip_until: Option<usize> = None;
    let mut current: Option<WordStyleRaw> = None;
    let mut current_id = String::new();
    let mut style_depth: Option<usize> = None;
    let mut in_paragraph_props = false;
    let mut in_run_props = false;
    let mut in_numbering_props = false;

    loop {
        match reader.read_event() {
            Ok(Event::Start(event)) => {
                depth += 1;
                if skip_until.is_some() {
                    continue;
                }
                let local_name = event.local_name();
                let local = local_name.as_ref();
                if local == "style" && current.is_none() {
                    let style_id = attribute_value(&event, "styleId").unwrap_or_default();
                    if style_id.trim().is_empty()
                        || (raw_styles.len() >= WORD_MAX_STYLES
                            && !raw_styles.contains_key(&style_id))
                    {
                        if !style_id.trim().is_empty() {
                            truncated = true;
                        }
                        skip_until = Some(depth);
                        continue;
                    }
                    let mut style = WordStyleRaw::default();
                    if let Some(kind) = attribute_value(&event, "type") {
                        style.kind = Some(kind);
                    }
                    current = Some(style);
                    current_id = style_id;
                    style_depth = Some(depth);
                    in_paragraph_props = false;
                    in_run_props = false;
                    in_numbering_props = false;
                    continue;
                }
                let Some(style) = current.as_mut() else {
                    continue;
                };
                match local {
                    "name" => {
                        if let Some(value) = attribute_value(&event, "val") {
                            style.name = bounded_string(&value, WORD_MAX_METADATA_VALUE_CHARS);
                        }
                    }
                    "basedOn" => {
                        if let Some(value) = attribute_value(&event, "val") {
                            style.based_on =
                                Some(bounded_string(&value, WORD_MAX_METADATA_VALUE_CHARS));
                        }
                    }
                    "pPr" => in_paragraph_props = true,
                    "rPr" if !in_paragraph_props => in_run_props = true,
                    "numPr" if in_paragraph_props => in_numbering_props = true,
                    "outlineLvl" if in_paragraph_props => {
                        if let Some(value) = attribute_value(&event, "val")
                            && value.parse::<u32>().is_ok_and(|level| level <= 8)
                        {
                            style.outline_level = Some(value);
                        }
                    }
                    "numId" if in_numbering_props => {
                        if let Some(value) = attribute_value(&event, "val") {
                            style.num_id = Some(value);
                        }
                    }
                    "ilvl" if in_numbering_props => {
                        if let Some(value) = attribute_value(&event, "val") {
                            style.ilvl = Some(value);
                        }
                    }
                    local if in_paragraph_props && !in_run_props => {
                        apply_paragraph_property(local, &event, &mut style.paragraph_tags);
                    }
                    local if in_run_props => {
                        apply_run_property(local, &event, &mut style.run_tags, Some(theme));
                    }
                    _ => {}
                }
            }
            Ok(Event::Empty(event)) => {
                if skip_until.is_some() {
                    continue;
                }
                let local_name = event.local_name();
                let local = local_name.as_ref();
                if local == "style" && current.is_none() {
                    let style_id = attribute_value(&event, "styleId").unwrap_or_default();
                    if !style_id.trim().is_empty()
                        && (raw_styles.len() < WORD_MAX_STYLES
                            || raw_styles.contains_key(&style_id))
                    {
                        let mut style = WordStyleRaw::default();
                        if let Some(kind) = attribute_value(&event, "type") {
                            style.kind = Some(kind);
                        }
                        raw_styles.insert(style_id, style);
                    } else if !style_id.trim().is_empty() {
                        truncated = true;
                    }
                    continue;
                }
                let Some(style) = current.as_mut() else {
                    continue;
                };
                match local {
                    "name" => {
                        if let Some(value) = attribute_value(&event, "val") {
                            style.name = bounded_string(&value, WORD_MAX_METADATA_VALUE_CHARS);
                        }
                    }
                    "basedOn" => {
                        if let Some(value) = attribute_value(&event, "val") {
                            style.based_on =
                                Some(bounded_string(&value, WORD_MAX_METADATA_VALUE_CHARS));
                        }
                    }
                    "outlineLvl" if in_paragraph_props => {
                        if let Some(value) = attribute_value(&event, "val")
                            && value.parse::<u32>().is_ok_and(|level| level <= 8)
                        {
                            style.outline_level = Some(value);
                        }
                    }
                    "numId" if in_numbering_props => {
                        if let Some(value) = attribute_value(&event, "val") {
                            style.num_id = Some(value);
                        }
                    }
                    "ilvl" if in_numbering_props => {
                        if let Some(value) = attribute_value(&event, "val") {
                            style.ilvl = Some(value);
                        }
                    }
                    local if in_paragraph_props && !in_run_props => {
                        apply_paragraph_property(local, &event, &mut style.paragraph_tags);
                    }
                    local if in_run_props => {
                        apply_run_property(local, &event, &mut style.run_tags, Some(theme));
                    }
                    _ => {}
                }
            }
            Ok(Event::End(event)) => {
                if let Some(at) = skip_until {
                    if at == depth {
                        skip_until = None;
                    }
                    depth = depth.saturating_sub(1);
                    continue;
                }
                let local_name = event.local_name();
                let local = local_name.as_ref();
                match local {
                    "style" if style_depth == Some(depth) => {
                        if let Some(style) = current.take()
                            && !current_id.is_empty()
                        {
                            raw_styles.insert(current_id.clone(), style);
                        }
                        style_depth = None;
                        in_paragraph_props = false;
                        in_run_props = false;
                        in_numbering_props = false;
                    }
                    "pPr" => in_paragraph_props = false,
                    "rPr" => in_run_props = false,
                    "numPr" => in_numbering_props = false,
                    _ => {}
                }
                depth = depth.saturating_sub(1);
            }
            Ok(Event::Eof) => break,
            Ok(_) => {}
            Err(error) => return Err(error.to_string()),
        }
    }

    let mut styles = WordStyles::default();
    for style_id in raw_styles.keys() {
        let mut chain: Vec<&WordStyleRaw> = Vec::new();
        let mut seen: BTreeSet<String> = BTreeSet::new();
        let mut probe = style_id.clone();
        while let Some(style) = raw_styles.get(&probe) {
            if chain.len() >= WORD_MAX_STYLE_DEPTH || !seen.insert(probe.clone()) {
                break;
            }
            chain.push(style);
            match style.based_on.as_deref() {
                Some(parent) if !parent.is_empty() => probe = parent.to_string(),
                _ => break,
            }
        }
        let Some(own) = chain.first() else {
            continue;
        };
        let mut resolved = WordStyleResolved {
            name: String::new(),
            kind: own.kind.clone(),
            based_on: own.based_on.clone(),
            outline_level: None,
            paragraph_tags: BTreeSet::new(),
            run_tags: BTreeSet::new(),
            numbering: None,
        };
        for style in chain.iter().rev() {
            if !style.name.is_empty() {
                resolved.name = style.name.clone();
            }
            if style.kind.is_some() {
                resolved.kind = style.kind.clone();
            }
            if style.outline_level.is_some() {
                resolved.outline_level = style.outline_level.clone();
            }
            resolved
                .paragraph_tags
                .extend(style.paragraph_tags.iter().cloned());
            resolved.run_tags.extend(style.run_tags.iter().cloned());
            if let Some(numbering) = style.numbering_tuple() {
                resolved.numbering = Some(numbering);
            }
        }
        if resolved.name.is_empty() {
            resolved.name = style_id.clone();
        }
        styles.styles.insert(style_id.clone(), resolved);
    }
    Ok((styles, truncated))
}

#[derive(Debug, Default, Clone)]
struct WordNumberingLevel {
    num_format: Option<String>,
    level_text: Option<String>,
    start: Option<String>,
}

#[derive(Debug, Default, Clone)]
struct WordNumbering {
    levels: BTreeMap<String, WordNumberingLevel>,
}

impl WordNumbering {
    fn level(&self, num_id: &str, ilvl: &str) -> Option<&WordNumberingLevel> {
        self.levels.get(&format!("{num_id}/{ilvl}"))
    }
}

fn word_numbering_level_key(num_id: &str, ilvl: &str) -> String {
    format!("{num_id}/{ilvl}")
}

fn parse_word_numbering(xml: &str) -> std::result::Result<(WordNumbering, bool), String> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut abstract_levels: BTreeMap<String, BTreeMap<String, WordNumberingLevel>> =
        BTreeMap::new();
    let mut num_defs: BTreeMap<String, (Option<String>, BTreeMap<String, WordNumberingLevel>)> =
        BTreeMap::new();
    let mut truncated = false;
    let mut depth = 0usize;
    let mut skip_until: Option<usize> = None;
    let mut current_abstract: Option<String> = None;
    let mut current_num: Option<String> = None;
    let mut current_level: Option<(String, WordNumberingLevel)> = None;

    let valid_ilvl = |event: &BytesStart<'_>| -> String {
        attribute_value(event, "ilvl")
            .filter(|value| value.parse::<u32>().is_ok_and(|level| level <= 8))
            .unwrap_or_else(|| "0".to_string())
    };

    loop {
        match reader.read_event() {
            Ok(Event::Start(event)) => {
                depth += 1;
                if skip_until.is_some() {
                    continue;
                }
                let local_name = event.local_name();
                let local = local_name.as_ref();
                match local {
                    "abstractNum" => {
                        let id = attribute_value(&event, "abstractNumId").unwrap_or_default();
                        if id.is_empty()
                            || (abstract_levels.len() >= WORD_MAX_NUMBERING_DEFS
                                && !abstract_levels.contains_key(&id))
                        {
                            if !id.is_empty() {
                                truncated = true;
                            }
                            skip_until = Some(depth);
                            continue;
                        }
                        abstract_levels.entry(id.clone()).or_default();
                        current_abstract = Some(id);
                        current_num = None;
                        current_level = None;
                    }
                    "num" => {
                        let id = attribute_value(&event, "numId").unwrap_or_default();
                        if id.is_empty() || id == "0" {
                            skip_until = Some(depth);
                            continue;
                        }
                        if num_defs.len() >= WORD_MAX_NUMBERING_DEFS && !num_defs.contains_key(&id)
                        {
                            truncated = true;
                            skip_until = Some(depth);
                            continue;
                        }
                        num_defs
                            .entry(id.clone())
                            .or_insert((None, BTreeMap::new()));
                        current_num = Some(id);
                        current_abstract = None;
                        current_level = None;
                    }
                    "abstractNumId" if current_num.is_some() => {
                        if let Some(value) = attribute_value(&event, "val")
                            && let Some(num_id) = &current_num
                            && let Some(definition) = num_defs.get_mut(num_id)
                        {
                            definition.0 = Some(value);
                        }
                    }
                    "lvl" if current_abstract.is_some() || current_num.is_some() => {
                        let ilvl = valid_ilvl(&event);
                        current_level = Some((ilvl, WordNumberingLevel::default()));
                    }
                    "numFmt" if current_level.is_some() => {
                        if let Some((_, level)) = current_level.as_mut()
                            && let Some(value) = attribute_value(&event, "val")
                        {
                            level.num_format =
                                Some(bounded_string(&value, WORD_MAX_METADATA_VALUE_CHARS));
                        }
                    }
                    "lvlText" if current_level.is_some() => {
                        if let Some((_, level)) = current_level.as_mut()
                            && let Some(value) = attribute_value(&event, "val")
                        {
                            level.level_text =
                                Some(bounded_string(&value, WORD_MAX_METADATA_VALUE_CHARS));
                        }
                    }
                    "start" if current_level.is_some() => {
                        if let Some((_, level)) = current_level.as_mut()
                            && let Some(value) = attribute_value(&event, "val")
                        {
                            level.start =
                                Some(bounded_string(&value, WORD_MAX_METADATA_VALUE_CHARS));
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::Empty(event)) => {
                if skip_until.is_some() {
                    continue;
                }
                let local_name = event.local_name();
                let local = local_name.as_ref();
                match local {
                    "abstractNum" => {
                        let id = attribute_value(&event, "abstractNumId").unwrap_or_default();
                        if !id.is_empty()
                            && (abstract_levels.len() < WORD_MAX_NUMBERING_DEFS
                                || abstract_levels.contains_key(&id))
                        {
                            abstract_levels.entry(id).or_default();
                        } else if !id.is_empty() {
                            truncated = true;
                        }
                    }
                    "num" => {
                        let id = attribute_value(&event, "numId").unwrap_or_default();
                        if !id.is_empty()
                            && id != "0"
                            && (num_defs.len() < WORD_MAX_NUMBERING_DEFS
                                || num_defs.contains_key(&id))
                        {
                            num_defs.entry(id).or_insert((None, BTreeMap::new()));
                        } else if !id.is_empty() && id != "0" {
                            truncated = true;
                        }
                    }
                    "abstractNumId" if current_num.is_some() => {
                        if let Some(value) = attribute_value(&event, "val")
                            && let Some(num_id) = &current_num
                            && let Some(definition) = num_defs.get_mut(num_id)
                        {
                            definition.0 = Some(value);
                        }
                    }
                    "lvl" if current_abstract.is_some() || current_num.is_some() => {
                        let ilvl = valid_ilvl(&event);
                        let level = WordNumberingLevel::default();
                        if let Some(abstract_id) = &current_abstract {
                            if let Some(levels) = abstract_levels.get_mut(abstract_id) {
                                if levels.len() < WORD_MAX_NUMBERING_LEVELS
                                    || levels.contains_key(&ilvl)
                                {
                                    levels.insert(ilvl, level);
                                } else {
                                    truncated = true;
                                }
                            }
                        } else if let Some(num_id) = &current_num
                            && let Some(definition) = num_defs.get_mut(num_id)
                        {
                            if definition.1.len() < WORD_MAX_NUMBERING_LEVELS
                                || definition.1.contains_key(&ilvl)
                            {
                                definition.1.insert(ilvl, level);
                            } else {
                                truncated = true;
                            }
                        }
                    }
                    "numFmt" if current_level.is_some() => {
                        if let Some((_, level)) = current_level.as_mut()
                            && let Some(value) = attribute_value(&event, "val")
                        {
                            level.num_format =
                                Some(bounded_string(&value, WORD_MAX_METADATA_VALUE_CHARS));
                        }
                    }
                    "lvlText" if current_level.is_some() => {
                        if let Some((_, level)) = current_level.as_mut()
                            && let Some(value) = attribute_value(&event, "val")
                        {
                            level.level_text =
                                Some(bounded_string(&value, WORD_MAX_METADATA_VALUE_CHARS));
                        }
                    }
                    "start" if current_level.is_some() => {
                        if let Some((_, level)) = current_level.as_mut()
                            && let Some(value) = attribute_value(&event, "val")
                        {
                            level.start =
                                Some(bounded_string(&value, WORD_MAX_METADATA_VALUE_CHARS));
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::End(event)) => {
                if let Some(at) = skip_until {
                    if at == depth {
                        skip_until = None;
                        current_abstract = None;
                        current_num = None;
                        current_level = None;
                    }
                    depth = depth.saturating_sub(1);
                    continue;
                }
                let local_name = event.local_name();
                let local = local_name.as_ref();
                match local {
                    "lvl" => {
                        if let Some((ilvl, level)) = current_level.take() {
                            if let Some(abstract_id) = &current_abstract {
                                if let Some(levels) = abstract_levels.get_mut(abstract_id) {
                                    if levels.len() < WORD_MAX_NUMBERING_LEVELS
                                        || levels.contains_key(&ilvl)
                                    {
                                        levels.insert(ilvl, level);
                                    } else {
                                        truncated = true;
                                    }
                                }
                            } else if let Some(num_id) = &current_num
                                && let Some(definition) = num_defs.get_mut(num_id)
                            {
                                if definition.1.len() < WORD_MAX_NUMBERING_LEVELS
                                    || definition.1.contains_key(&ilvl)
                                {
                                    definition.1.insert(ilvl, level);
                                } else {
                                    truncated = true;
                                }
                            }
                        }
                    }
                    "abstractNum" => {
                        current_abstract = None;
                        current_level = None;
                    }
                    "num" => {
                        current_num = None;
                        current_level = None;
                    }
                    _ => {}
                }
                depth = depth.saturating_sub(1);
            }
            Ok(Event::Eof) => break,
            Ok(_) => {}
            Err(error) => return Err(error.to_string()),
        }
    }

    let mut numbering = WordNumbering::default();
    for (num_id, (abstract_id, overrides)) in num_defs {
        let mut levels = abstract_id
            .and_then(|abstract_id| abstract_levels.get(&abstract_id).cloned())
            .unwrap_or_default();
        for (ilvl, override_level) in overrides {
            if levels.len() >= WORD_MAX_NUMBERING_LEVELS && !levels.contains_key(&ilvl) {
                truncated = true;
                continue;
            }
            let entry = levels.entry(ilvl).or_default();
            if override_level.num_format.is_some() {
                entry.num_format = override_level.num_format;
            }
            if override_level.level_text.is_some() {
                entry.level_text = override_level.level_text;
            }
            if override_level.start.is_some() {
                entry.start = override_level.start;
            }
        }
        for (ilvl, level) in levels {
            if numbering.levels.len() >= WORD_MAX_NUMBERING_RESOLVED {
                truncated = true;
                break;
            }
            numbering
                .levels
                .insert(word_numbering_level_key(&num_id, &ilvl), level);
        }
    }
    Ok((numbering, truncated))
}

#[derive(Debug, Clone)]
struct WordRelationship {
    target: String,
    kind: String,
    external: bool,
}

#[derive(Debug, Default, Clone)]
struct WordRelationships {
    entries: BTreeMap<String, WordRelationship>,
    truncated: bool,
}

impl WordRelationships {
    fn internal_target(&self, id: &str) -> Option<&str> {
        self.entries
            .get(id)
            .filter(|relationship| !relationship.external)
            .map(|relationship| relationship.target.as_str())
    }

    fn any_target(&self, id: &str) -> Option<&str> {
        self.entries
            .get(id)
            .map(|relationship| relationship.target.as_str())
    }

    fn target_by_kind_suffix(&self, suffix: &str) -> Option<&str> {
        self.entries
            .values()
            .find(|relationship| !relationship.external && relationship.kind.ends_with(suffix))
            .map(|relationship| relationship.target.as_str())
    }

    fn has_truncated(&self) -> bool {
        self.truncated
    }
}

fn parse_word_part_relationships(
    package: &Package<'_>,
    part: &str,
) -> std::result::Result<WordRelationships, String> {
    let rels_name = part_rels_name(part);
    if !package.contains(&rels_name) {
        return Ok(WordRelationships::default());
    }
    let xml = package.read_text(&rels_name)?;
    let parsed = relationships_full(&xml)?;
    let base = part_directory(part);
    let mut result = WordRelationships::default();
    for relationship in parsed {
        if result.entries.len() >= MAX_RELATIONSHIPS {
            result.truncated = true;
            break;
        }
        let target = if relationship.external {
            relationship.target
        } else {
            resolve_part_path(base, &relationship.target)
        };
        result.entries.insert(
            relationship.id,
            WordRelationship {
                target,
                kind: relationship.kind,
                external: relationship.external,
            },
        );
    }
    Ok(result)
}

#[derive(Debug, Default, Clone)]
struct WordSection {
    header_refs: BTreeMap<String, String>,
    footer_refs: BTreeMap<String, String>,
    page_size: Option<String>,
}

fn parse_word_sections(
    xml: &str,
    relationships: &WordRelationships,
) -> std::result::Result<(Vec<WordSection>, bool), String> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);
    let mut sections: Vec<WordSection> = Vec::new();
    let mut truncated = false;
    let mut depth = 0usize;
    let mut skip_until: Option<usize> = None;
    let mut section_depth: Option<usize> = None;
    let mut current: Option<WordSection> = None;

    loop {
        match reader.read_event() {
            Ok(Event::Start(event)) => {
                depth += 1;
                if skip_until.is_some() {
                    continue;
                }
                let local_name = event.local_name();
                let local = local_name.as_ref();
                if local == "sectPr" && section_depth.is_none() {
                    if sections.len() >= WORD_MAX_SECTIONS {
                        truncated = true;
                        skip_until = Some(depth);
                        continue;
                    }
                    section_depth = Some(depth);
                    current = Some(WordSection::default());
                    continue;
                }
                if section_depth.is_none() {
                    continue;
                }
                match local {
                    "headerReference" | "footerReference" => {
                        let kind = attribute_value(&event, "type")
                            .filter(|value| !value.is_empty())
                            .unwrap_or_else(|| "default".to_string());
                        let id = relationship_id(&event)?;
                        if let Some(id) = id
                            && let Some(target) = relationships.internal_target(&id)
                            && let Some(section) = current.as_mut()
                        {
                            let map = if local == "headerReference" {
                                &mut section.header_refs
                            } else {
                                &mut section.footer_refs
                            };
                            if map.len() < WORD_MAX_SECTION_REFS {
                                map.insert(kind, target.to_string());
                            }
                        }
                    }
                    "pgSz" => {
                        if let Some(section) = current.as_mut()
                            && section.page_size.is_none()
                            && let (Some(width), Some(height)) =
                                (attribute_value(&event, "w"), attribute_value(&event, "h"))
                        {
                            let width = width.trim();
                            let height = height.trim();
                            if !width.is_empty() && !height.is_empty() {
                                section.page_size = Some(format!(
                                    "{}x{}",
                                    bounded_string(width, 64),
                                    bounded_string(height, 64)
                                ));
                            }
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::Empty(event)) => {
                if skip_until.is_some() {
                    continue;
                }
                let local_name = event.local_name();
                let local = local_name.as_ref();
                if local == "sectPr" && section_depth.is_none() {
                    if sections.len() < WORD_MAX_SECTIONS {
                        sections.push(WordSection::default());
                    } else {
                        truncated = true;
                    }
                    continue;
                }
                if section_depth.is_none() {
                    continue;
                }
                match local {
                    "headerReference" | "footerReference" => {
                        let kind = attribute_value(&event, "type")
                            .filter(|value| !value.is_empty())
                            .unwrap_or_else(|| "default".to_string());
                        let id = relationship_id(&event)?;
                        if let Some(id) = id
                            && let Some(target) = relationships.internal_target(&id)
                            && let Some(section) = current.as_mut()
                        {
                            let map = if local == "headerReference" {
                                &mut section.header_refs
                            } else {
                                &mut section.footer_refs
                            };
                            if map.len() < WORD_MAX_SECTION_REFS {
                                map.insert(kind, target.to_string());
                            }
                        }
                    }
                    "pgSz" => {
                        if let Some(section) = current.as_mut()
                            && section.page_size.is_none()
                            && let (Some(width), Some(height)) =
                                (attribute_value(&event, "w"), attribute_value(&event, "h"))
                        {
                            let width = width.trim();
                            let height = height.trim();
                            if !width.is_empty() && !height.is_empty() {
                                section.page_size = Some(format!(
                                    "{}x{}",
                                    bounded_string(width, 64),
                                    bounded_string(height, 64)
                                ));
                            }
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::End(_)) => {
                if let Some(at) = skip_until {
                    if at == depth {
                        skip_until = None;
                    }
                    depth = depth.saturating_sub(1);
                    continue;
                }
                if section_depth == Some(depth) {
                    if let Some(section) = current.take() {
                        if sections.len() < WORD_MAX_SECTIONS {
                            sections.push(section);
                        } else {
                            truncated = true;
                        }
                    }
                    section_depth = None;
                }
                depth = depth.saturating_sub(1);
            }
            Ok(Event::Eof) => break,
            Ok(_) => {}
            Err(error) => return Err(error.to_string()),
        }
    }
    Ok((sections, truncated))
}

#[derive(Debug, Default, Clone)]
struct WordResources {
    theme: WordTheme,
    styles: WordStyles,
    numbering: WordNumbering,
}

fn word_style_format_summary(style: &WordStyleResolved, numbering: &WordNumbering) -> String {
    let mut tags: BTreeSet<String> = BTreeSet::new();
    tags.extend(style.run_tags.iter().cloned());
    tags.extend(style.paragraph_tags.iter().cloned());
    if let Some(level) = &style.outline_level {
        tags.insert(format!("outline-level:{level}"));
    }
    if let Some((num_id, ilvl)) = &style.numbering
        && let Some(level) = numbering.level(num_id, ilvl)
    {
        if let Some(num_format) = &level.num_format {
            tags.insert(format!("numbering-format:{num_format}"));
        }
        if let Some(level_text) = &level.level_text {
            tags.insert(format!("numbering-text:{level_text}"));
        }
    }
    bounded_string(
        &tags.into_iter().collect::<Vec<_>>().join(";"),
        WORD_MAX_METADATA_VALUE_CHARS,
    )
}

fn add_word_resource_metadata(
    metadata: &mut BTreeMap<String, String>,
    theme: &WordTheme,
    styles: &WordStyles,
    numbering: &WordNumbering,
    sections: &[WordSection],
) {
    for (key, value) in &theme.fonts {
        metadata.insert(format!("theme/font/{key}"), value.clone());
    }
    for (key, value) in &theme.colors {
        metadata.insert(format!("theme/color/{key}"), value.clone());
    }
    for (id, style) in &styles.styles {
        if !style.name.is_empty() {
            metadata.insert(format!("style/{id}/name"), style.name.clone());
        }
        if let Some(kind) = &style.kind {
            metadata.insert(format!("style/{id}/type"), kind.clone());
        }
        if let Some(based_on) = &style.based_on {
            metadata.insert(format!("style/{id}/based-on"), based_on.clone());
        }
        if let Some(outline) = &style.outline_level {
            metadata.insert(format!("style/{id}/outline-level"), outline.clone());
        }
        if let Some((num_id, ilvl)) = &style.numbering {
            metadata.insert(format!("style/{id}/numbering"), format!("{num_id}/{ilvl}"));
        }
        let summary = word_style_format_summary(style, numbering);
        if !summary.is_empty() {
            metadata.insert(format!("style/{id}/format"), summary);
        }
    }
    for (key, level) in &numbering.levels {
        let base = format!("numbering/{key}");
        if let Some(value) = &level.num_format {
            metadata.insert(format!("{base}/format"), value.clone());
        }
        if let Some(value) = &level.level_text {
            metadata.insert(format!("{base}/text"), value.clone());
        }
        if let Some(value) = &level.start {
            metadata.insert(format!("{base}/start"), value.clone());
        }
    }
    if !sections.is_empty() {
        metadata.insert("sections/count".to_string(), sections.len().to_string());
    }
    for (index, section) in sections.iter().enumerate() {
        for (kind, target) in &section.header_refs {
            metadata.insert(
                format!("section[{}]/header/{kind}", index + 1),
                target.clone(),
            );
        }
        for (kind, target) in &section.footer_refs {
            metadata.insert(
                format!("section[{}]/footer/{kind}", index + 1),
                target.clone(),
            );
        }
        if let Some(page_size) = &section.page_size {
            metadata.insert(
                format!("section[{}]/page-size", index + 1),
                page_size.clone(),
            );
        }
    }
}

fn add_word_hyperlink_metadata(
    metadata: &mut BTreeMap<String, String>,
    links: &[WordLink],
    truncated: &mut bool,
) {
    for (index, link) in links.iter().enumerate() {
        if index >= WORD_MAX_HYPERLINKS {
            *truncated = true;
            break;
        }
        metadata.insert(
            format!("hyperlink[{}]/target", index + 1),
            bounded_string(&link.target, WORD_MAX_METADATA_VALUE_CHARS),
        );
        if !link.text.is_empty() {
            metadata.insert(
                format!("hyperlink[{}]/text", index + 1),
                bounded_string(&link.text, WORD_MAX_METADATA_VALUE_CHARS),
            );
        }
    }
}

/// Compares two DOCX packages at paragraph/table granularity instead of
/// flattening the whole body into one text blob.
pub fn compare_docx_documents_with_budget(
    left: &[u8],
    right: &[u8],
    max_blocks: usize,
    max_table_rows: usize,
    budget: Arc<ResourceBudget>,
    max_entry_bytes: u64,
) -> std::result::Result<DocumentDiff, String> {
    let (left_result, right_result) = crate::parallel::join(
        || -> std::result::Result<(ParsedDocx, MediaHashes, bool), String> {
            let package = Package::with_limits(left, Some(budget.clone()), max_entry_bytes)?;
            let parsed = parse_docx(&package, max_blocks, max_table_rows)?;
            let (media, incomplete) = media_hashes(&package, "word/media/")?;
            Ok((parsed, media, incomplete))
        },
        || -> std::result::Result<(ParsedDocx, MediaHashes, bool), String> {
            let package = Package::with_limits(right, Some(budget.clone()), max_entry_bytes)?;
            let parsed = parse_docx(&package, max_blocks, max_table_rows)?;
            let (media, incomplete) = media_hashes(&package, "word/media/")?;
            Ok((parsed, media, incomplete))
        },
    );
    let (left_doc, left_media, left_incomplete) = left_result?;
    let (right_doc, right_media, right_incomplete) = right_result?;
    let blocks = compare_blocks(&left_doc.blocks, &right_doc.blocks);
    let tables = compare_docx_tables(&left_doc.tables, &right_doc.tables, max_table_rows);
    let media = compare_media_maps(&left_media, &right_media, "image");
    let metadata = compare_metadata(&left_doc.metadata, &right_doc.metadata);
    Ok(DocumentDiff {
        format: "docx".to_string(),
        left_pages: None,
        right_pages: None,
        metadata,
        blocks,
        tables,
        media,
        visual: None,
        truncated: left_doc.truncated || right_doc.truncated,
        input_truncated: left_incomplete || right_incomplete,
    })
}

struct WordPartSource {
    name: String,
    prefix: String,
    entries: Option<WordPartEntries>,
}

#[derive(Clone, Copy)]
struct WordPartEntries {
    tag: &'static str,
    skip_special_notes: bool,
}

fn parse_docx(
    package: &Package<'_>,
    max_blocks: usize,
    max_table_rows: usize,
) -> std::result::Result<ParsedDocx, String> {
    if !package.contains("word/document.xml") {
        return Err("DOCX has no word/document.xml".to_string());
    }
    let document_xml = package.read_text("word/document.xml")?;
    let document_relationships = parse_word_part_relationships(package, "word/document.xml")?;
    let mut resource_truncated = document_relationships.has_truncated();
    let theme_part = document_relationships
        .target_by_kind_suffix("/theme")
        .map(str::to_string)
        .filter(|name| package.contains(name))
        .or_else(|| {
            package
                .contains("word/theme/theme1.xml")
                .then(|| "word/theme/theme1.xml".to_string())
        });
    let (theme, theme_truncated) = if let Some(part) = theme_part {
        let xml = package.read_text(&part)?;
        parse_word_theme(&xml)?
    } else {
        (WordTheme::default(), false)
    };
    resource_truncated |= theme_truncated;
    let (styles, styles_truncated) = if package.contains("word/styles.xml") {
        let xml = package.read_text("word/styles.xml")?;
        parse_word_styles(&xml, &theme)?
    } else {
        (WordStyles::default(), false)
    };
    resource_truncated |= styles_truncated;
    let (numbering, numbering_truncated) = if package.contains("word/numbering.xml") {
        let xml = package.read_text("word/numbering.xml")?;
        parse_word_numbering(&xml)?
    } else {
        (WordNumbering::default(), false)
    };
    resource_truncated |= numbering_truncated;
    let (sections, sections_truncated) =
        parse_word_sections(&document_xml, &document_relationships)?;
    resource_truncated |= sections_truncated;
    let resources = WordResources {
        theme,
        styles,
        numbering,
    };

    let mut parsed = ParsedDocx::default();
    let mut all_links: Vec<WordLink> = Vec::new();
    let part = parse_word_part_with_entries(
        &document_xml,
        "body",
        None,
        max_blocks,
        max_table_rows,
        &resources,
        &document_relationships,
    )?;
    parsed.blocks.extend(part.blocks);
    parsed.tables.extend(part.tables);
    all_links.extend(part.links);
    parsed.truncated |= part.truncated;

    let mut parts: Vec<WordPartSource> = Vec::new();
    for (prefix, label) in [("word/header", "header"), ("word/footer", "footer")] {
        let mut numbered = numbered_parts(&package.names, prefix, ".xml");
        numbered.sort_by_key(|(number, _)| *number);
        let mut position = 0usize;
        let mut seen: BTreeSet<String> = BTreeSet::new();
        for (_, name) in numbered {
            if !seen.insert(name.clone()) {
                continue;
            }
            position += 1;
            parts.push(WordPartSource {
                name,
                prefix: format!("{label}[{position}]"),
                entries: None,
            });
        }
        let mut extras: Vec<String> = sections
            .iter()
            .flat_map(|section| {
                let references = if label == "header" {
                    &section.header_refs
                } else {
                    &section.footer_refs
                };
                references.values().cloned()
            })
            .filter(|name| package.contains(name) && !seen.contains(name.as_str()))
            .collect();
        extras.sort();
        extras.dedup();
        for name in extras {
            if !seen.insert(name.clone()) {
                continue;
            }
            position += 1;
            parts.push(WordPartSource {
                name,
                prefix: format!("{label}[{position}]"),
                entries: None,
            });
        }
    }
    for (name, label, entry_tag, skip_special_notes) in [
        ("word/footnotes.xml", "footnote", "footnote", true),
        ("word/endnotes.xml", "endnote", "endnote", true),
        ("word/comments.xml", "comment", "comment", false),
    ] {
        if package.contains(name) {
            parts.push(WordPartSource {
                name: name.to_string(),
                prefix: label.to_string(),
                entries: Some(WordPartEntries {
                    tag: entry_tag,
                    skip_special_notes,
                }),
            });
        }
    }

    for part_source in parts {
        if parsed.truncated {
            break;
        }
        let xml = package.read_text(&part_source.name)?;
        let relationships = parse_word_part_relationships(package, &part_source.name)?;
        resource_truncated |= relationships.has_truncated();
        let remaining = max_blocks.saturating_sub(parsed.blocks.len());
        let part = match part_source.entries {
            Some(entries) => parse_word_entries_part(
                &xml,
                &part_source.prefix,
                entries.tag,
                entries.skip_special_notes,
                remaining,
                max_table_rows,
                &resources,
                &relationships,
            )?,
            None => parse_word_part_with_entries(
                &xml,
                &part_source.prefix,
                None,
                remaining,
                max_table_rows,
                &resources,
                &relationships,
            )?,
        };
        parsed.blocks.extend(part.blocks);
        parsed.tables.extend(part.tables);
        all_links.extend(part.links);
        parsed.truncated |= part.truncated;
    }
    parsed.truncated |= resource_truncated;
    add_word_resource_metadata(
        &mut parsed.metadata,
        &resources.theme,
        &resources.styles,
        &resources.numbering,
        &sections,
    );
    add_word_hyperlink_metadata(&mut parsed.metadata, &all_links, &mut parsed.truncated);
    Ok(parsed)
}

#[allow(clippy::too_many_arguments)]
fn parse_word_entries_part(
    xml: &str,
    prefix: &str,
    entry_tag: &str,
    skip_special_notes: bool,
    max_blocks: usize,
    max_table_rows: usize,
    resources: &WordResources,
    relationships: &WordRelationships,
) -> std::result::Result<ParsedPart, String> {
    parse_word_part_with_entries(
        xml,
        prefix,
        Some(WordEntryRules {
            tag: entry_tag,
            skip_special_notes,
        }),
        max_blocks,
        max_table_rows,
        resources,
        relationships,
    )
}

#[derive(Clone, Copy)]
struct WordEntryRules<'a> {
    tag: &'a str,
    skip_special_notes: bool,
}

fn is_special_note_type(value: &str) -> bool {
    ["separator", "continuationSeparator", "continuationNotice"]
        .iter()
        .any(|special| value.eq_ignore_ascii_case(special))
}

fn is_ignored_word_subtree(local_name: &str) -> bool {
    // Tracked deletions/moves are not part of the final document text, old
    // property snapshots in revision elements are not current formatting, and
    // mc:Fallback duplicates the mc:Choice content in modern Word files.
    matches!(
        local_name,
        "del"
            | "moveFrom"
            | "rPrChange"
            | "pPrChange"
            | "tblPrChange"
            | "trPrChange"
            | "tcPrChange"
            | "sectPrChange"
            | "tblGridChange"
            | "numberingChange"
            | "Fallback"
    )
}

fn parse_word_part_with_entries(
    xml: &str,
    prefix: &str,
    entries: Option<WordEntryRules<'_>>,
    max_blocks: usize,
    max_table_rows: usize,
    resources: &WordResources,
    relationships: &WordRelationships,
) -> std::result::Result<ParsedPart, String> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut table_truncated = false;
    let mut parsed = ParsedPart::default();
    let mut paragraph_index = 0usize;
    let mut table_index = 0usize;
    let mut current_prefix = prefix.to_string();
    let mut entry_ordinal = 0usize;
    let mut depth = 0usize;
    let mut skip_until: Option<usize> = None;
    let mut paragraph_depth = 0usize;
    let mut in_text = false;
    let mut in_table = false;
    let mut table_depth = 0usize;
    let mut in_cell = false;
    let mut in_paragraph_props = false;
    let mut in_run_props = false;
    let mut in_numbering_props = false;
    let mut in_tabs_definition = false;
    let mut current_text = String::new();
    let mut current_kind = "paragraph".to_string();
    let mut current_style = String::new();
    let mut current_format: BTreeSet<String> = BTreeSet::new();
    let mut current_run_format: BTreeSet<String> = BTreeSet::new();
    let mut current_num_id: Option<String> = None;
    let mut current_ilvl: Option<String> = None;
    let mut hyperlink_depth = 0usize;
    let mut active_link: Option<WordLink> = None;
    let mut current_link_tags: BTreeSet<String> = BTreeSet::new();
    let mut table_rows: Vec<Vec<String>> = Vec::new();
    let mut row: Vec<String> = Vec::new();
    let mut cell = String::new();

    loop {
        match reader.read_event() {
            Ok(Event::Start(event)) => {
                depth += 1;
                if skip_until.is_some() {
                    continue;
                }
                let local = event.local_name();
                let local_name = local.as_ref();
                if is_ignored_word_subtree(local_name) {
                    skip_until = Some(depth);
                    continue;
                }
                if let Some(rules) = entries
                    && !in_table
                    && paragraph_depth == 0
                    && local_name == rules.tag
                {
                    entry_ordinal += 1;
                    if rules.skip_special_notes
                        && attribute_value(&event, "type")
                            .is_some_and(|value| is_special_note_type(&value))
                    {
                        skip_until = Some(depth);
                        continue;
                    }
                    let id = attribute_value(&event, "id")
                        .filter(|value| !value.is_empty())
                        .unwrap_or_else(|| entry_ordinal.to_string());
                    current_prefix = format!("{prefix}[{id}]");
                    paragraph_index = 0;
                    table_index = 0;
                    continue;
                }
                match local_name {
                    "tbl" => {
                        if in_table {
                            table_depth += 1;
                            push_word_separator(&mut cell, '\n');
                        } else {
                            in_table = true;
                            table_depth = 1;
                            in_cell = false;
                            table_rows.clear();
                            row.clear();
                            cell.clear();
                        }
                    }
                    "tr" if in_table => {
                        if table_depth == 1 {
                            row.clear();
                        } else {
                            push_word_separator(&mut cell, '\n');
                        }
                    }
                    "tc" if in_table => {
                        if table_depth == 1 {
                            cell.clear();
                            in_cell = true;
                        } else {
                            push_word_separator(&mut cell, '\t');
                        }
                    }
                    "p" if !in_table => {
                        if paragraph_depth == 0 {
                            current_text.clear();
                            current_kind = "paragraph".to_string();
                            current_style.clear();
                            current_format.clear();
                            current_run_format.clear();
                            current_num_id = None;
                            current_ilvl = None;
                            hyperlink_depth = 0;
                            active_link = None;
                            current_link_tags.clear();
                            in_paragraph_props = false;
                            in_run_props = false;
                            in_numbering_props = false;
                            in_tabs_definition = false;
                        } else {
                            // A text box inside a paragraph contains its own
                            // w:p elements. Keep the outer paragraph instead
                            // of resetting or prematurely flushing its text.
                            push_word_separator(&mut current_text, '\n');
                        }
                        paragraph_depth += 1;
                    }
                    "pPr" if !in_table => in_paragraph_props = true,
                    "tabs" => in_tabs_definition = true,
                    "pStyle" if !in_table && paragraph_depth == 1 => {
                        if let Some(value) = attribute_value(&event, "val") {
                            current_style = value;
                        }
                    }
                    "numPr" if !in_table && paragraph_depth == 1 => {
                        current_kind = "list-item".to_string();
                        in_numbering_props = true;
                    }
                    "numId" | "ilvl" if !in_table && paragraph_depth == 1 && in_numbering_props => {
                        apply_list_property(local_name, &event, &mut current_format);
                        if let Some(value) = attribute_value(&event, "val") {
                            if local_name == "numId" {
                                current_num_id = Some(value);
                            } else {
                                current_ilvl = Some(value);
                            }
                        }
                    }
                    "outlineLvl" if !in_table && paragraph_depth == 1 => {
                        apply_outline_level(&event, &mut current_kind, &mut current_format);
                    }
                    "hyperlink" => {
                        hyperlink_depth += 1;
                        if let Some(rel_id) = relationship_id(&event)?
                            && let Some(target) = relationships.any_target(&rel_id)
                        {
                            let tag_target = bounded_string(target, WORD_MAX_HYPERLINK_TAG_CHARS);
                            if current_link_tags.len() < 16 {
                                current_link_tags.insert(format!("link:{tag_target}"));
                            }
                            active_link = Some(WordLink {
                                target: bounded_string(target, WORD_MAX_METADATA_VALUE_CHARS),
                                text: String::new(),
                            });
                        }
                    }
                    "r" if !in_table => {
                        current_run_format.clear();
                    }
                    "rPr" if !in_table => {
                        // w:pPr/w:rPr formats the paragraph mark, not the
                        // paragraph's runs.
                        if !in_paragraph_props {
                            in_run_props = true;
                            current_run_format.clear();
                        }
                    }
                    "spacing" | "ind" if !in_run_props && !in_table && paragraph_depth == 1 => {
                        apply_paragraph_property(local_name, &event, &mut current_format)
                    }
                    "jc" | "keepNext" | "keepLines" | "pageBreakBefore" | "widowControl"
                        if !in_run_props && !in_table && paragraph_depth == 1 =>
                    {
                        apply_paragraph_property(local_name, &event, &mut current_format)
                    }
                    local if in_run_props && !in_table => apply_run_property(
                        local,
                        &event,
                        &mut current_run_format,
                        Some(&resources.theme),
                    ),
                    "t" => in_text = true,
                    "tab" | "br" | "cr" if !in_tabs_definition => {
                        if !in_table {
                            push_break(&mut current_text, local_name);
                        } else if in_cell {
                            push_break(&mut cell, local_name);
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::Empty(event)) => {
                if skip_until.is_some() {
                    continue;
                }
                let local = event.local_name();
                let local_name = local.as_ref();
                match local_name {
                    "pStyle" if !in_table && paragraph_depth == 1 => {
                        if let Some(value) = attribute_value(&event, "val") {
                            current_style = value;
                        }
                    }
                    "numPr" if !in_table && paragraph_depth == 1 => {
                        current_kind = "list-item".to_string();
                    }
                    "numId" | "ilvl" if !in_table && paragraph_depth == 1 && in_numbering_props => {
                        apply_list_property(local_name, &event, &mut current_format);
                        if let Some(value) = attribute_value(&event, "val") {
                            if local_name == "numId" {
                                current_num_id = Some(value);
                            } else {
                                current_ilvl = Some(value);
                            }
                        }
                    }
                    "outlineLvl" if !in_table && paragraph_depth == 1 => {
                        apply_outline_level(&event, &mut current_kind, &mut current_format);
                    }
                    "hyperlink" => {
                        if let Some(rel_id) = relationship_id(&event)?
                            && let Some(target) = relationships.any_target(&rel_id)
                        {
                            let tag_target = bounded_string(target, WORD_MAX_HYPERLINK_TAG_CHARS);
                            if current_link_tags.len() < 16 {
                                current_link_tags.insert(format!("link:{tag_target}"));
                            }
                            if parsed.links.len() < WORD_MAX_HYPERLINKS {
                                parsed.links.push(WordLink {
                                    target: bounded_string(target, WORD_MAX_METADATA_VALUE_CHARS),
                                    text: String::new(),
                                });
                            } else {
                                parsed.truncated = true;
                            }
                        }
                    }
                    "spacing" | "ind" if !in_run_props && !in_table && paragraph_depth == 1 => {
                        apply_paragraph_property(local_name, &event, &mut current_format)
                    }
                    "jc" | "keepNext" | "keepLines" | "pageBreakBefore" | "widowControl"
                        if !in_run_props && !in_table && paragraph_depth == 1 =>
                    {
                        apply_paragraph_property(local_name, &event, &mut current_format)
                    }
                    local if in_run_props && !in_table => apply_run_property(
                        local,
                        &event,
                        &mut current_run_format,
                        Some(&resources.theme),
                    ),
                    "tab" | "br" | "cr" if !in_tabs_definition => {
                        if !in_table {
                            push_break(&mut current_text, local_name);
                        } else if in_cell {
                            push_break(&mut cell, local_name);
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::Text(event)) if in_text => {
                if skip_until.is_some() {
                    continue;
                }
                let value = event.xml_content(XmlVersion::Implicit1_0);
                if in_table {
                    if in_cell {
                        cell.push_str(&value);
                    }
                } else {
                    current_text.push_str(&value);
                }
                if let Some(link) = active_link.as_mut() {
                    bounded_push_chars(&mut link.text, &value, WORD_MAX_METADATA_VALUE_CHARS);
                }
            }
            Ok(Event::CData(event)) if in_text => {
                if skip_until.is_some() {
                    continue;
                }
                if in_table {
                    if in_cell {
                        cell.push_str(event.as_ref());
                    }
                } else {
                    current_text.push_str(event.as_ref());
                }
                if let Some(link) = active_link.as_mut() {
                    bounded_push_chars(
                        &mut link.text,
                        event.as_ref(),
                        WORD_MAX_METADATA_VALUE_CHARS,
                    );
                }
            }
            Ok(Event::GeneralRef(event)) if in_text => {
                if skip_until.is_some() {
                    continue;
                }
                let value = ofd_reference_text(&event);
                if in_table {
                    if in_cell {
                        cell.push_str(&value);
                    }
                } else {
                    current_text.push_str(&value);
                }
                if let Some(link) = active_link.as_mut() {
                    bounded_push_chars(&mut link.text, &value, WORD_MAX_METADATA_VALUE_CHARS);
                }
            }
            Ok(Event::End(event)) => {
                let local = event.local_name();
                let local_name = local.as_ref();
                if skip_until.is_some() {
                    if skip_until == Some(depth) {
                        skip_until = None;
                    }
                    depth = depth.saturating_sub(1);
                    continue;
                }
                if let Some(rules) = entries
                    && !in_table
                    && paragraph_depth == 0
                    && local_name == rules.tag
                {
                    current_prefix = prefix.to_string();
                    depth = depth.saturating_sub(1);
                    continue;
                }
                match local_name {
                    "rPr" if !in_table => in_run_props = false,
                    "pPr" if !in_table => in_paragraph_props = false,
                    "numPr" if !in_table => in_numbering_props = false,
                    "tabs" => in_tabs_definition = false,
                    "hyperlink" => {
                        hyperlink_depth = hyperlink_depth.saturating_sub(1);
                        if let Some(link) = active_link.take() {
                            if parsed.links.len() < WORD_MAX_HYPERLINKS {
                                parsed.links.push(WordLink {
                                    target: link.target,
                                    text: link.text.trim().to_string(),
                                });
                            } else {
                                parsed.truncated = true;
                            }
                        }
                    }
                    "r" if !in_table => {
                        current_format.extend(current_run_format.iter().cloned());
                        current_run_format.clear();
                        in_run_props = false;
                    }
                    "t" => in_text = false,
                    "tc" if in_table && table_depth == 1 => {
                        row.push(cell.trim().to_string());
                        in_cell = false;
                    }
                    "tr" if in_table && table_depth == 1 => {
                        if !row.is_empty() {
                            if table_rows.len() < max_table_rows {
                                table_rows.push(std::mem::take(&mut row));
                            } else {
                                row.clear();
                                table_truncated = true;
                            }
                        }
                    }
                    "tbl" if in_table => {
                        if table_depth > 1 {
                            table_depth -= 1;
                            push_word_separator(&mut cell, '\n');
                        } else {
                            in_table = false;
                            table_depth = 0;
                            table_index += 1;
                            parsed.truncated |= table_truncated;
                            table_truncated = false;
                            let path = format!("{current_prefix}/tbl[{table_index}]");
                            if !table_rows.is_empty() {
                                let columns = table_rows.iter().map(Vec::len).max().unwrap_or(0);
                                if parsed.blocks.len() < max_blocks {
                                    parsed.blocks.push(ParsedBlock {
                                        path: path.clone(),
                                        kind: "table".to_string(),
                                        text: format!(
                                            "table {} row(s) x {columns} column(s)",
                                            table_rows.len()
                                        ),
                                        style: None,
                                        position: None,
                                    });
                                } else {
                                    parsed.truncated = true;
                                }
                                parsed.tables.push(ParsedTableRows {
                                    path,
                                    rows: std::mem::take(&mut table_rows),
                                });
                            }
                        }
                    }
                    "p" if !in_table => {
                        if paragraph_depth > 1 {
                            paragraph_depth -= 1;
                            push_word_separator(&mut current_text, '\n');
                        } else if paragraph_depth == 1 {
                            paragraph_depth = 0;
                            let text = current_text.trim().to_string();
                            if !text.is_empty() {
                                paragraph_index += 1;
                                if parsed.blocks.len() < max_blocks {
                                    let resolved_style = if current_style.is_empty() {
                                        None
                                    } else {
                                        resources.styles.styles.get(&current_style)
                                    };
                                    let mut kind = if current_kind == "paragraph"
                                        && current_style.to_ascii_lowercase().contains("heading")
                                    {
                                        "heading".to_string()
                                    } else {
                                        current_kind.clone()
                                    };
                                    if let Some(style) = resolved_style
                                        && kind == "paragraph"
                                    {
                                        if style.outline_level.is_some()
                                            || style.name.to_ascii_lowercase().contains("heading")
                                        {
                                            kind = "heading".to_string();
                                        } else if style.numbering.is_some() {
                                            kind = "list-item".to_string();
                                        }
                                    }
                                    let mut format_tags = current_format.clone();
                                    format_tags.extend(current_link_tags.iter().cloned());
                                    let mut numbering_id = current_num_id.clone();
                                    let mut numbering_level = current_ilvl.clone();
                                    if let Some(style) = resolved_style {
                                        if !style.name.is_empty() {
                                            format_tags.insert(format!(
                                                "style-name:{}",
                                                bounded_string(&style.name, 256)
                                            ));
                                        }
                                        if let Some(outline) = &style.outline_level {
                                            format_tags.insert(format!("outline-level:{outline}"));
                                        }
                                        let summary =
                                            word_style_format_summary(style, &resources.numbering);
                                        if !summary.is_empty() {
                                            format_tags.insert(format!("style-format:{summary}"));
                                        }
                                        if numbering_id.is_none()
                                            && let Some((num_id, ilvl)) = &style.numbering
                                        {
                                            numbering_id = Some(num_id.clone());
                                            numbering_level = Some(ilvl.clone());
                                        }
                                    }
                                    if let Some(num_id) = numbering_id
                                        && num_id != "0"
                                    {
                                        let ilvl =
                                            numbering_level.unwrap_or_else(|| "0".to_string());
                                        if resolved_style.is_some() && current_num_id.is_none() {
                                            format_tags.insert(format!("num-id:{num_id}"));
                                            format_tags.insert(format!("list-level:{ilvl}"));
                                        }
                                        if let Some(level) =
                                            resources.numbering.level(&num_id, &ilvl)
                                        {
                                            if let Some(value) = &level.num_format {
                                                format_tags
                                                    .insert(format!("numbering-format:{value}"));
                                            }
                                            if let Some(value) = &level.level_text {
                                                format_tags
                                                    .insert(format!("numbering-text:{value}"));
                                            }
                                            if let Some(value) = &level.start {
                                                format_tags
                                                    .insert(format!("numbering-start:{value}"));
                                            }
                                        }
                                    }
                                    let mut style_parts = Vec::new();
                                    if !current_style.is_empty() {
                                        style_parts.push(format!("style={current_style}"));
                                    }
                                    style_parts.extend(format_tags.iter().cloned());
                                    let style =
                                        (!style_parts.is_empty()).then(|| style_parts.join(";"));
                                    parsed.blocks.push(ParsedBlock {
                                        path: format!("{current_prefix}/p[{paragraph_index}]"),
                                        kind,
                                        text,
                                        style,
                                        position: None,
                                    });
                                } else {
                                    parsed.truncated = true;
                                }
                            }
                            current_num_id = None;
                            current_ilvl = None;
                            current_link_tags.clear();
                        }
                    }
                    "p" if in_table && in_cell && !cell.ends_with('\n') => {
                        cell.push('\n');
                    }
                    _ => {}
                }
                depth = depth.saturating_sub(1);
            }
            Ok(Event::Eof) => break,
            Ok(_) => {}
            Err(error) => return Err(error.to_string()),
        }
    }
    Ok(parsed)
}

fn push_word_separator(target: &mut String, separator: char) {
    if target.is_empty() {
        return;
    }
    match target.chars().last() {
        Some(last) if last == separator => {}
        Some('\n' | '\t') if matches!(separator, '\n' | '\t') => {}
        _ => target.push(separator),
    }
}

fn apply_list_property(local_name: &str, event: &BytesStart<'_>, tags: &mut BTreeSet<String>) {
    let Some(value) = attribute_value(event, "val") else {
        return;
    };
    let key = match local_name {
        "numId" => "num-id",
        "ilvl" => "list-level",
        _ => return,
    };
    tags.insert(format!("{key}:{value}"));
}

fn apply_outline_level(event: &BytesStart<'_>, kind: &mut String, tags: &mut BTreeSet<String>) {
    let Some(value) = attribute_value(event, "val") else {
        return;
    };
    if value.parse::<u32>().is_ok_and(|level| level <= 8) {
        *kind = "heading".to_string();
        tags.insert(format!("outline-level:{value}"));
    }
}

fn apply_paragraph_property(local_name: &str, event: &BytesStart<'_>, tags: &mut BTreeSet<String>) {
    match local_name {
        "spacing" => {
            for key in [
                "before",
                "after",
                "line",
                "lineRule",
                "beforeLines",
                "afterLines",
            ] {
                if let Some(value) = attribute_value(event, key) {
                    tags.insert(format!("spacing-{key}:{value}"));
                }
            }
        }
        "ind" => {
            for key in ["left", "right", "firstLine", "hanging", "start", "end"] {
                if let Some(value) = attribute_value(event, key) {
                    tags.insert(format!("indent-{key}:{value}"));
                }
            }
        }
        "jc" => {
            if let Some(value) = attribute_value(event, "val") {
                tags.insert(format!("align:{value}"));
            }
        }
        "keepNext" | "keepLines" | "pageBreakBefore" | "widowControl" => {
            tags.insert(local_name.to_string());
        }
        _ => {}
    }
}

fn apply_ppt_run_attributes(event: &BytesStart<'_>, tags: &mut BTreeSet<String>) {
    for key in ["b", "i", "u", "strike"] {
        if let Some(value) = attribute_value(event, key) {
            let disabled = matches!(value.as_str(), "0" | "false" | "off")
                || (key == "u" && value == "none")
                || (key == "strike" && value == "noStrike");
            if disabled {
                tags.insert(format!("no-{key}"));
            } else {
                tags.insert(key.to_string());
            }
        }
    }
    if let Some(value) = attribute_value(event, "sz")
        && let Ok(size) = value.parse::<u32>()
    {
        tags.insert(format!("sz:{:.2}pt", size as f64 / 100.0));
    }
    for key in ["baseline", "spc"] {
        if let Some(value) = attribute_value(event, key) {
            tags.insert(format!("{key}:{value}"));
        }
    }
}

fn apply_run_property(
    local_name: &str,
    event: &BytesStart<'_>,
    tags: &mut BTreeSet<String>,
    theme: Option<&WordTheme>,
) {
    match local_name {
        "b" | "i" | "strike" | "dstrike" | "caps" | "smallCaps" => {
            let enabled = attribute_value(event, "val")
                .map(|value| !matches!(value.as_str(), "0" | "false" | "off"))
                .unwrap_or(true);
            if enabled {
                tags.insert(local_name.to_string());
            } else {
                tags.insert(format!("no-{local_name}"));
            }
        }
        "u" => {
            let value = attribute_value(event, "val").unwrap_or_else(|| "single".to_string());
            if value != "none" {
                tags.insert(format!("u:{value}"));
            }
        }
        "sz" | "szCs" => {
            if let Some(value) = attribute_value(event, "val")
                && let Ok(size) = value.parse::<f64>()
            {
                tags.insert(format!("{local_name}:{:.2}pt", size / 2.0));
            }
        }
        "position" => {
            if let Some(value) = attribute_value(event, "val") {
                tags.insert(format!("position:{value}"));
            }
        }
        "color" => apply_word_color_property(event, tags, theme),
        "highlight" => {
            if let Some(value) = attribute_value(event, "val") {
                tags.insert(format!("highlight:{value}"));
            }
        }
        "jc" => {
            if let Some(value) = attribute_value(event, "val") {
                tags.insert(format!("align:{value}"));
            }
        }
        "rFonts" => apply_word_font_property(event, tags, theme),
        "rStyle" => {
            if let Some(value) = attribute_value(event, "val") {
                tags.insert(format!("run-style:{value}"));
            }
        }
        "vertAlign" => {
            if let Some(value) = attribute_value(event, "val") {
                tags.insert(format!("vert-align:{value}"));
            }
        }
        _ => {}
    }
}

fn apply_word_color_property(
    event: &BytesStart<'_>,
    tags: &mut BTreeSet<String>,
    theme: Option<&WordTheme>,
) {
    let mut explicit = false;
    if let Some(value) = attribute_value(event, "val") {
        tags.insert(format!("color:{value}"));
        explicit = true;
    }
    if let Some(theme_color) = attribute_value(event, "themeColor") {
        let theme_color = theme_color.trim();
        if !theme_color.is_empty() {
            if let Some(resolved) = theme.and_then(|theme| theme.color_for(theme_color)) {
                tags.insert(format!("theme-color:{theme_color}={resolved}"));
                if !explicit {
                    tags.insert(format!("color:{resolved}"));
                }
            } else {
                tags.insert(format!("theme-color:{theme_color}"));
            }
        }
    }
    for key in ["themeTint", "themeShade"] {
        if let Some(value) = attribute_value(event, key) {
            tags.insert(format!("{key}:{value}"));
        }
    }
}

fn apply_word_font_property(
    event: &BytesStart<'_>,
    tags: &mut BTreeSet<String>,
    theme: Option<&WordTheme>,
) {
    let mut explicit = false;
    for key in ["ascii", "hAnsi", "eastAsia"] {
        if let Some(value) = attribute_value(event, key) {
            tags.insert(format!("font:{value}"));
            explicit = true;
            break;
        }
    }
    let Some(theme) = theme else {
        return;
    };
    let mut resolved = BTreeSet::new();
    for key in ["asciiTheme", "hAnsiTheme", "eastAsiaTheme", "cstheme"] {
        if let Some(value) = attribute_value(event, key)
            && let Some(typeface) = theme.font_for(&value)
        {
            let typeface = typeface.trim();
            if !typeface.is_empty() {
                tags.insert(format!("theme-font:{key}={typeface}"));
                resolved.insert(typeface.to_string());
            }
        }
    }
    if !explicit && let Some(first) = resolved.first() {
        tags.insert(format!("font:{first}"));
    }
}

fn push_break(target: &mut String, local_name: &str) {
    if local_name == "tab" {
        target.push('\t');
    } else {
        target.push('\n');
    }
}

fn attribute_value(event: &BytesStart<'_>, local: &str) -> Option<String> {
    for attribute in event.attributes().with_checks(false).flatten() {
        let key = attribute.key.as_ref();
        let matches = key == local
            || (key.len() > local.len()
                && key.ends_with(local)
                && key.as_bytes()[key.len() - local.len() - 1] == b':');
        if matches {
            return attribute
                .normalized_value(XmlVersion::Implicit1_0)
                .ok()
                .map(|value| value.into_owned());
        }
    }
    None
}

fn attribute_value_exact(event: &BytesStart<'_>, name: &str) -> Option<String> {
    for attribute in event.attributes().with_checks(false).flatten() {
        if attribute.key.as_ref() == name {
            return attribute
                .normalized_value(XmlVersion::Implicit1_0)
                .ok()
                .map(|value| value.into_owned());
        }
    }
    None
}

fn compare_blocks(left: &[ParsedBlock], right: &[ParsedBlock]) -> Vec<BlockChange> {
    if left.len().saturating_mul(right.len()) > 4_000_000 {
        return compare_blocks_positionally(left, right);
    }
    let mut prefix = 0usize;
    while prefix < left.len() && prefix < right.len() && left[prefix].text == right[prefix].text {
        prefix += 1;
    }
    let left_rest = &left[prefix..];
    let right_rest = &right[prefix..];
    let width = right_rest.len() + 1;
    let mut table = vec![0u32; (left_rest.len() + 1).saturating_mul(width)];
    for left_index in (0..left_rest.len()).rev() {
        for right_index in (0..right_rest.len()).rev() {
            let index = left_index * width + right_index;
            table[index] = if left_rest[left_index].text == right_rest[right_index].text {
                table[(left_index + 1) * width + right_index + 1] + 1
            } else {
                table[(left_index + 1) * width + right_index]
                    .max(table[left_index * width + right_index + 1])
            };
        }
    }
    let mut left_match = vec![None; left.len()];
    let mut right_match = vec![None; right.len()];
    for index in 0..prefix {
        left_match[index] = Some(index);
        right_match[index] = Some(index);
    }
    let mut moved = BTreeSet::new();
    let (mut left_index, mut right_index) = (0, 0);
    while left_index < left_rest.len() && right_index < right_rest.len() {
        if left_rest[left_index].text == right_rest[right_index].text {
            left_match[prefix + left_index] = Some(prefix + right_index);
            right_match[prefix + right_index] = Some(prefix + left_index);
            left_index += 1;
            right_index += 1;
        } else if table[(left_index + 1) * width + right_index]
            >= table[left_index * width + right_index + 1]
        {
            left_index += 1;
        } else {
            right_index += 1;
        }
    }
    // Exact content that is outside the LCS is a moved block, not an
    // add/remove pair.
    for candidate in 0..left.len() {
        if left_match[candidate].is_some() {
            continue;
        }
        if let Some(target) = (0..right.len()).find(|target| {
            right_match[*target].is_none() && right[*target].text == left[candidate].text
        }) {
            left_match[candidate] = Some(target);
            right_match[target] = Some(candidate);
            moved.insert(candidate);
        }
    }
    // Pair the remaining unmatched blocks in order as changed blocks.
    let unmatched_left: Vec<usize> = (0..left.len())
        .filter(|index| left_match[*index].is_none())
        .collect();
    let unmatched_right: Vec<usize> = (0..right.len())
        .filter(|index| right_match[*index].is_none())
        .collect();
    for (left_block, right_block) in unmatched_left.iter().zip(unmatched_right.iter()) {
        left_match[*left_block] = Some(*right_block);
        right_match[*right_block] = Some(*left_block);
    }

    let mut changes = Vec::new();
    for (right_block, matched) in right_match.iter().enumerate() {
        let Some(left_block) = matched else {
            changes.push(BlockChange {
                path: right[right_block].path.clone(),
                kind: right[right_block].kind.clone(),
                change: ChangeKind::Added,
                left: None,
                right: Some(right[right_block].text.clone()),
                inline: None,
                moved_from: None,
                style: None,
                position: None,
            });
            continue;
        };
        let left_block = *left_block;
        let style = block_style_change(&left[left_block], &right[right_block]);
        let position = block_position_change(&left[left_block], &right[right_block]);
        if moved.contains(&left_block) {
            changes.push(BlockChange {
                path: right[right_block].path.clone(),
                kind: right[right_block].kind.clone(),
                change: ChangeKind::Moved,
                left: Some(left[left_block].text.clone()),
                right: Some(right[right_block].text.clone()),
                inline: None,
                moved_from: Some(left[left_block].path.clone()),
                style,
                position,
            });
        } else if left[left_block].text != right[right_block].text
            || left[left_block].kind != right[right_block].kind
            || left[left_block].style != right[right_block].style
            || position.is_some()
        {
            changes.push(BlockChange {
                path: left[left_block].path.clone(),
                kind: right[right_block].kind.clone(),
                change: ChangeKind::Changed,
                left: Some(left[left_block].text.clone()),
                right: Some(right[right_block].text.clone()),
                inline: Some(text::compare_text(
                    &left[left_block].text,
                    &right[right_block].text,
                    1,
                    40,
                )),
                moved_from: None,
                style,
                position,
            });
        }
    }
    for (left_block, matched) in left_match.iter().enumerate() {
        if matched.is_none() {
            changes.push(BlockChange {
                path: left[left_block].path.clone(),
                kind: left[left_block].kind.clone(),
                change: ChangeKind::Removed,
                left: Some(left[left_block].text.clone()),
                right: None,
                inline: None,
                moved_from: None,
                style: None,
                position: None,
            });
        }
    }
    changes
}

fn block_style_change(left: &ParsedBlock, right: &ParsedBlock) -> Option<FieldChange> {
    (left.style != right.style).then(|| FieldChange {
        path: format!("{}/style", left.path),
        left: left.style.clone(),
        right: right.style.clone(),
    })
}

fn block_position_change(left: &ParsedBlock, right: &ParsedBlock) -> Option<FieldChange> {
    (left.position != right.position).then(|| FieldChange {
        path: format!("{}/position", left.path),
        left: left.position.clone(),
        right: right.position.clone(),
    })
}

fn compare_blocks_positionally(left: &[ParsedBlock], right: &[ParsedBlock]) -> Vec<BlockChange> {
    let mut changes = Vec::new();
    for index in 0..left.len().max(right.len()) {
        match (left.get(index), right.get(index)) {
            (Some(left_block), Some(right_block))
                if left_block.text != right_block.text
                    || left_block.kind != right_block.kind
                    || left_block.style != right_block.style
                    || left_block.position != right_block.position =>
            {
                changes.push(BlockChange {
                    path: left_block.path.clone(),
                    kind: right_block.kind.clone(),
                    change: ChangeKind::Changed,
                    left: Some(left_block.text.clone()),
                    right: Some(right_block.text.clone()),
                    inline: Some(text::compare_text(
                        &left_block.text,
                        &right_block.text,
                        1,
                        40,
                    )),
                    moved_from: None,
                    style: block_style_change(left_block, right_block),
                    position: block_position_change(left_block, right_block),
                });
            }
            (Some(left_block), None) => changes.push(BlockChange {
                path: left_block.path.clone(),
                kind: left_block.kind.clone(),
                change: ChangeKind::Removed,
                left: Some(left_block.text.clone()),
                right: None,
                inline: None,
                moved_from: None,
                style: None,
                position: None,
            }),
            (None, Some(right_block)) => changes.push(BlockChange {
                path: right_block.path.clone(),
                kind: right_block.kind.clone(),
                change: ChangeKind::Added,
                left: None,
                right: Some(right_block.text.clone()),
                inline: None,
                moved_from: None,
                style: None,
                position: None,
            }),
            _ => {}
        }
    }
    changes
}

fn table_signature(table: &ParsedTableRows) -> String {
    let mut hasher = Sha256::new();
    for row in &table.rows {
        for cell in row {
            hasher.update(cell.as_bytes());
            hasher.update([0x1f]);
        }
        hasher.update([0x1e]);
    }
    hex_digest(&hasher.finalize())
}

fn one_sided_table(
    path: &str,
    rows: &[Vec<String>],
    left_side: bool,
    max_rows: usize,
) -> DocumentTableDiff {
    let columns = rows.iter().map(Vec::len).max().unwrap_or(0);
    let kinds = if left_side {
        RowChangeKind::Removed
    } else {
        RowChangeKind::Added
    };
    let changes = rows
        .iter()
        .take(max_rows)
        .enumerate()
        .map(|(row_index, row)| TableRowChange {
            key: format!("row {}", row_index + 1),
            kind: kinds,
            cells: (0..columns)
                .map(|column| {
                    let value = row.get(column).cloned().unwrap_or_default();
                    CellChange {
                        column: format!("column {}", column + 1),
                        left: left_side.then(|| value.clone()),
                        right: (!left_side).then_some(value),
                        left_formula: None,
                        right_formula: None,
                    }
                })
                .collect(),
        })
        .collect();
    DocumentTableDiff {
        path: path.to_string(),
        table: TableDiff {
            format: "docx-table".to_string(),
            delimiter: ',',
            left_rows: if left_side { rows.len() } else { 0 },
            right_rows: if left_side { 0 } else { rows.len() },
            columns_added: Vec::new(),
            columns_removed: Vec::new(),
            columns_moved: Vec::new(),
            implicit_key: None,
            rows: changes,
            duplicate_keys: Vec::new(),
            truncated: rows.len() > max_rows,
            input_truncated: false,
            key_missing: false,
        },
    }
}

fn compare_docx_tables(
    left: &[ParsedTableRows],
    right: &[ParsedTableRows],
    max_rows: usize,
) -> Vec<DocumentTableDiff> {
    // Compare tables by content alignment rather than raw index. Inserting a
    // table used to shift every later table and hide the real changes.
    let left_sigs: Vec<String> = left.iter().map(table_signature).collect();
    let right_sigs: Vec<String> = right.iter().map(table_signature).collect();
    let mut matches: Vec<(usize, usize)> = Vec::new();
    if left_sigs.len().saturating_mul(right_sigs.len()) <= 4_000_000 {
        let mut prefix = 0usize;
        while prefix < left_sigs.len()
            && prefix < right_sigs.len()
            && left_sigs[prefix] == right_sigs[prefix]
        {
            matches.push((prefix, prefix));
            prefix += 1;
        }
        let left_rest = &left_sigs[prefix..];
        let right_rest = &right_sigs[prefix..];
        let width = right_rest.len() + 1;
        let mut table = vec![0u32; (left_rest.len() + 1).saturating_mul(width)];
        for left_index in (0..left_rest.len()).rev() {
            for right_index in (0..right_rest.len()).rev() {
                let index = left_index * width + right_index;
                table[index] = if left_rest[left_index] == right_rest[right_index] {
                    table[(left_index + 1) * width + right_index + 1] + 1
                } else {
                    table[(left_index + 1) * width + right_index]
                        .max(table[left_index * width + right_index + 1])
                };
            }
        }
        let (mut left_index, mut right_index) = (0, 0);
        while left_index < left_rest.len() && right_index < right_rest.len() {
            if left_rest[left_index] == right_rest[right_index] {
                matches.push((prefix + left_index, prefix + right_index));
                left_index += 1;
                right_index += 1;
            } else if table[(left_index + 1) * width + right_index]
                >= table[left_index * width + right_index + 1]
            {
                left_index += 1;
            } else {
                right_index += 1;
            }
        }
    } else {
        // Pathological table counts: compare positionally and report the rest
        // as one-sided, avoiding a quadratic allocation.
        let common = left.len().min(right.len());
        matches.extend((0..common).map(|index| (index, index)));
    }

    let mut tables = Vec::new();
    let emit_gap = |tables: &mut Vec<DocumentTableDiff>,
                    left_range: std::ops::Range<usize>,
                    right_range: std::ops::Range<usize>| {
        let left_len = left_range.end.saturating_sub(left_range.start);
        let right_len = right_range.end.saturating_sub(right_range.start);
        if left_len == right_len {
            // A same-sized gap is most likely a modified table; keep cell-level
            // detail by comparing positionally.
            for (left_index, right_index) in left_range.zip(right_range) {
                let left_rows = rows_to_csv(&left[left_index].rows);
                let right_rows = rows_to_csv(&right[right_index].rows);
                if let Ok(diff) =
                    table::compare_tables(&left_rows, &right_rows, "docx-table", None, max_rows)
                {
                    tables.push(DocumentTableDiff {
                        path: left[left_index].path.clone(),
                        table: diff,
                    });
                }
            }
        } else {
            for index in left_range {
                tables.push(one_sided_table(
                    &left[index].path,
                    &left[index].rows,
                    true,
                    max_rows,
                ));
            }
            for index in right_range {
                tables.push(one_sided_table(
                    &right[index].path,
                    &right[index].rows,
                    false,
                    max_rows,
                ));
            }
        }
    };

    let mut left_cursor = 0usize;
    let mut right_cursor = 0usize;
    for (left_match, right_match) in matches {
        emit_gap(
            &mut tables,
            left_cursor..left_match,
            right_cursor..right_match,
        );
        left_cursor = left_match + 1;
        right_cursor = right_match + 1;
    }
    emit_gap(
        &mut tables,
        left_cursor..left.len(),
        right_cursor..right.len(),
    );
    tables
}

fn rows_to_csv(rows: &[Vec<String>]) -> Vec<u8> {
    // Merged cells (gridSpan) can make DOCX rows ragged. Pad them to the
    // widest row so the CSV writer does not reject later rows.
    let columns = rows.iter().map(Vec::len).max().unwrap_or(0);
    let mut writer = csv::WriterBuilder::new()
        .has_headers(false)
        .from_writer(Vec::new());
    for row in rows {
        let mut record: Vec<&str> = row.iter().map(String::as_str).collect();
        record.resize(columns, "");
        let _ = writer.write_record(record);
    }
    writer.into_inner().unwrap_or_default()
}

fn media_hashes(
    package: &Package<'_>,
    prefix: &str,
) -> std::result::Result<(MediaHashes, bool), String> {
    let mut hashes = MediaHashes::new();
    let mut incomplete = false;
    for name in package.names.iter().filter(|name| name.starts_with(prefix)) {
        match package.hash_entry(name) {
            Ok(Some((hash, size))) => {
                hashes.insert(name.clone(), (hash, size));
            }
            Ok(None) => incomplete = true,
            Err(error) if error.contains("expanded-bytes budget exhausted") => {
                return Err(error);
            }
            Err(_) => {
                // A media entry could not be materialized (size limit or
                // read error). Keep the rest comparable but mark the document
                // incomplete so an all-equal result exits 3 instead of 0.
                incomplete = true;
            }
        }
    }
    Ok((hashes, incomplete))
}

fn compare_media_maps(
    left_media: &MediaHashes,
    right_media: &MediaHashes,
    kind: &str,
) -> Vec<MediaChange> {
    let names: BTreeSet<&String> = left_media.keys().chain(right_media.keys()).collect();
    let mut changes = Vec::new();
    for name in names {
        let left_value = left_media.get(name);
        let right_value = right_media.get(name);
        if left_value.map(|value| &value.0) == right_value.map(|value| &value.0) {
            continue;
        }
        changes.push(MediaChange {
            path: name.clone(),
            kind: kind.to_string(),
            left_sha256: left_value.map(|value| value.0.clone()),
            right_sha256: right_value.map(|value| value.0.clone()),
            left_size: left_value.map(|value| value.1),
            right_size: right_value.map(|value| value.1),
        });
    }
    changes
}

fn hex_digest(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut output = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(output, "{byte:02x}");
    }
    output
}

#[derive(Debug, Clone, Default)]
struct ParsedShape {
    name: String,
    kind: String,
    text: String,
    geometry: Option<String>,
    font_metrics: Option<String>,
    table: Option<Vec<Vec<String>>>,
    media: Option<String>,
    media_sha256: Option<String>,
    media_size: Option<u64>,
}

#[derive(Debug, Clone)]
struct ParsedSlide {
    index: usize,
    hidden: bool,
    title: Option<String>,
    shapes: Vec<ParsedShape>,
    notes: Option<String>,
    layout: Option<String>,
}

const PPTX_MAX_COMMENT_PARTS: usize = 256;
const PPTX_MAX_COMMENTS: usize = 1024;
const PPTX_MAX_SECTIONS: usize = 128;
const PPTX_MAX_SECTION_SLIDES: usize = 4096;
const PPTX_MAX_PRESENTATION_SLIDES: usize = 16_384;
const PPTX_MAX_LAYOUTS: usize = 512;
const PPTX_MAX_MASTERS: usize = 128;
const PPTX_MAX_CHARTS: usize = 256;
const PPTX_MAX_CHART_SERIES: usize = 64;
const PPTX_MAX_CHART_POINTS: usize = 256;
const PPTX_MAX_CHART_TYPES: usize = 16;
const PPTX_MAX_PART_RELS: usize = 256;
const PPTX_MAX_PART_TEXT_CHARS: usize = 2048;
const PPTX_MAX_PART_STYLES: usize = 128;
const PPTX_MAX_RELATIONSHIP_SUMMARY_CHARS: usize = 4096;
const PPTX_MAX_METADATA_VALUE_CHARS: usize = 4096;
const PPTX_MAX_COMMENT_TEXT_CHARS: usize = 2048;
const PPTX_MAX_CHART_FORMULA_CHARS: usize = 256;
const PPTX_MAX_CHART_NAME_CHARS: usize = 128;

#[derive(Debug, Default)]
struct PptxMetadata {
    values: BTreeMap<String, String>,
    truncated: bool,
    input_incomplete: bool,
}

struct ParsedPptx {
    slides: Vec<ParsedSlide>,
    metadata: PptxMetadata,
    truncated: bool,
    input_truncated: bool,
}

#[derive(Debug, Default)]
struct PptxSectionInfo {
    name: String,
    slide_ids: Vec<String>,
}

#[derive(Debug, Default)]
struct PptxPresentationInfo {
    slide_size: Option<String>,
    slide_size_type: Option<String>,
    slide_ids: Vec<String>,
    sections: Vec<PptxSectionInfo>,
    truncated: bool,
}

fn parse_pptx_presentation_info(xml: &str) -> std::result::Result<PptxPresentationInfo, String> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);
    let mut info = PptxPresentationInfo::default();
    let mut depth = 0usize;
    let mut section_list_depth: Option<usize> = None;
    let mut skip_until: Option<usize> = None;
    let mut started_sections = 0usize;
    let mut current_section: Option<PptxSectionInfo> = None;
    let mut current_section_depth: Option<usize> = None;

    loop {
        match reader.read_event() {
            Ok(Event::Start(event)) => {
                depth += 1;
                if skip_until.is_some() {
                    continue;
                }
                let local_name = event.local_name();
                let local = local_name.as_ref();
                match local {
                    "sectionLst" if section_list_depth.is_none() => {
                        section_list_depth = Some(depth);
                    }
                    "section" if section_list_depth.is_some() && current_section.is_none() => {
                        if started_sections >= PPTX_MAX_SECTIONS {
                            info.truncated = true;
                            skip_until = Some(depth);
                            continue;
                        }
                        started_sections += 1;
                        let name = attribute_value(&event, "name").unwrap_or_default();
                        current_section = Some(PptxSectionInfo {
                            name: bounded_string(name.trim(), 256),
                            slide_ids: Vec::new(),
                        });
                        current_section_depth = Some(depth);
                    }
                    "sldId" => {
                        let id = attribute_value_exact(&event, "id").unwrap_or_default();
                        let id = id.trim();
                        if !id.is_empty() {
                            if let Some(section) = current_section.as_mut() {
                                if section.slide_ids.len() < PPTX_MAX_SECTION_SLIDES {
                                    section.slide_ids.push(bounded_string(id, 64));
                                } else {
                                    info.truncated = true;
                                }
                            } else if section_list_depth.is_none() {
                                if info.slide_ids.len() < PPTX_MAX_PRESENTATION_SLIDES {
                                    info.slide_ids.push(bounded_string(id, 64));
                                } else {
                                    info.truncated = true;
                                }
                            }
                        }
                    }
                    "sldSz" => {
                        if let (Some(cx), Some(cy)) = (
                            attribute_value_exact(&event, "cx"),
                            attribute_value_exact(&event, "cy"),
                        ) {
                            let cx = cx.trim();
                            let cy = cy.trim();
                            if !cx.is_empty()
                                && !cy.is_empty()
                                && cx.chars().all(|character| character.is_ascii_digit())
                                && cy.chars().all(|character| character.is_ascii_digit())
                            {
                                info.slide_size = Some(format!(
                                    "{}x{}",
                                    bounded_string(cx, 32),
                                    bounded_string(cy, 32)
                                ));
                            }
                        }
                        if let Some(kind) = attribute_value(&event, "type") {
                            let kind = kind.trim();
                            if !kind.is_empty() {
                                info.slide_size_type = Some(bounded_string(kind, 64));
                            }
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::Empty(event)) => {
                if skip_until.is_some() {
                    continue;
                }
                let local_name = event.local_name();
                let local = local_name.as_ref();
                match local {
                    "section" if section_list_depth.is_some() && current_section.is_none() => {
                        if started_sections >= PPTX_MAX_SECTIONS {
                            info.truncated = true;
                            continue;
                        }
                        started_sections += 1;
                        let name = attribute_value(&event, "name").unwrap_or_default();
                        info.sections.push(PptxSectionInfo {
                            name: bounded_string(name.trim(), 256),
                            slide_ids: Vec::new(),
                        });
                    }
                    "sldId" => {
                        let id = attribute_value_exact(&event, "id").unwrap_or_default();
                        let id = id.trim();
                        if !id.is_empty() {
                            if let Some(section) = current_section.as_mut() {
                                if section.slide_ids.len() < PPTX_MAX_SECTION_SLIDES {
                                    section.slide_ids.push(bounded_string(id, 64));
                                } else {
                                    info.truncated = true;
                                }
                            } else if section_list_depth.is_none() {
                                if info.slide_ids.len() < PPTX_MAX_PRESENTATION_SLIDES {
                                    info.slide_ids.push(bounded_string(id, 64));
                                } else {
                                    info.truncated = true;
                                }
                            }
                        }
                    }
                    "sldSz" => {
                        if let (Some(cx), Some(cy)) = (
                            attribute_value_exact(&event, "cx"),
                            attribute_value_exact(&event, "cy"),
                        ) {
                            let cx = cx.trim();
                            let cy = cy.trim();
                            if !cx.is_empty()
                                && !cy.is_empty()
                                && cx.chars().all(|character| character.is_ascii_digit())
                                && cy.chars().all(|character| character.is_ascii_digit())
                            {
                                info.slide_size = Some(format!(
                                    "{}x{}",
                                    bounded_string(cx, 32),
                                    bounded_string(cy, 32)
                                ));
                            }
                        }
                        if let Some(kind) = attribute_value(&event, "type") {
                            let kind = kind.trim();
                            if !kind.is_empty() {
                                info.slide_size_type = Some(bounded_string(kind, 64));
                            }
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::End(event)) => {
                if let Some(at) = skip_until {
                    if at == depth {
                        skip_until = None;
                    }
                    depth = depth.saturating_sub(1);
                    continue;
                }
                let local_name = event.local_name();
                let local = local_name.as_ref();
                if local == "section" && current_section_depth == Some(depth) {
                    if let Some(section) = current_section.take() {
                        info.sections.push(section);
                    }
                    current_section_depth = None;
                }
                if local == "sectionLst" && section_list_depth == Some(depth) {
                    section_list_depth = None;
                }
                depth = depth.saturating_sub(1);
            }
            Ok(Event::Eof) => break,
            Ok(_) => {}
            Err(error) => return Err(error.to_string()),
        }
    }
    Ok(info)
}

fn parse_comment_authors(xml: &str) -> std::result::Result<BTreeMap<String, String>, String> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);
    let mut authors = BTreeMap::new();
    loop {
        match reader.read_event() {
            Ok(Event::Start(event)) | Ok(Event::Empty(event)) => {
                let local_name = event.local_name();
                let local = local_name.as_ref();
                if matches!(local, "cmAuthor" | "author" | "commentAuthor")
                    && authors.len() < 2048
                    && let (Some(id), Some(name)) = (
                        attribute_value_exact(&event, "id")
                            .or_else(|| attribute_value(&event, "id")),
                        attribute_value_exact(&event, "name")
                            .or_else(|| attribute_value(&event, "name")),
                    )
                    && !id.trim().is_empty()
                    && !name.trim().is_empty()
                {
                    authors.insert(id, bounded_string(name.trim(), 256));
                }
            }
            Ok(Event::Eof) => break,
            Ok(_) => {}
            Err(error) => return Err(error.to_string()),
        }
    }
    Ok(authors)
}

#[derive(Debug, Default)]
struct PptxCommentBuilder {
    depth: usize,
    author_id: String,
    author_raw: String,
    date: String,
    index: String,
    text: String,
    capture_depth: Option<usize>,
    truncated: bool,
}

#[derive(Debug, Default)]
struct PptxComment {
    author: String,
    date: String,
    text: String,
    index: String,
}

fn pptx_comment_builder(event: &BytesStart<'_>, depth: usize) -> PptxCommentBuilder {
    PptxCommentBuilder {
        depth,
        author_id: attribute_value(event, "authorId")
            .or_else(|| attribute_value(event, "author-id"))
            .unwrap_or_default(),
        author_raw: attribute_value(event, "author").unwrap_or_default(),
        date: attribute_value(event, "dt")
            .or_else(|| attribute_value(event, "created"))
            .or_else(|| attribute_value(event, "date"))
            .unwrap_or_default(),
        index: attribute_value(event, "idx")
            .or_else(|| attribute_value(event, "index"))
            .unwrap_or_default(),
        text: String::new(),
        capture_depth: None,
        truncated: false,
    }
}

fn finalize_pptx_comment(
    builder: PptxCommentBuilder,
    authors: &BTreeMap<String, String>,
) -> PptxComment {
    let author_id = builder.author_id.trim();
    let author_raw = builder.author_raw.trim();
    let author = if !author_id.is_empty() {
        authors.get(author_id).cloned().unwrap_or_else(|| {
            if author_raw.is_empty() {
                author_id.to_string()
            } else {
                author_raw.to_string()
            }
        })
    } else {
        author_raw.to_string()
    };
    PptxComment {
        author: bounded_string(&author, 256),
        date: bounded_string(builder.date.trim(), 128),
        text: builder.text.trim().to_string(),
        index: bounded_string(builder.index.trim(), 64),
    }
}

fn parse_pptx_comments_xml(
    xml: &str,
    authors: &BTreeMap<String, String>,
) -> std::result::Result<(Vec<PptxComment>, bool), String> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut depth = 0usize;
    let mut skip_until: Option<usize> = None;
    let mut started = 0usize;
    let mut truncated = false;
    let mut entries = Vec::new();
    let mut current: Option<PptxCommentBuilder> = None;

    loop {
        match reader.read_event() {
            Ok(Event::Start(event)) => {
                depth += 1;
                if skip_until.is_some() {
                    continue;
                }
                let local_name = event.local_name();
                let local = local_name.as_ref();
                if current.is_none() && matches!(local, "cm" | "comment" | "modernComment") {
                    if started >= PPTX_MAX_COMMENTS {
                        truncated = true;
                        skip_until = Some(depth);
                        continue;
                    }
                    started += 1;
                    current = Some(pptx_comment_builder(&event, depth));
                    continue;
                }
                if let Some(builder) = current.as_mut()
                    && matches!(local, "text" | "t")
                    && builder.capture_depth.is_none()
                {
                    builder.capture_depth = Some(depth);
                }
            }
            Ok(Event::Empty(event)) => {
                if skip_until.is_some() {
                    continue;
                }
                let local_name = event.local_name();
                let local = local_name.as_ref();
                if current.is_none() && matches!(local, "cm" | "comment" | "modernComment") {
                    if started >= PPTX_MAX_COMMENTS {
                        truncated = true;
                        continue;
                    }
                    started += 1;
                    let builder = pptx_comment_builder(&event, depth);
                    entries.push(finalize_pptx_comment(builder, authors));
                }
            }
            Ok(Event::Text(event)) => {
                if let Some(builder) = current.as_mut()
                    && builder.capture_depth.is_some()
                {
                    let value = event.xml_content(XmlVersion::Implicit1_0);
                    if bounded_push_chars(&mut builder.text, &value, PPTX_MAX_COMMENT_TEXT_CHARS) {
                        builder.truncated = true;
                    }
                }
            }
            Ok(Event::CData(event)) => {
                if let Some(builder) = current.as_mut()
                    && builder.capture_depth.is_some()
                    && bounded_push_chars(
                        &mut builder.text,
                        event.as_ref(),
                        PPTX_MAX_COMMENT_TEXT_CHARS,
                    )
                {
                    builder.truncated = true;
                }
            }
            Ok(Event::GeneralRef(event)) => {
                if let Some(builder) = current.as_mut()
                    && builder.capture_depth.is_some()
                {
                    let value = ofd_reference_text(&event);
                    if bounded_push_chars(&mut builder.text, &value, PPTX_MAX_COMMENT_TEXT_CHARS) {
                        builder.truncated = true;
                    }
                }
            }
            Ok(Event::End(event)) => {
                if let Some(at) = skip_until {
                    if at == depth {
                        skip_until = None;
                    }
                    depth = depth.saturating_sub(1);
                    continue;
                }
                let local_name = event.local_name();
                let local = local_name.as_ref();
                if let Some(builder) = current.as_mut()
                    && builder.capture_depth == Some(depth)
                {
                    builder.capture_depth = None;
                }
                if matches!(local, "cm" | "comment" | "modernComment")
                    && current
                        .as_ref()
                        .is_some_and(|builder| builder.depth == depth)
                    && let Some(builder) = current.take()
                {
                    if builder.truncated {
                        truncated = true;
                    }
                    entries.push(finalize_pptx_comment(builder, authors));
                }
                depth = depth.saturating_sub(1);
            }
            Ok(Event::Eof) => break,
            Ok(_) => {}
            Err(error) => return Err(error.to_string()),
        }
    }
    Ok((entries, truncated))
}

#[derive(Debug, Default)]
struct PptxPartSummary {
    name: String,
    text: String,
    styles: String,
    relationships: String,
    truncated: bool,
}

fn insert_ppt_style_tag(tags: &mut BTreeSet<String>, tag: String) -> bool {
    if tags.len() >= PPTX_MAX_PART_STYLES && !tags.contains(&tag) {
        return true;
    }
    tags.insert(tag);
    false
}

fn insert_ppt_run_props_attributes(event: &BytesStart<'_>, tags: &mut BTreeSet<String>) -> bool {
    let mut temporary = BTreeSet::new();
    apply_ppt_run_attributes(event, &mut temporary);
    let mut overflow = false;
    for tag in temporary {
        overflow |= insert_ppt_style_tag(tags, tag);
    }
    overflow
}

fn parse_pptx_part_summary_xml(xml: &str) -> std::result::Result<PptxPartSummary, String> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut name = String::new();
    let mut text = String::new();
    let mut style_tags: BTreeSet<String> = BTreeSet::new();
    let mut truncated = false;
    let mut in_text = false;
    let mut in_run_props = false;

    loop {
        match reader.read_event() {
            Ok(Event::Start(event)) => {
                let local_name = event.local_name();
                let local = local_name.as_ref();
                match local {
                    "cSld" | "sldLayout" | "sldMaster" => {
                        if name.is_empty()
                            && let Some(value) = attribute_value(&event, "name")
                        {
                            name = bounded_string(value.trim(), 256);
                        }
                    }
                    "rPr" | "defRPr" => {
                        in_run_props = true;
                        if insert_ppt_run_props_attributes(&event, &mut style_tags) {
                            truncated = true;
                        }
                    }
                    "latin" if in_run_props => {
                        if let Some(typeface) = attribute_value(&event, "typeface")
                            && insert_ppt_style_tag(&mut style_tags, format!("font:{typeface}"))
                        {
                            truncated = true;
                        }
                    }
                    "srgbClr" if in_run_props => {
                        if let Some(value) = attribute_value(&event, "val")
                            && insert_ppt_style_tag(&mut style_tags, format!("color:{value}"))
                        {
                            truncated = true;
                        }
                    }
                    "schemeClr" if in_run_props => {
                        if let Some(value) = attribute_value(&event, "val")
                            && insert_ppt_style_tag(
                                &mut style_tags,
                                format!("color:scheme:{value}"),
                            )
                        {
                            truncated = true;
                        }
                    }
                    "t" => in_text = true,
                    _ => {}
                }
            }
            Ok(Event::Empty(event)) => {
                let local_name = event.local_name();
                let local = local_name.as_ref();
                match local {
                    "cSld" | "sldLayout" | "sldMaster" => {
                        if name.is_empty()
                            && let Some(value) = attribute_value(&event, "name")
                        {
                            name = bounded_string(value.trim(), 256);
                        }
                    }
                    "rPr" | "defRPr" => {
                        if insert_ppt_run_props_attributes(&event, &mut style_tags) {
                            truncated = true;
                        }
                    }
                    "latin" if in_run_props => {
                        if let Some(typeface) = attribute_value(&event, "typeface")
                            && insert_ppt_style_tag(&mut style_tags, format!("font:{typeface}"))
                        {
                            truncated = true;
                        }
                    }
                    "srgbClr" if in_run_props => {
                        if let Some(value) = attribute_value(&event, "val")
                            && insert_ppt_style_tag(&mut style_tags, format!("color:{value}"))
                        {
                            truncated = true;
                        }
                    }
                    "schemeClr" if in_run_props => {
                        if let Some(value) = attribute_value(&event, "val")
                            && insert_ppt_style_tag(
                                &mut style_tags,
                                format!("color:scheme:{value}"),
                            )
                        {
                            truncated = true;
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::Text(event)) => {
                if in_text {
                    let value = event.xml_content(XmlVersion::Implicit1_0);
                    if bounded_push_chars(&mut text, &value, PPTX_MAX_PART_TEXT_CHARS) {
                        truncated = true;
                    }
                }
            }
            Ok(Event::CData(event)) => {
                if in_text
                    && bounded_push_chars(&mut text, event.as_ref(), PPTX_MAX_PART_TEXT_CHARS)
                {
                    truncated = true;
                }
            }
            Ok(Event::GeneralRef(event)) => {
                if in_text {
                    let value = ofd_reference_text(&event);
                    if bounded_push_chars(&mut text, &value, PPTX_MAX_PART_TEXT_CHARS) {
                        truncated = true;
                    }
                }
            }
            Ok(Event::End(event)) => {
                let local_name = event.local_name();
                let local = local_name.as_ref();
                match local {
                    "rPr" | "defRPr" => in_run_props = false,
                    "t" => in_text = false,
                    "p" if !text.is_empty()
                        && !text.ends_with('\n')
                        && bounded_push_chars(&mut text, "\n", PPTX_MAX_PART_TEXT_CHARS) =>
                    {
                        truncated = true;
                    }
                    _ => {}
                }
            }
            Ok(Event::Eof) => break,
            Ok(_) => {}
            Err(error) => return Err(error.to_string()),
        }
    }
    let text = normalize_text(text.trim().to_string());
    let styles = bounded_string(
        &style_tags.into_iter().collect::<Vec<_>>().join(","),
        PPTX_MAX_METADATA_VALUE_CHARS,
    );
    Ok(PptxPartSummary {
        name,
        text,
        styles,
        relationships: String::new(),
        truncated,
    })
}

fn parse_pptx_part_relationships_summary(
    package: &Package<'_>,
    part: &str,
) -> std::result::Result<(String, bool), String> {
    let rels_name = part_rels_name(part);
    if !package.contains(&rels_name) {
        return Ok((String::new(), false));
    }
    let xml = package.read_text(&rels_name)?;
    let rels = relationships_full(&xml)?;
    let mut truncated = false;
    let mut entries = Vec::new();
    for relationship in rels {
        if entries.len() >= PPTX_MAX_PART_RELS {
            truncated = true;
            break;
        }
        let kind = relationship
            .kind
            .rsplit('/')
            .next()
            .unwrap_or(relationship.kind.as_str());
        let target = if relationship.external {
            format!("{} (external)", relationship.target)
        } else {
            relationship.target
        };
        entries.push(format!("{}:{}={}", relationship.id, kind, target));
    }
    entries.sort();
    let mut summary = String::new();
    for entry in entries {
        if !summary.is_empty()
            && bounded_push_chars(&mut summary, ";", PPTX_MAX_RELATIONSHIP_SUMMARY_CHARS)
        {
            truncated = true;
            break;
        }
        if bounded_push_chars(&mut summary, &entry, PPTX_MAX_RELATIONSHIP_SUMMARY_CHARS) {
            truncated = true;
            break;
        }
    }
    Ok((summary, truncated))
}

#[derive(Debug, Default)]
struct PptxChartSeries {
    name: String,
    categories: BTreeMap<usize, String>,
    values: BTreeMap<usize, String>,
    category_formula: String,
    value_formula: String,
    next_category: usize,
    next_value: usize,
}

#[derive(Debug, Default)]
struct PptxChartSummary {
    types: Vec<String>,
    title: String,
    series: Vec<PptxChartSeries>,
    external_data_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PptxChartZone {
    None,
    SeriesName,
    Category,
    Value,
}

fn parse_pptx_chart_xml(xml: &str) -> std::result::Result<(PptxChartSummary, bool), String> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut summary = PptxChartSummary::default();
    let mut truncated = false;
    let mut depth = 0usize;
    let mut skip_series_depth: Option<usize> = None;
    let mut current_series: Option<PptxChartSeries> = None;
    let mut series_depth: Option<usize> = None;
    let mut zone = PptxChartZone::None;
    let mut zone_depth: Option<usize> = None;
    let mut current_point_index: Option<usize> = None;
    let mut in_value = false;
    let mut value_buf = String::new();
    let mut in_formula = false;
    let mut formula_buf = String::new();
    let mut in_t = false;
    let mut t_buf = String::new();
    let mut title_depth: Option<usize> = None;
    let mut title_buf = String::new();

    loop {
        match reader.read_event() {
            Ok(Event::Start(event)) => {
                depth += 1;
                if skip_series_depth.is_some() {
                    continue;
                }
                let local_name = event.local_name();
                let local = local_name.as_ref();
                if local == "ser" && current_series.is_none() {
                    if summary.series.len() >= PPTX_MAX_CHART_SERIES {
                        truncated = true;
                        skip_series_depth = Some(depth);
                        continue;
                    }
                    current_series = Some(PptxChartSeries::default());
                    series_depth = Some(depth);
                    zone = PptxChartZone::None;
                    zone_depth = None;
                    current_point_index = None;
                    continue;
                }
                if local == "title" && current_series.is_none() && title_depth.is_none() {
                    title_depth = Some(depth);
                    continue;
                }
                if current_series.is_none() {
                    if local.ends_with("Chart") && !local.eq_ignore_ascii_case("chart") {
                        if summary.types.len() < PPTX_MAX_CHART_TYPES {
                            let name = bounded_string(local, 64);
                            if !summary.types.iter().any(|existing| existing == &name) {
                                summary.types.push(name);
                            }
                        } else {
                            truncated = true;
                        }
                    }
                    if local == "externalData" {
                        if let Some(id) = relationship_id(&event)? {
                            summary.external_data_id = Some(id);
                        } else if let Some(id) = attribute_value_exact(&event, "id") {
                            summary.external_data_id = Some(id);
                        }
                    }
                }
                if current_series.is_some() {
                    match local {
                        "tx" if zone == PptxChartZone::None => {
                            zone = PptxChartZone::SeriesName;
                            zone_depth = Some(depth);
                        }
                        "cat" | "xVal" if zone == PptxChartZone::None => {
                            zone = PptxChartZone::Category;
                            zone_depth = Some(depth);
                        }
                        "val" | "yVal" if zone == PptxChartZone::None => {
                            zone = PptxChartZone::Value;
                            zone_depth = Some(depth);
                        }
                        "pt" if zone != PptxChartZone::None => {
                            current_point_index = attribute_value(&event, "idx")
                                .and_then(|value| value.trim().parse::<usize>().ok());
                        }
                        "f" if zone != PptxChartZone::None => {
                            in_formula = true;
                            formula_buf.clear();
                        }
                        "v" if zone != PptxChartZone::None => {
                            in_value = true;
                            value_buf.clear();
                        }
                        "t" if zone == PptxChartZone::SeriesName => {
                            in_t = true;
                            t_buf.clear();
                        }
                        _ => {}
                    }
                } else if title_depth.is_some() {
                    if local == "v" {
                        in_value = true;
                        value_buf.clear();
                    }
                    if local == "t" {
                        in_t = true;
                        t_buf.clear();
                    }
                }
            }
            Ok(Event::Empty(event)) => {
                if skip_series_depth.is_some() {
                    continue;
                }
                let local_name = event.local_name();
                let local = local_name.as_ref();
                if current_series.is_none() {
                    if local == "externalData" {
                        if let Some(id) = relationship_id(&event)? {
                            summary.external_data_id = Some(id);
                        } else if let Some(id) = attribute_value_exact(&event, "id") {
                            summary.external_data_id = Some(id);
                        }
                    }
                    if local == "ser" && summary.series.len() < PPTX_MAX_CHART_SERIES {
                        summary.series.push(PptxChartSeries::default());
                    }
                }
            }
            Ok(Event::Text(event)) => {
                if in_value || in_formula || in_t {
                    let value = event.xml_content(XmlVersion::Implicit1_0);
                    if in_value
                        && bounded_push_chars(&mut value_buf, &value, PPTX_MAX_CHART_NAME_CHARS)
                    {
                        truncated = true;
                    }
                    if in_formula
                        && bounded_push_chars(
                            &mut formula_buf,
                            &value,
                            PPTX_MAX_CHART_FORMULA_CHARS,
                        )
                    {
                        truncated = true;
                    }
                    if in_t && bounded_push_chars(&mut t_buf, &value, PPTX_MAX_CHART_NAME_CHARS) {
                        truncated = true;
                    }
                }
            }
            Ok(Event::CData(event)) => {
                if in_value || in_formula || in_t {
                    let value = event.as_ref();
                    if in_value
                        && bounded_push_chars(&mut value_buf, value, PPTX_MAX_CHART_NAME_CHARS)
                    {
                        truncated = true;
                    }
                    if in_formula
                        && bounded_push_chars(&mut formula_buf, value, PPTX_MAX_CHART_FORMULA_CHARS)
                    {
                        truncated = true;
                    }
                    if in_t && bounded_push_chars(&mut t_buf, value, PPTX_MAX_CHART_NAME_CHARS) {
                        truncated = true;
                    }
                }
            }
            Ok(Event::GeneralRef(event)) => {
                if in_value || in_formula || in_t {
                    let value = ofd_reference_text(&event);
                    if in_value
                        && bounded_push_chars(&mut value_buf, &value, PPTX_MAX_CHART_NAME_CHARS)
                    {
                        truncated = true;
                    }
                    if in_formula
                        && bounded_push_chars(
                            &mut formula_buf,
                            &value,
                            PPTX_MAX_CHART_FORMULA_CHARS,
                        )
                    {
                        truncated = true;
                    }
                    if in_t && bounded_push_chars(&mut t_buf, &value, PPTX_MAX_CHART_NAME_CHARS) {
                        truncated = true;
                    }
                }
            }
            Ok(Event::End(event)) => {
                if let Some(at) = skip_series_depth {
                    if at == depth {
                        skip_series_depth = None;
                    }
                    depth = depth.saturating_sub(1);
                    continue;
                }
                let local_name = event.local_name();
                let local = local_name.as_ref();
                if local == "v" && in_value {
                    in_value = false;
                    let value = value_buf.trim().to_string();
                    if let Some(series) = current_series.as_mut() {
                        match zone {
                            PptxChartZone::SeriesName => {
                                if series.name.is_empty() && !value.is_empty() {
                                    series.name = bounded_string(&value, PPTX_MAX_CHART_NAME_CHARS);
                                }
                            }
                            PptxChartZone::Category => {
                                let index = current_point_index.unwrap_or(series.next_category);
                                if index >= PPTX_MAX_CHART_POINTS {
                                    truncated = true;
                                } else if !value.is_empty() {
                                    series.categories.insert(
                                        index,
                                        bounded_string(&value, PPTX_MAX_CHART_NAME_CHARS),
                                    );
                                }
                                series.next_category = index.saturating_add(1);
                            }
                            PptxChartZone::Value => {
                                let index = current_point_index.unwrap_or(series.next_value);
                                if index >= PPTX_MAX_CHART_POINTS {
                                    truncated = true;
                                } else if !value.is_empty() {
                                    series.values.insert(
                                        index,
                                        bounded_string(&value, PPTX_MAX_CHART_NAME_CHARS),
                                    );
                                }
                                series.next_value = index.saturating_add(1);
                            }
                            PptxChartZone::None => {}
                        }
                    } else if title_depth.is_some() && !value.is_empty() {
                        if !title_buf.is_empty() {
                            let _ = bounded_push_chars(&mut title_buf, " ", 256);
                        }
                        let _ = bounded_push_chars(&mut title_buf, &value, 256);
                    }
                    value_buf.clear();
                }
                if local == "t" && in_t {
                    in_t = false;
                    let value = t_buf.trim().to_string();
                    if let Some(series) = current_series.as_mut() {
                        if zone == PptxChartZone::SeriesName
                            && series.name.is_empty()
                            && !value.is_empty()
                        {
                            series.name = bounded_string(&value, PPTX_MAX_CHART_NAME_CHARS);
                        }
                    } else if title_depth.is_some() && !value.is_empty() {
                        if !title_buf.is_empty() {
                            let _ = bounded_push_chars(&mut title_buf, " ", 256);
                        }
                        let _ = bounded_push_chars(&mut title_buf, &value, 256);
                    }
                    t_buf.clear();
                }
                if local == "f" && in_formula {
                    in_formula = false;
                    let value = formula_buf.trim().to_string();
                    if let Some(series) = current_series.as_mut() {
                        match zone {
                            PptxChartZone::Category => {
                                if series.category_formula.is_empty() && !value.is_empty() {
                                    series.category_formula =
                                        bounded_string(&value, PPTX_MAX_CHART_FORMULA_CHARS);
                                }
                            }
                            PptxChartZone::Value
                                if series.value_formula.is_empty() && !value.is_empty() =>
                            {
                                series.value_formula =
                                    bounded_string(&value, PPTX_MAX_CHART_FORMULA_CHARS);
                            }
                            _ => {}
                        }
                    }
                    formula_buf.clear();
                }
                if local == "pt" {
                    current_point_index = None;
                }
                if local == "ser" && series_depth == Some(depth) {
                    if let Some(series) = current_series.take() {
                        summary.series.push(series);
                    }
                    series_depth = None;
                    zone = PptxChartZone::None;
                    zone_depth = None;
                    current_point_index = None;
                }
                if zone_depth == Some(depth) {
                    zone = PptxChartZone::None;
                    zone_depth = None;
                    current_point_index = None;
                }
                if title_depth == Some(depth) && local == "title" {
                    title_depth = None;
                }
                depth = depth.saturating_sub(1);
            }
            Ok(Event::Eof) => break,
            Ok(_) => {}
            Err(error) => return Err(error.to_string()),
        }
    }
    let title = bounded_string(&normalize_text(title_buf.trim().to_string()), 256);
    summary.title = title;
    Ok((summary, truncated))
}

fn join_chart_points(points: &BTreeMap<usize, String>) -> (String, bool) {
    let mut output = String::new();
    let mut truncated = false;
    for value in points.values() {
        if !output.is_empty() && bounded_push_chars(&mut output, "|", PPTX_MAX_METADATA_VALUE_CHARS)
        {
            truncated = true;
            break;
        }
        if bounded_push_chars(&mut output, value, PPTX_MAX_METADATA_VALUE_CHARS) {
            truncated = true;
            break;
        }
    }
    (output, truncated)
}

fn insert_pptx_chart_metadata(
    metadata: &mut PptxMetadata,
    index: usize,
    summary: &PptxChartSummary,
    chart_truncated: bool,
) {
    let prefix = format!("chart[{index}]");
    metadata
        .values
        .insert(format!("{prefix}/present"), "true".to_string());
    if !summary.types.is_empty() {
        metadata
            .values
            .insert(format!("{prefix}/types"), summary.types.join(","));
    }
    if !summary.title.is_empty() {
        metadata
            .values
            .insert(format!("{prefix}/title"), summary.title.clone());
    }
    metadata.values.insert(
        format!("{prefix}/series-count"),
        summary.series.len().to_string(),
    );
    for (series_index, series) in summary.series.iter().enumerate() {
        let series_prefix = format!("{prefix}/series[{}]", series_index + 1);
        metadata
            .values
            .insert(format!("{series_prefix}/name"), series.name.clone());
        let (categories, category_truncated) = join_chart_points(&series.categories);
        if !categories.is_empty() {
            metadata
                .values
                .insert(format!("{series_prefix}/categories"), categories);
        }
        let (values, value_truncated) = join_chart_points(&series.values);
        if !values.is_empty() {
            metadata
                .values
                .insert(format!("{series_prefix}/values"), values);
        }
        if category_truncated || value_truncated {
            metadata.truncated = true;
        }
        if !series.category_formula.is_empty() {
            metadata.values.insert(
                format!("{series_prefix}/category-formula"),
                series.category_formula.clone(),
            );
        }
        if !series.value_formula.is_empty() {
            metadata.values.insert(
                format!("{series_prefix}/value-formula"),
                series.value_formula.clone(),
            );
        }
    }
    if chart_truncated {
        metadata.truncated = true;
        metadata
            .values
            .insert(format!("{prefix}/truncated"), "true".to_string());
    }
}

fn add_pptx_part_summaries(
    package: &Package<'_>,
    prefix: &str,
    directory: &str,
    max_parts: usize,
    metadata: &mut PptxMetadata,
) -> std::result::Result<(), String> {
    let mut parts: Vec<String> = package
        .names
        .iter()
        .filter(|name| name.starts_with(directory) && name.ends_with(".xml"))
        .cloned()
        .collect();
    parts.sort_by(|left, right| natural_cmp(left, right).then_with(|| left.cmp(right)));
    if parts.len() > max_parts {
        metadata.truncated = true;
        parts.truncate(max_parts);
    }
    for (index, part) in parts.iter().enumerate() {
        let xml = package.read_text(part)?;
        let mut summary = parse_pptx_part_summary_xml(&xml)?;
        let (relationships, rels_truncated) = parse_pptx_part_relationships_summary(package, part)?;
        summary.relationships = relationships;
        let part_truncated = summary.truncated || rels_truncated;
        if part_truncated {
            metadata.truncated = true;
        }
        let key = format!("{prefix}[{}]", index + 1);
        metadata
            .values
            .insert(format!("{key}/present"), "true".to_string());
        if !summary.name.is_empty() {
            metadata.values.insert(format!("{key}/name"), summary.name);
        }
        if !summary.text.is_empty() {
            metadata.values.insert(format!("{key}/text"), summary.text);
        }
        if !summary.styles.is_empty() {
            metadata
                .values
                .insert(format!("{key}/styles"), summary.styles);
        }
        if !summary.relationships.is_empty() {
            metadata
                .values
                .insert(format!("{key}/relationships"), summary.relationships);
        }
        if part_truncated {
            metadata
                .values
                .insert(format!("{key}/truncated"), "true".to_string());
        }
    }
    Ok(())
}

fn parse_pptx_metadata(package: &Package<'_>) -> std::result::Result<PptxMetadata, String> {
    let mut metadata = PptxMetadata::default();
    if package.contains("ppt/presentation.xml") {
        let xml = package.read_text("ppt/presentation.xml")?;
        let info = parse_pptx_presentation_info(&xml)?;
        if info.truncated {
            metadata.truncated = true;
        }
        if let Some(size) = info.slide_size {
            metadata
                .values
                .insert("presentation/slide-size".to_string(), size);
        }
        if let Some(kind) = info.slide_size_type {
            metadata
                .values
                .insert("presentation/slide-size-type".to_string(), kind);
        }
        if !info.sections.is_empty() {
            metadata.values.insert(
                "sections/count".to_string(),
                info.sections.len().to_string(),
            );
        }
        for (index, section) in info.sections.iter().enumerate() {
            let number = index + 1;
            metadata
                .values
                .insert(format!("section[{number}]/name"), section.name.clone());
            metadata.values.insert(
                format!("section[{number}]/slide-ids"),
                section.slide_ids.join(","),
            );
            let mut slide_indices = Vec::new();
            for id in &section.slide_ids {
                if let Some(position) = info.slide_ids.iter().position(|candidate| candidate == id)
                {
                    slide_indices.push((position + 1).to_string());
                }
            }
            if !slide_indices.is_empty() {
                metadata.values.insert(
                    format!("section[{number}]/slide-indices"),
                    slide_indices.join(","),
                );
            }
        }
    }

    let mut authors = BTreeMap::new();
    for part in ["ppt/commentAuthors.xml", "ppt/authors.xml"] {
        if package.contains(part) {
            let xml = package.read_text(part)?;
            authors.extend(parse_comment_authors(&xml)?);
        }
    }
    let mut comment_parts: Vec<String> = package
        .names
        .iter()
        .filter(|name| name.starts_with("ppt/comments/") && name.ends_with(".xml"))
        .cloned()
        .collect();
    comment_parts.sort_by(|left, right| natural_cmp(left, right).then_with(|| left.cmp(right)));
    if comment_parts.len() > PPTX_MAX_COMMENT_PARTS {
        metadata.truncated = true;
        comment_parts.truncate(PPTX_MAX_COMMENT_PARTS);
    }
    let mut comment_index = 0usize;
    for part in comment_parts {
        let xml = package.read_text(&part)?;
        let (comments, comments_truncated) = parse_pptx_comments_xml(&xml, &authors)?;
        if comments_truncated {
            metadata.truncated = true;
        }
        for comment in comments {
            if comment_index >= PPTX_MAX_COMMENTS {
                metadata.truncated = true;
                break;
            }
            comment_index += 1;
            let prefix = format!("comment[{comment_index}]");
            metadata
                .values
                .insert(format!("{prefix}/author"), comment.author);
            metadata
                .values
                .insert(format!("{prefix}/text"), comment.text);
            if !comment.date.is_empty() {
                metadata
                    .values
                    .insert(format!("{prefix}/date"), comment.date);
            }
            if !comment.index.is_empty() {
                metadata
                    .values
                    .insert(format!("{prefix}/index"), comment.index);
            }
        }
        if comment_index >= PPTX_MAX_COMMENTS {
            break;
        }
    }

    add_pptx_part_summaries(
        package,
        "layout",
        "ppt/slideLayouts/",
        PPTX_MAX_LAYOUTS,
        &mut metadata,
    )?;
    add_pptx_part_summaries(
        package,
        "master",
        "ppt/slideMasters/",
        PPTX_MAX_MASTERS,
        &mut metadata,
    )?;

    let mut chart_parts: Vec<String> = package
        .names
        .iter()
        .filter(|name| name.starts_with("ppt/charts/") && name.ends_with(".xml"))
        .cloned()
        .collect();
    chart_parts.sort_by(|left, right| natural_cmp(left, right).then_with(|| left.cmp(right)));
    if chart_parts.len() > PPTX_MAX_CHARTS {
        metadata.truncated = true;
        chart_parts.truncate(PPTX_MAX_CHARTS);
    }
    for (index, part) in chart_parts.iter().enumerate() {
        let xml = package.read_text(part)?;
        let (summary, chart_truncated) = parse_pptx_chart_xml(&xml)?;
        let number = index + 1;
        let prefix = format!("chart[{number}]");
        let rels_name = part_rels_name(part);
        if package.contains(&rels_name) {
            let rels_xml = package.read_text(&rels_name)?;
            let rels = relationships_full(&rels_xml)?;
            let relation = summary
                .external_data_id
                .as_deref()
                .and_then(|id| rels.iter().find(|relationship| relationship.id == id))
                .or_else(|| {
                    rels.iter().find(|relationship| {
                        if relationship.external {
                            return false;
                        }
                        let lower = relationship.target.to_ascii_lowercase();
                        relationship.kind.ends_with("/package")
                            || relationship.kind.ends_with("/oleObject")
                            || lower.ends_with(".xlsx")
                            || lower.ends_with(".xlsm")
                            || lower.ends_with(".xlsb")
                            || lower.ends_with(".xls")
                    })
                });
            if let Some(relationship) = relation
                && !relationship.external
            {
                let target = resolve_part_path(part_directory(part), &relationship.target);
                metadata.values.insert(
                    format!("{prefix}/workbook-path"),
                    bounded_string(&target, PPTX_MAX_METADATA_VALUE_CHARS),
                );
                let present = package.contains(&target);
                metadata
                    .values
                    .insert(format!("{prefix}/workbook-present"), present.to_string());
                if present {
                    match package.hash_entry(&target) {
                        Ok(Some((hash, size))) => {
                            metadata
                                .values
                                .insert(format!("{prefix}/workbook-sha256"), hash);
                            metadata
                                .values
                                .insert(format!("{prefix}/workbook-size"), size.to_string());
                        }
                        Ok(None) => metadata.input_incomplete = true,
                        Err(error) if is_budget_error(&error) => return Err(error),
                        Err(_) => metadata.input_incomplete = true,
                    }
                }
            }
        }
        metadata
            .values
            .entry(format!("{prefix}/workbook-present"))
            .or_insert_with(|| "false".to_string());
        insert_pptx_chart_metadata(&mut metadata, number, &summary, chart_truncated);
    }
    Ok(metadata)
}

/// Compares two PPTX packages by slide, then by shape inside each slide.
pub fn compare_pptx_documents_with_budget(
    left: &[u8],
    right: &[u8],
    max_slides: usize,
    max_table_rows: usize,
    budget: Arc<ResourceBudget>,
    max_entry_bytes: u64,
) -> std::result::Result<PresentationDiff, String> {
    let (left_result, right_result) = crate::parallel::join(
        || {
            let package = Package::with_limits(left, Some(budget.clone()), max_entry_bytes)?;
            parse_pptx_slides(&package, max_slides)
        },
        || {
            let package = Package::with_limits(right, Some(budget.clone()), max_entry_bytes)?;
            parse_pptx_slides(&package, max_slides)
        },
    );
    let left_parsed = left_result?;
    let right_parsed = right_result?;
    let left_slides = &left_parsed.slides;
    let right_slides = &right_parsed.slides;
    let left_keys: Vec<String> = left_slides.iter().map(slide_fingerprint).collect();
    let right_keys: Vec<String> = right_slides.iter().map(slide_fingerprint).collect();
    let (left_match, right_match, moved) = align_keys(&left_keys, &right_keys);

    let mut slides = Vec::new();
    let mut slides_added = 0usize;
    let mut slides_removed = 0usize;
    let mut slides_moved = 0usize;
    for (right_index, matched) in right_match.iter().enumerate() {
        let right_slide = &right_slides[right_index];
        match matched {
            Some(left_index) => {
                let left_slide = &left_slides[*left_index];
                let shapes = compare_shapes(
                    &left_slide.shapes,
                    &right_slide.shapes,
                    right_index + 1,
                    max_table_rows,
                );
                let notes = match (&left_slide.notes, &right_slide.notes) {
                    (Some(left_notes), Some(right_notes)) if left_notes != right_notes => {
                        Some(text::compare_text(left_notes, right_notes, 1, 40))
                    }
                    (None, Some(right_notes)) if !right_notes.is_empty() => {
                        Some(text::compare_text("", right_notes, 1, 40))
                    }
                    (Some(left_notes), None) if !left_notes.is_empty() => {
                        Some(text::compare_text(left_notes, "", 1, 40))
                    }
                    _ => None,
                };
                let layout = match (&left_slide.layout, &right_slide.layout) {
                    (left_layout, right_layout) if left_layout != right_layout => {
                        Some(FieldChange {
                            path: format!("slide[{}]/layout", right_index + 1),
                            left: left_layout.clone(),
                            right: right_layout.clone(),
                        })
                    }
                    _ => None,
                };
                let visibility = (left_slide.hidden != right_slide.hidden).then(|| FieldChange {
                    path: format!("slide[{}]/hidden", right_index + 1),
                    left: Some(left_slide.hidden.to_string()),
                    right: Some(right_slide.hidden.to_string()),
                });
                let is_moved = moved.contains(left_index);
                if !is_moved
                    && shapes.is_empty()
                    && notes.is_none()
                    && layout.is_none()
                    && visibility.is_none()
                    && left_slide.title == right_slide.title
                {
                    continue;
                }
                if is_moved {
                    slides_moved += 1;
                }
                slides.push(SlideChange {
                    left_index: Some(left_slide.index + 1),
                    right_index: Some(right_slide.index + 1),
                    title: right_slide.title.clone().or(left_slide.title.clone()),
                    change: if is_moved {
                        ChangeKind::Moved
                    } else {
                        ChangeKind::Changed
                    },
                    moved_from: is_moved.then_some(left_slide.index + 1),
                    layout,
                    visibility,
                    shapes,
                    notes,
                });
            }
            None => {
                slides_added += 1;
                slides.push(SlideChange {
                    left_index: None,
                    right_index: Some(right_slide.index + 1),
                    title: right_slide.title.clone(),
                    change: ChangeKind::Added,
                    moved_from: None,
                    layout: None,
                    visibility: None,
                    shapes: compare_shapes(
                        &[],
                        &right_slide.shapes,
                        right_index + 1,
                        max_table_rows,
                    ),
                    notes: None,
                });
            }
        }
    }
    for (left_index, matched) in left_match.iter().enumerate() {
        if matched.is_none() {
            slides_removed += 1;
            let left_slide = &left_slides[left_index];
            slides.push(SlideChange {
                left_index: Some(left_slide.index + 1),
                right_index: None,
                title: left_slide.title.clone(),
                change: ChangeKind::Removed,
                moved_from: None,
                layout: None,
                visibility: None,
                shapes: Vec::new(),
                notes: None,
            });
        }
    }

    let metadata_changes =
        compare_metadata(&left_parsed.metadata.values, &right_parsed.metadata.values);
    if !metadata_changes.is_empty() {
        let shapes = metadata_changes
            .into_iter()
            .map(|field| ShapeChange {
                path: field.path.clone(),
                name: field.path.clone(),
                kind: "metadata".to_string(),
                change: ChangeKind::Changed,
                geometry: Some(field),
                font: None,
                text: None,
                table: None,
                media: None,
            })
            .collect();
        slides.push(SlideChange {
            left_index: None,
            right_index: None,
            title: Some("presentation metadata".to_string()),
            change: ChangeKind::Changed,
            moved_from: None,
            layout: None,
            visibility: None,
            shapes,
            notes: None,
        });
    }

    Ok(PresentationDiff {
        format: "pptx".to_string(),
        left_slides: left_slides.len(),
        right_slides: right_slides.len(),
        slides_added,
        slides_removed,
        slides_moved,
        slides,
        truncated: left_parsed.truncated || right_parsed.truncated,
        input_truncated: left_parsed.input_truncated || right_parsed.input_truncated,
    })
}

/// Extracts bounded presentation-level PPTX metadata (slide size, comments,
/// sections, layout/master summaries and semantic chart data) for one package.
pub fn extract_pptx_metadata(
    bytes: &[u8],
) -> std::result::Result<BTreeMap<String, String>, String> {
    let package = Package::new(bytes)?;
    Ok(parse_pptx_metadata(&package)?.values)
}

fn parse_pptx_slides(
    package: &Package<'_>,
    max_slides: usize,
) -> std::result::Result<ParsedPptx, String> {
    let order = slide_part_order(package)?;
    let truncated = order.len() > max_slides;
    let mut input_incomplete = false;
    let mut media_cache: BTreeMap<String, (String, u64)> = BTreeMap::new();
    let mut slides = Vec::new();
    for (index, (part, hidden)) in order.iter().take(max_slides).enumerate() {
        let xml = package.read_text(part)?;
        let xml_hidden = slide_hidden_from_xml(&xml)?;
        let mut shapes = parse_slide_shapes(&xml)?;
        let SlideRelations {
            targets,
            notes: notes_part,
            layout,
        } = slide_relations(package, part)?;
        let base = part_directory(part);
        for shape in &mut shapes {
            let Some(media_id) = shape.media.clone() else {
                continue;
            };
            let Some(target) = targets.get(&media_id) else {
                // The shape references media that is not in the slide's
                // relationships, so its bytes cannot be compared.
                input_incomplete = true;
                continue;
            };
            let target = resolve_part_path(base, target);
            if let Some((hash, size)) = media_cache.get(&target) {
                shape.media_sha256 = Some(hash.clone());
                shape.media_size = Some(*size);
            } else {
                match package.hash_entry(&target) {
                    Ok(Some((hash, size))) => {
                        shape.media_sha256 = Some(hash.clone());
                        shape.media_size = Some(size);
                        media_cache.insert(target.clone(), (hash, size));
                    }
                    Ok(None) => input_incomplete = true,
                    Err(error) if is_budget_error(&error) => return Err(error),
                    Err(_) => input_incomplete = true,
                }
            }
            shape.media = Some(target);
        }
        let notes = match notes_part.as_deref() {
            Some(notes_part) => match package.read_text(notes_part) {
                Ok(notes_xml) => match extract_notes_text(&notes_xml) {
                    Ok(notes) if !notes.is_empty() => Some(notes),
                    Ok(_) => None,
                    Err(_) => {
                        input_incomplete = true;
                        None
                    }
                },
                Err(error) if is_budget_error(&error) => return Err(error),
                Err(_) => {
                    input_incomplete = true;
                    None
                }
            },
            None => None,
        };
        let title = shapes
            .iter()
            .find(|shape| shape.kind == "title" && !shape.text.trim().is_empty())
            .map(|shape| first_line(&shape.text))
            .or_else(|| {
                shapes
                    .iter()
                    .find(|shape| !shape.text.trim().is_empty())
                    .map(|shape| first_line(&shape.text))
            });
        slides.push(ParsedSlide {
            index,
            hidden: *hidden || xml_hidden,
            title,
            shapes,
            notes,
            layout,
        });
    }
    let metadata = parse_pptx_metadata(package)?;
    Ok(ParsedPptx {
        slides,
        truncated: truncated || metadata.truncated,
        input_truncated: input_incomplete || metadata.input_incomplete,
        metadata,
    })
}

#[derive(Debug, Default, Clone)]
struct PptGroupFrame {
    off: Option<(f64, f64)>,
    ext: Option<(f64, f64)>,
    ch_off: Option<(f64, f64)>,
    ch_ext: Option<(f64, f64)>,
    transform_attrs: String,
}

fn parse_measure_pair(event: &BytesStart<'_>, x_key: &str, y_key: &str) -> Option<(f64, f64)> {
    let x = attribute_value(event, x_key)?.parse::<f64>().ok()?;
    let y = attribute_value(event, y_key)?.parse::<f64>().ok()?;
    Some((x, y))
}

fn format_ppt_measure(value: f64) -> String {
    if value.abs() < 0.0005 {
        return "0".to_string();
    }
    let rounded = value.round();
    if (value - rounded).abs() < 0.0005 {
        return format!("{rounded:.0}");
    }
    let mut text = format!("{value:.2}");
    while text.ends_with('0') {
        text.pop();
    }
    if text.ends_with('.') {
        text.pop();
    }
    text
}

/// Compose ancestor group transforms from child coordinate space to slide
/// coordinates: `(scale_x, scale_y, translate_x, translate_y)`.
fn group_transform(groups: &[PptGroupFrame]) -> (f64, f64, f64, f64) {
    let (mut sx, mut sy, mut tx, mut ty) = (1.0, 1.0, 0.0, 0.0);
    for group in groups {
        let (gsx, gsy) = match (group.ext, group.ch_ext) {
            (Some((ext_cx, ext_cy)), Some((ch_cx, ch_cy))) => (
                if ch_cx != 0.0 { ext_cx / ch_cx } else { 1.0 },
                if ch_cy != 0.0 { ext_cy / ch_cy } else { 1.0 },
            ),
            _ => (1.0, 1.0),
        };
        let (off_x, off_y) = group.off.unwrap_or((0.0, 0.0));
        let (ch_off_x, ch_off_y) = group.ch_off.unwrap_or((0.0, 0.0));
        let gtx = off_x - ch_off_x * gsx;
        let gty = off_y - ch_off_y * gsy;
        tx += sx * gtx;
        ty += sy * gty;
        sx *= gsx;
        sy *= gsy;
    }
    (sx, sy, tx, ty)
}

fn ppt_off_position(event: &BytesStart<'_>, groups: &[PptGroupFrame]) -> Option<String> {
    let x = attribute_value(event, "x").unwrap_or_else(|| "?".to_string());
    let y = attribute_value(event, "y").unwrap_or_else(|| "?".to_string());
    if groups.is_empty() {
        return Some(format!("pos({x},{y})"));
    }
    let (Ok(x), Ok(y)) = (x.parse::<f64>(), y.parse::<f64>()) else {
        return Some(format!("pos({x},{y})"));
    };
    let (sx, sy, tx, ty) = group_transform(groups);
    Some(format!(
        "pos({},{})",
        format_ppt_measure(sx * x + tx),
        format_ppt_measure(sy * y + ty)
    ))
}

fn ppt_ext_size(event: &BytesStart<'_>, groups: &[PptGroupFrame]) -> Option<String> {
    let width = attribute_value(event, "cx").unwrap_or_else(|| "?".to_string());
    let height = attribute_value(event, "cy").unwrap_or_else(|| "?".to_string());
    if groups.is_empty() {
        return Some(format!("size({width},{height})"));
    }
    let (Ok(width), Ok(height)) = (width.parse::<f64>(), height.parse::<f64>()) else {
        return Some(format!("size({width},{height})"));
    };
    let (sx, sy, _, _) = group_transform(groups);
    Some(format!(
        "size({},{})",
        format_ppt_measure(sx * width),
        format_ppt_measure(sy * height)
    ))
}

fn ppt_transform_attributes(event: &BytesStart<'_>) -> String {
    let mut parts = Vec::new();
    if let Some(rotation) = attribute_value(event, "rot")
        && !rotation.parse::<f64>().is_ok_and(|value| value == 0.0)
    {
        parts.push(format!("rot({rotation})"));
    }
    for key in ["flipH", "flipV"] {
        if attribute_value(event, key).is_some_and(|value| matches!(value.as_str(), "1" | "true")) {
            parts.push(key.to_string());
        }
    }
    parts.join(" ")
}

fn apply_ppt_geometry_metadata(
    shape: &mut ParsedShape,
    shape_attrs: &str,
    groups: &[PptGroupFrame],
) {
    let mut suffix = shape_attrs.to_string();
    let group_attrs: Vec<&str> = groups
        .iter()
        .map(|group| group.transform_attrs.as_str())
        .filter(|attrs| !attrs.is_empty())
        .collect();
    if !group_attrs.is_empty() {
        if !suffix.is_empty() {
            suffix.push(' ');
        }
        suffix.push_str("group(");
        suffix.push_str(&group_attrs.join(";"));
        suffix.push(')');
    }
    if suffix.is_empty() {
        return;
    }
    match &mut shape.geometry {
        Some(geometry) if !geometry.is_empty() => {
            geometry.push(' ');
            geometry.push_str(&suffix);
        }
        _ => shape.geometry = Some(suffix),
    }
}

fn merge_ppt_font_tags(shape: &mut ParsedShape, font_tags: &mut BTreeSet<String>) {
    if font_tags.is_empty() {
        return;
    }
    let mut tags: BTreeSet<String> = shape
        .font_metrics
        .take()
        .unwrap_or_default()
        .split(',')
        .filter(|tag| !tag.is_empty())
        .map(str::to_string)
        .collect();
    tags.extend(std::mem::take(font_tags));
    shape.font_metrics = Some(tags.into_iter().collect::<Vec<_>>().join(","));
}

fn parse_slide_shapes(xml: &str) -> std::result::Result<Vec<ParsedShape>, String> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut shapes = Vec::new();
    let mut current: Option<ParsedShape> = None;
    let mut groups: Vec<PptGroupFrame> = Vec::new();
    let mut xfrm_depth = 0usize;
    let mut ext_lst_depth = 0usize;
    let mut shape_xfrm_attrs = String::new();
    let mut in_text = false;
    let mut in_table = false;
    let mut in_cell = false;
    let mut in_run_props = false;
    let mut font_tags: BTreeSet<String> = BTreeSet::new();
    let mut table_rows: Vec<Vec<String>> = Vec::new();
    let mut row: Vec<String> = Vec::new();
    let mut cell = String::new();

    loop {
        match reader.read_event() {
            Ok(Event::Start(event)) => match event.local_name().as_ref() {
                "grpSp" => groups.push(PptGroupFrame::default()),
                "sp" | "pic" | "graphicFrame" if current.is_none() => {
                    current = Some(ParsedShape {
                        kind: if event.local_name().as_ref() == "pic" {
                            "picture".to_string()
                        } else {
                            "shape".to_string()
                        },
                        ..ParsedShape::default()
                    });
                    shape_xfrm_attrs.clear();
                    font_tags.clear();
                }
                "xfrm" => {
                    xfrm_depth += 1;
                    if ext_lst_depth == 0 {
                        if current.is_some() {
                            shape_xfrm_attrs = ppt_transform_attributes(&event);
                        } else if let Some(group) = groups.last_mut() {
                            group.transform_attrs = ppt_transform_attributes(&event);
                        }
                    }
                }
                "extLst" => ext_lst_depth += 1,
                "cNvPr" => {
                    if let Some(shape) = &mut current
                        && let Some(name) = attribute_value(&event, "name")
                    {
                        shape.name = name;
                    }
                }
                "ph" => {
                    if let Some(shape) = &mut current
                        && let Some(kind) = attribute_value(&event, "type")
                    {
                        shape.kind = if matches!(kind.as_str(), "title" | "ctrTitle") {
                            "title".to_string()
                        } else {
                            kind
                        };
                    }
                }
                "off" if xfrm_depth > 0 && ext_lst_depth == 0 => {
                    if let Some(shape) = &mut current {
                        if let Some(position) = ppt_off_position(&event, &groups) {
                            shape.geometry = Some(position);
                        }
                    } else if let Some(group) = groups.last_mut() {
                        group.off = parse_measure_pair(&event, "x", "y");
                    }
                }
                "ext" if xfrm_depth > 0 && ext_lst_depth == 0 => {
                    if let Some(shape) = &mut current {
                        if let Some(size) = ppt_ext_size(&event, &groups) {
                            let prefix = shape.geometry.take().unwrap_or_default();
                            shape.geometry = Some(if prefix.is_empty() {
                                size
                            } else {
                                format!("{prefix} {size}")
                            });
                        }
                    } else if let Some(group) = groups.last_mut() {
                        group.ext = parse_measure_pair(&event, "cx", "cy");
                    }
                }
                "chOff" if xfrm_depth > 0 && ext_lst_depth == 0 => {
                    if current.is_none()
                        && let Some(group) = groups.last_mut()
                    {
                        group.ch_off = parse_measure_pair(&event, "x", "y");
                    }
                }
                "chExt" if xfrm_depth > 0 && ext_lst_depth == 0 => {
                    if current.is_none()
                        && let Some(group) = groups.last_mut()
                    {
                        group.ch_ext = parse_measure_pair(&event, "cx", "cy");
                    }
                }
                "rPr" | "defRPr" => {
                    in_run_props = true;
                    apply_ppt_run_attributes(&event, &mut font_tags);
                }
                "latin" if in_run_props => {
                    if let Some(typeface) = attribute_value(&event, "typeface") {
                        font_tags.insert(format!("font:{typeface}"));
                    }
                }
                "srgbClr" if in_run_props => {
                    if let Some(value) = attribute_value(&event, "val") {
                        font_tags.insert(format!("color:{value}"));
                    }
                }
                "schemeClr" if in_run_props => {
                    if let Some(value) = attribute_value(&event, "val") {
                        font_tags.insert(format!("color:scheme:{value}"));
                    }
                }
                "tbl" if current.is_some() => {
                    in_table = true;
                    table_rows.clear();
                }
                "tr" if in_table => row.clear(),
                "tc" if in_table => {
                    cell.clear();
                    in_cell = true;
                }
                "t" => in_text = true,
                "blip" => {
                    if let Some(shape) = &mut current
                        && let Some(embed) = attribute_value(&event, "embed")
                    {
                        shape.media = Some(embed);
                        shape.kind = "picture".to_string();
                    }
                }
                "chart" => {
                    if let Some(shape) = &mut current
                        && let Some(id) = attribute_value(&event, "id")
                    {
                        shape.media = Some(id);
                        shape.kind = "chart".to_string();
                    }
                }
                "br" if current.is_some() => {
                    if let Some(shape) = &mut current {
                        if in_table && in_cell {
                            cell.push('\n');
                        } else {
                            shape.text.push('\n');
                        }
                    }
                }
                "tab" if current.is_some() => {
                    if let Some(shape) = &mut current {
                        if in_table && in_cell {
                            cell.push('\t');
                        } else {
                            shape.text.push('\t');
                        }
                    }
                }
                _ => {}
            },
            Ok(Event::Empty(event)) => match event.local_name().as_ref() {
                "xfrm" => {
                    if ext_lst_depth == 0 {
                        if current.is_some() {
                            shape_xfrm_attrs = ppt_transform_attributes(&event);
                        } else if let Some(group) = groups.last_mut() {
                            group.transform_attrs = ppt_transform_attributes(&event);
                        }
                    }
                }
                "off" if xfrm_depth > 0 && ext_lst_depth == 0 => {
                    if let Some(shape) = &mut current {
                        if let Some(position) = ppt_off_position(&event, &groups) {
                            shape.geometry = Some(position);
                        }
                    } else if let Some(group) = groups.last_mut() {
                        group.off = parse_measure_pair(&event, "x", "y");
                    }
                }
                "ext" if xfrm_depth > 0 && ext_lst_depth == 0 => {
                    if let Some(shape) = &mut current {
                        if let Some(size) = ppt_ext_size(&event, &groups) {
                            let prefix = shape.geometry.take().unwrap_or_default();
                            shape.geometry = Some(if prefix.is_empty() {
                                size
                            } else {
                                format!("{prefix} {size}")
                            });
                        }
                    } else if let Some(group) = groups.last_mut() {
                        group.ext = parse_measure_pair(&event, "cx", "cy");
                    }
                }
                "chOff" if xfrm_depth > 0 && ext_lst_depth == 0 => {
                    if current.is_none()
                        && let Some(group) = groups.last_mut()
                    {
                        group.ch_off = parse_measure_pair(&event, "x", "y");
                    }
                }
                "chExt" if xfrm_depth > 0 && ext_lst_depth == 0 => {
                    if current.is_none()
                        && let Some(group) = groups.last_mut()
                    {
                        group.ch_ext = parse_measure_pair(&event, "cx", "cy");
                    }
                }
                "rPr" | "defRPr" => {
                    apply_ppt_run_attributes(&event, &mut font_tags);
                    if let Some(shape) = &mut current {
                        merge_ppt_font_tags(shape, &mut font_tags);
                    }
                    font_tags.clear();
                }
                "latin" if in_run_props => {
                    if let Some(typeface) = attribute_value(&event, "typeface") {
                        font_tags.insert(format!("font:{typeface}"));
                    }
                }
                "srgbClr" if in_run_props => {
                    if let Some(value) = attribute_value(&event, "val") {
                        font_tags.insert(format!("color:{value}"));
                    }
                }
                "schemeClr" if in_run_props => {
                    if let Some(value) = attribute_value(&event, "val") {
                        font_tags.insert(format!("color:scheme:{value}"));
                    }
                }
                "cNvPr" => {
                    if let Some(shape) = &mut current
                        && let Some(name) = attribute_value(&event, "name")
                    {
                        shape.name = name;
                    }
                }
                "ph" => {
                    if let Some(shape) = &mut current
                        && let Some(kind) = attribute_value(&event, "type")
                    {
                        shape.kind = if matches!(kind.as_str(), "title" | "ctrTitle") {
                            "title".to_string()
                        } else {
                            kind
                        };
                    }
                }
                "blip" => {
                    if let Some(shape) = &mut current
                        && let Some(embed) = attribute_value(&event, "embed")
                    {
                        shape.media = Some(embed);
                        shape.kind = "picture".to_string();
                    }
                }
                "chart" => {
                    if let Some(shape) = &mut current
                        && let Some(id) = attribute_value(&event, "id")
                    {
                        shape.media = Some(id);
                        shape.kind = "chart".to_string();
                    }
                }
                "br" => {
                    if let Some(shape) = &mut current {
                        if in_table && in_cell {
                            cell.push('\n');
                        } else {
                            shape.text.push('\n');
                        }
                    }
                }
                "tab" => {
                    if let Some(shape) = &mut current {
                        if in_table && in_cell {
                            cell.push('\t');
                        } else {
                            shape.text.push('\t');
                        }
                    }
                }
                _ => {}
            },
            Ok(Event::Text(event)) if in_text => {
                let value = event.xml_content(XmlVersion::Implicit1_0);
                if in_table {
                    if in_cell {
                        cell.push_str(&value);
                    }
                } else if let Some(shape) = &mut current {
                    shape.text.push_str(&value);
                }
            }
            Ok(Event::CData(event)) if in_text => {
                if in_table {
                    if in_cell {
                        cell.push_str(event.as_ref());
                    }
                } else if let Some(shape) = &mut current {
                    shape.text.push_str(event.as_ref());
                }
            }
            Ok(Event::End(event)) => match event.local_name().as_ref() {
                "xfrm" => xfrm_depth = xfrm_depth.saturating_sub(1),
                "extLst" => ext_lst_depth = ext_lst_depth.saturating_sub(1),
                "grpSp" => {
                    groups.pop();
                }
                "rPr" | "defRPr" => {
                    in_run_props = false;
                    if let Some(shape) = &mut current {
                        merge_ppt_font_tags(shape, &mut font_tags);
                    }
                    font_tags.clear();
                }
                "t" => in_text = false,
                "tc" if in_table => {
                    row.push(cell.trim().to_string());
                    in_cell = false;
                }
                "tr" if in_table => {
                    if !row.is_empty() {
                        table_rows.push(std::mem::take(&mut row));
                    }
                }
                "tbl" if in_table => {
                    in_table = false;
                    if let Some(shape) = &mut current {
                        shape.table = Some(std::mem::take(&mut table_rows));
                        shape.kind = "table".to_string();
                    }
                }
                "p" => {
                    if let Some(shape) = &mut current {
                        if in_table && in_cell {
                            if !cell.ends_with('\n') {
                                cell.push('\n');
                            }
                        } else if !shape.text.ends_with('\n') {
                            shape.text.push('\n');
                        }
                    }
                }
                "sp" | "pic" | "graphicFrame" => {
                    if let Some(mut shape) = current.take() {
                        shape.text = shape.text.trim().to_string();
                        apply_ppt_geometry_metadata(&mut shape, &shape_xfrm_attrs, &groups);
                        shape_xfrm_attrs.clear();
                        if shape.name.is_empty() {
                            shape.name = format!("shape {}", shapes.len() + 1);
                        }
                        if !shape.text.is_empty()
                            || shape.table.as_ref().is_some_and(|rows| !rows.is_empty())
                            || shape.media.is_some()
                        {
                            shapes.push(shape);
                        }
                    }
                }
                _ => {}
            },
            Ok(Event::Eof) => break,
            Ok(_) => {}
            Err(error) => return Err(error.to_string()),
        }
    }
    Ok(shapes)
}

fn slide_fingerprint(slide: &ParsedSlide) -> String {
    let mut value = String::new();
    if let Some(title) = &slide.title {
        value.push_str(title);
        value.push('\n');
    }
    for shape in &slide.shapes {
        value.push_str(&shape.name);
        value.push(':');
        value.push_str(&shape.text);
        value.push('\n');
        if let Some(rows) = &shape.table {
            for row in rows {
                value.push_str(&row.join("\t"));
                value.push('\n');
            }
        }
        if let Some(media) = &shape.media {
            value.push_str(media);
            value.push('\n');
        }
    }
    normalize_text(value)
}

fn align_keys(
    left: &[String],
    right: &[String],
) -> (Vec<Option<usize>>, Vec<Option<usize>>, BTreeSet<usize>) {
    if left.len().saturating_mul(right.len()) > 4_000_000 {
        let mut left_match = vec![None; left.len()];
        let mut right_match = vec![None; right.len()];
        for index in 0..left.len().min(right.len()) {
            left_match[index] = Some(index);
            right_match[index] = Some(index);
        }
        return (left_match, right_match, BTreeSet::new());
    }
    let mut prefix = 0usize;
    while prefix < left.len() && prefix < right.len() && left[prefix] == right[prefix] {
        prefix += 1;
    }
    let left_rest = &left[prefix..];
    let right_rest = &right[prefix..];
    let width = right_rest.len() + 1;
    let mut table = vec![0u32; (left_rest.len() + 1).saturating_mul(width)];
    for left_index in (0..left_rest.len()).rev() {
        for right_index in (0..right_rest.len()).rev() {
            let index = left_index * width + right_index;
            table[index] = if left_rest[left_index] == right_rest[right_index] {
                table[(left_index + 1) * width + right_index + 1] + 1
            } else {
                table[(left_index + 1) * width + right_index]
                    .max(table[left_index * width + right_index + 1])
            };
        }
    }
    let mut left_match = vec![None; left.len()];
    let mut right_match = vec![None; right.len()];
    for index in 0..prefix {
        left_match[index] = Some(index);
        right_match[index] = Some(index);
    }
    let mut moved = BTreeSet::new();
    let (mut left_index, mut right_index) = (0, 0);
    while left_index < left_rest.len() && right_index < right_rest.len() {
        if left_rest[left_index] == right_rest[right_index] {
            left_match[prefix + left_index] = Some(prefix + right_index);
            right_match[prefix + right_index] = Some(prefix + left_index);
            left_index += 1;
            right_index += 1;
        } else if table[(left_index + 1) * width + right_index]
            >= table[left_index * width + right_index + 1]
        {
            left_index += 1;
        } else {
            right_index += 1;
        }
    }
    for candidate in 0..left.len() {
        if left_match[candidate].is_some() {
            continue;
        }
        if let Some(target) = (0..right.len())
            .find(|target| right_match[*target].is_none() && right[*target] == left[candidate])
        {
            left_match[candidate] = Some(target);
            right_match[target] = Some(candidate);
            moved.insert(candidate);
        }
    }
    let unmatched_left: Vec<usize> = (0..left.len())
        .filter(|index| left_match[*index].is_none())
        .collect();
    let unmatched_right: Vec<usize> = (0..right.len())
        .filter(|index| right_match[*index].is_none())
        .collect();
    for (left_block, right_block) in unmatched_left.iter().zip(unmatched_right.iter()) {
        left_match[*left_block] = Some(*right_block);
        right_match[*right_block] = Some(*left_block);
    }
    (left_match, right_match, moved)
}

fn compare_shapes(
    left: &[ParsedShape],
    right: &[ParsedShape],
    slide_index: usize,
    max_table_rows: usize,
) -> Vec<ShapeChange> {
    // Shape names are user-editable and not guaranteed unique. Key duplicates
    // by occurrence as well; a plain name map kept only the last shape and
    // could hide a change in the first one.
    let mut left_by_key: BTreeMap<(&str, usize), &ParsedShape> = BTreeMap::new();
    let mut left_counts: BTreeMap<&str, usize> = BTreeMap::new();
    for shape in left {
        let occurrence = left_counts.entry(shape.name.as_str()).or_default();
        left_by_key.insert((shape.name.as_str(), *occurrence), shape);
        *occurrence += 1;
    }
    let mut right_by_key: BTreeMap<(&str, usize), &ParsedShape> = BTreeMap::new();
    let mut right_counts: BTreeMap<&str, usize> = BTreeMap::new();
    for shape in right {
        let occurrence = right_counts.entry(shape.name.as_str()).or_default();
        right_by_key.insert((shape.name.as_str(), *occurrence), shape);
        *occurrence += 1;
    }
    let keys: BTreeSet<(&str, usize)> = left_by_key
        .keys()
        .chain(right_by_key.keys())
        .copied()
        .collect();
    let mut changes = Vec::new();
    for (name, occurrence) in keys {
        let left_shape = left_by_key.get(&(name, occurrence));
        let right_shape = right_by_key.get(&(name, occurrence));
        let path = if occurrence == 0 {
            format!("slide[{slide_index}]/shape[{name}]")
        } else {
            format!("slide[{slide_index}]/shape[{name}#{}]", occurrence + 1)
        };
        match (left_shape, right_shape) {
            (Some(left_shape), Some(right_shape)) => {
                let text_diff = (left_shape.text != right_shape.text)
                    .then(|| text::compare_text(&left_shape.text, &right_shape.text, 1, 40));
                let table_diff = match (&left_shape.table, &right_shape.table) {
                    (Some(left_rows), Some(right_rows)) => table::compare_tables(
                        &rows_to_csv(left_rows),
                        &rows_to_csv(right_rows),
                        "pptx-table",
                        None,
                        max_table_rows,
                    )
                    .ok(),
                    _ => None,
                };
                let media_path = right_shape
                    .media
                    .clone()
                    .or_else(|| left_shape.media.clone())
                    .unwrap_or_else(|| name.to_string());
                let media = if left_shape.media != right_shape.media {
                    Some(MediaChange {
                        path: media_path,
                        kind: right_shape.kind.clone(),
                        left_sha256: left_shape.media_sha256.clone(),
                        right_sha256: right_shape.media_sha256.clone(),
                        left_size: left_shape.media_size,
                        right_size: right_shape.media_size,
                    })
                } else {
                    match (&left_shape.media_sha256, &right_shape.media_sha256) {
                        (left_hash, right_hash) if left_hash.is_some() || right_hash.is_some() => {
                            if left_hash == right_hash {
                                None
                            } else {
                                Some(MediaChange {
                                    path: media_path,
                                    kind: right_shape.kind.clone(),
                                    left_sha256: left_hash.clone(),
                                    right_sha256: right_hash.clone(),
                                    left_size: left_shape.media_size,
                                    right_size: right_shape.media_size,
                                })
                            }
                        }
                        _ if left_shape.media_size != right_shape.media_size => Some(MediaChange {
                            path: media_path,
                            kind: right_shape.kind.clone(),
                            left_sha256: None,
                            right_sha256: None,
                            left_size: left_shape.media_size,
                            right_size: right_shape.media_size,
                        }),
                        _ => None,
                    }
                };
                let geometry = (left_shape.geometry != right_shape.geometry).then(|| FieldChange {
                    path: format!("{path}/geometry"),
                    left: left_shape.geometry.clone(),
                    right: right_shape.geometry.clone(),
                });
                let font =
                    (left_shape.font_metrics != right_shape.font_metrics).then(|| FieldChange {
                        path: format!("{path}/font"),
                        left: left_shape.font_metrics.clone(),
                        right: right_shape.font_metrics.clone(),
                    });
                if text_diff.is_some()
                    || table_diff.is_some()
                    || media.is_some()
                    || geometry.is_some()
                    || font.is_some()
                    || left_shape.kind != right_shape.kind
                {
                    changes.push(ShapeChange {
                        path,
                        name: name.to_string(),
                        kind: right_shape.kind.clone(),
                        change: ChangeKind::Changed,
                        geometry,
                        font,
                        text: text_diff,
                        table: table_diff,
                        media,
                    });
                }
            }
            (Some(left_shape), None) => changes.push(ShapeChange {
                path,
                name: name.to_string(),
                kind: left_shape.kind.clone(),
                change: ChangeKind::Removed,
                geometry: None,
                font: None,
                text: None,
                table: None,
                media: None,
            }),
            (None, Some(right_shape)) => changes.push(ShapeChange {
                path,
                name: name.to_string(),
                kind: right_shape.kind.clone(),
                change: ChangeKind::Added,
                geometry: None,
                font: None,
                text: None,
                table: None,
                media: None,
            }),
            (None, None) => {}
        }
    }
    changes
}

fn is_word_text_part(name: &str) -> bool {
    if name == "word/document.xml"
        || name == "word/footnotes.xml"
        || name == "word/endnotes.xml"
        || name == "word/comments.xml"
    {
        return true;
    }
    (name.starts_with("word/header") || name.starts_with("word/footer")) && name.ends_with(".xml")
}

fn numbered_parts(names: &[String], prefix: &str, suffix: &str) -> Vec<(u32, String)> {
    names
        .iter()
        .filter_map(|name| {
            let number = name
                .strip_prefix(prefix)?
                .strip_suffix(suffix)?
                .parse::<u32>()
                .ok()?;
            Some((number, name.clone()))
        })
        .collect()
}

fn extract_word_xml(xml: &str) -> std::result::Result<String, String> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut out = String::new();
    let mut in_text = false;
    let mut in_tabs = false;
    let mut table_depth = 0usize;
    let mut depth = 0usize;
    let mut skip_until: Option<usize> = None;

    loop {
        match reader.read_event() {
            Ok(Event::Start(event)) => {
                depth += 1;
                if skip_until.is_some() {
                    continue;
                }
                let local = event.local_name();
                let local_name = local.as_ref();
                if is_ignored_word_subtree(local_name) {
                    skip_until = Some(depth);
                    continue;
                }
                match local_name {
                    "t" => in_text = true,
                    "tabs" => in_tabs = true,
                    "tbl" => {
                        if table_depth == 0 {
                            out.push_str("\n# Table\n");
                        }
                        table_depth += 1;
                    }
                    "tab" | "br" | "cr" if !in_tabs => {
                        if local_name == "tab" {
                            out.push('\t');
                        } else {
                            out.push('\n');
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::End(event)) => {
                let local = event.local_name();
                let local_name = local.as_ref();
                if skip_until.is_some() {
                    if skip_until == Some(depth) {
                        skip_until = None;
                    }
                    depth = depth.saturating_sub(1);
                    continue;
                }
                match local_name {
                    "t" => in_text = false,
                    "tabs" => in_tabs = false,
                    "p" => out.push('\n'),
                    "tc" => out.push('\t'),
                    "tr" => out.push('\n'),
                    "tbl" => {
                        table_depth = table_depth.saturating_sub(1);
                        out.push('\n');
                    }
                    _ => {}
                }
                depth = depth.saturating_sub(1);
            }
            Ok(Event::Empty(event)) => {
                if skip_until.is_some() {
                    continue;
                }
                match event.local_name().as_ref() {
                    "br" => out.push('\n'),
                    "tab" if !in_tabs => out.push('\t'),
                    _ => {}
                }
            }
            Ok(Event::Text(event)) if in_text => {
                if skip_until.is_some() {
                    continue;
                }
                out.push_str(&event.xml_content(quick_xml::XmlVersion::Implicit1_0));
            }
            Ok(Event::CData(event)) if in_text => {
                if skip_until.is_some() {
                    continue;
                }
                out.push_str(event.as_ref());
            }
            Ok(Event::Eof) => break,
            Ok(_) => {}
            Err(error) => return Err(error.to_string()),
        }
    }

    Ok(normalize_text(out))
}

/// A slide is hidden when its root `<p:sld>` carries `show="0"`. Some
/// hand-built decks put the flag on `p:sldId` in `presentation.xml` instead;
/// both are recognized by the caller.
fn slide_hidden_from_xml(xml: &str) -> std::result::Result<bool, String> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);
    loop {
        match reader.read_event() {
            Ok(Event::Start(event)) | Ok(Event::Empty(event)) => {
                if event.local_name().as_ref() != "sld" {
                    return Ok(false);
                }
                return Ok(attribute_value(&event, "show")
                    .is_some_and(|value| matches!(value.as_str(), "0" | "false" | "off")));
            }
            Ok(Event::Eof) => break,
            Ok(_) => {}
            Err(error) => return Err(error.to_string()),
        }
    }
    Ok(false)
}

/// Speaker notes exclude boilerplate placeholders (slide number, date,
/// header and footer) so cached field values do not show up as note changes.
fn extract_notes_text(xml: &str) -> std::result::Result<String, String> {
    let shapes = parse_slide_shapes(xml)?;
    let text = shapes
        .iter()
        .filter(|shape| {
            !matches!(
                shape.kind.as_str(),
                "sldNum" | "dt" | "ftr" | "hdr" | "sldImg"
            )
        })
        .map(|shape| shape.text.trim())
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    Ok(text.trim().to_string())
}

fn extract_slide_text(xml: &str) -> std::result::Result<String, String> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut out = String::new();
    let mut in_text = false;

    loop {
        match reader.read_event() {
            Ok(Event::Start(event)) => {
                if event.local_name().as_ref() == "t" {
                    in_text = true;
                }
            }
            Ok(Event::End(event)) => match event.local_name().as_ref() {
                "t" => in_text = false,
                "p" => out.push('\n'),
                _ => {}
            },
            Ok(Event::Text(event)) if in_text => {
                out.push_str(&event.xml_content(quick_xml::XmlVersion::Implicit1_0));
            }
            Ok(Event::CData(event)) if in_text => {
                out.push_str(event.as_ref());
            }
            Ok(Event::Eof) => break,
            Ok(_) => {}
            Err(error) => return Err(error.to_string()),
        }
    }

    Ok(out.trim().to_string())
}

fn first_line(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("")
        .to_string()
}

fn normalize_text(text: String) -> String {
    if text.is_empty() {
        return text;
    }
    let mut out = String::with_capacity(text.len());
    let mut blank_lines = 0;
    for line in text.lines() {
        let trimmed = line.trim_end();
        if trimmed.is_empty() {
            blank_lines += 1;
            if blank_lines > 1 {
                continue;
            }
        } else {
            blank_lines = 0;
        }
        out.push_str(trimmed);
        out.push('\n');
    }
    let len = out.trim_end().len();
    out.truncate(len);
    out
}

#[cfg(test)]
#[path = "../../tests/unit/diff/documents.rs"]
mod tests;

pub fn compare_mixed_documents(
    left_kind: crate::model::FileKind,
    left: &[u8],
    right_kind: crate::model::FileKind,
    right: &[u8],
    max_blocks: usize,
    max_table_rows: usize,
) -> std::result::Result<DocumentDiff, String> {
    compare_mixed_documents_with_budget(
        left_kind,
        left,
        right_kind,
        right,
        max_blocks,
        max_table_rows,
        Arc::new(ResourceBudget::default()),
        u64::MAX / 2,
    )
}

pub fn compare_odf_documents(
    left: &[u8],
    right: &[u8],
    format: &str,
    max_blocks: usize,
    max_table_rows: usize,
) -> std::result::Result<DocumentDiff, String> {
    compare_odf_documents_with_budget(
        left,
        right,
        format,
        max_blocks,
        max_table_rows,
        Arc::new(ResourceBudget::default()),
        u64::MAX / 2,
    )
}

pub fn compare_docx_documents(
    left: &[u8],
    right: &[u8],
    max_blocks: usize,
    max_table_rows: usize,
) -> std::result::Result<DocumentDiff, String> {
    compare_docx_documents_with_budget(
        left,
        right,
        max_blocks,
        max_table_rows,
        Arc::new(ResourceBudget::default()),
        u64::MAX / 2,
    )
}

pub fn compare_pptx_documents(
    left: &[u8],
    right: &[u8],
    max_slides: usize,
    max_table_rows: usize,
) -> std::result::Result<PresentationDiff, String> {
    compare_pptx_documents_with_budget(
        left,
        right,
        max_slides,
        max_table_rows,
        Arc::new(ResourceBudget::default()),
        u64::MAX / 2,
    )
}
