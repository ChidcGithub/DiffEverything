//! Bounded Visio Drawing (`.vsdx` / `.vsdm`) parser.
//!
//! Reads the OPC package with `Package` limits, parses a bounded XML tree per
//! part, extracts document metadata, page order/sizes, shapes (cells, sections,
//! geometry rows, text), connectors/connects, media hashes plus bounded
//! masters and theme summaries.

use crate::diff::package::Package;
use quick_xml::events::{BytesRef, BytesStart, Event};
use quick_xml::{Reader, XmlVersion};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

const MAX_VISIO_XML_BYTES: usize = 8 * 1024 * 1024;
const MAX_VISIO_DEPTH: usize = 64;
const MAX_VISIO_ELEMENTS: usize = 100_000;
const MAX_VISIO_ATTRIBUTES: usize = 128;
const MAX_VISIO_ATTRIBUTE_LENGTH: usize = 64 * 1024;
const MAX_VISIO_PAGES: usize = 1024;
const MAX_VISIO_SHAPES_PER_PAGE: usize = 20_000;
const MAX_VISIO_CONNECTS: usize = 20_000;
const MAX_VISIO_RELATIONSHIPS: usize = 4096;
const MAX_VISIO_MEDIA: usize = 4096;
const MAX_VISIO_MASTERS: usize = 4096;
const MAX_VISIO_STYLES: usize = 4096;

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

fn read_part_text(
    package: &Package<'_>,
    path: &str,
    max_bytes: usize,
) -> Result<Option<(String, String)>, String> {
    let Some(name) = find_entry(package, path) else {
        return Ok(None);
    };
    let name = name.to_string();
    let bytes = package.read(&name)?;
    if bytes.len() > max_bytes {
        return Err(format!("visio: part {name} exceeds size limit"));
    }
    let text = decode_xml_text(&bytes, &name)?;
    Ok(Some((name, text)))
}

fn parse_attributes(
    start: &BytesStart<'_>,
    context: &str,
) -> Result<BTreeMap<String, String>, String> {
    let mut attributes = BTreeMap::new();
    for attribute in start.attributes() {
        let attribute = attribute.map_err(|error| format!("{context}: {error}"))?;
        if attributes.len() >= MAX_VISIO_ATTRIBUTES {
            return Err(format!("{context}: attribute count limit exceeded"));
        }
        let key = attribute.key.local_name().as_ref().to_string();
        let value = attribute
            .normalized_value(XmlVersion::Implicit1_0)
            .map_err(|error| format!("{context}: {error}"))?
            .into_owned();
        if value.len() > MAX_VISIO_ATTRIBUTE_LENGTH {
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

struct XmlNode {
    name: String,
    attributes: BTreeMap<String, String>,
    text: String,
    children: Vec<XmlNode>,
}

fn attach_node(
    node: XmlNode,
    stack: &mut [XmlNode],
    root: &mut Option<XmlNode>,
) -> Result<(), String> {
    if let Some(parent) = stack.last_mut() {
        parent.children.push(node);
    } else if root.is_none() {
        *root = Some(node);
    } else {
        return Err("multiple root elements".to_string());
    }
    Ok(())
}

fn parse_xml_tree(xml: &str, context: &str) -> Result<XmlNode, String> {
    let mut reader = Reader::from_str(xml);
    let config = reader.config_mut();
    config.trim_text(false);
    config.check_end_names = true;
    let mut stack: Vec<XmlNode> = Vec::new();
    let mut root: Option<XmlNode> = None;
    let mut elements = 0usize;
    loop {
        match reader.read_event() {
            Ok(Event::Start(start)) => {
                elements = elements.saturating_add(1);
                if elements > MAX_VISIO_ELEMENTS {
                    return Err(format!("{context}: XML element limit exceeded"));
                }
                if stack.len() >= MAX_VISIO_DEPTH {
                    return Err(format!("{context}: XML nesting limit exceeded"));
                }
                let attributes = parse_attributes(&start, context)?;
                stack.push(XmlNode {
                    name: start.local_name().as_ref().to_string(),
                    attributes,
                    text: String::new(),
                    children: Vec::new(),
                });
            }
            Ok(Event::Empty(start)) => {
                elements = elements.saturating_add(1);
                if elements > MAX_VISIO_ELEMENTS {
                    return Err(format!("{context}: XML element limit exceeded"));
                }
                if stack.len() >= MAX_VISIO_DEPTH {
                    return Err(format!("{context}: XML nesting limit exceeded"));
                }
                let attributes = parse_attributes(&start, context)?;
                let node = XmlNode {
                    name: start.local_name().as_ref().to_string(),
                    attributes,
                    text: String::new(),
                    children: Vec::new(),
                };
                attach_node(node, &mut stack, &mut root)
                    .map_err(|error| format!("{context}: {error}"))?;
            }
            Ok(Event::End(_)) => {
                let Some(node) = stack.pop() else {
                    return Err(format!("{context}: unexpected closing tag"));
                };
                attach_node(node, &mut stack, &mut root)
                    .map_err(|error| format!("{context}: {error}"))?;
            }
            Ok(Event::Text(event)) => {
                if let Some(node) = stack.last_mut() {
                    let value = event.xml_content(XmlVersion::Implicit1_0);
                    node.text.push_str(&value);
                }
            }
            Ok(Event::CData(event)) => {
                if let Some(node) = stack.last_mut() {
                    node.text.push_str(event.as_ref());
                }
            }
            Ok(Event::GeneralRef(event)) => {
                if let Some(node) = stack.last_mut() {
                    let value = xml_reference_text(&event)?;
                    node.text.push_str(&value);
                }
            }
            Ok(Event::DocType(_)) => {
                return Err(format!("{context}: DOCTYPE is not allowed"));
            }
            Ok(Event::Eof) => break,
            Ok(_) => {}
            Err(error) => return Err(format!("{context}: {error}")),
        }
    }
    if !stack.is_empty() {
        return Err(format!("{context}: unclosed XML elements"));
    }
    root.ok_or_else(|| format!("{context}: XML has no root element"))
}

fn read_xml_tree(package: &Package<'_>, path: &str) -> Result<Option<(String, XmlNode)>, String> {
    let Some((name, text)) = read_part_text(package, path, MAX_VISIO_XML_BYTES)? else {
        return Ok(None);
    };
    let tree = parse_xml_tree(&text, &name)?;
    Ok(Some((name, tree)))
}

fn node_attr<'a>(node: &'a XmlNode, name: &str) -> Option<&'a str> {
    attribute(&node.attributes, name)
}

fn named_child<'a>(node: &'a XmlNode, name: &str) -> Option<&'a XmlNode> {
    node.children
        .iter()
        .find(|child| child.name.eq_ignore_ascii_case(name))
}

fn named_children<'a>(node: &'a XmlNode, name: &str) -> Vec<&'a XmlNode> {
    node.children
        .iter()
        .filter(|child| child.name.eq_ignore_ascii_case(name))
        .collect()
}

fn find_first<'a>(node: &'a XmlNode, name: &str) -> Option<&'a XmlNode> {
    if node.name.eq_ignore_ascii_case(name) {
        return Some(node);
    }
    for child in &node.children {
        if let Some(found) = find_first(child, name) {
            return Some(found);
        }
    }
    None
}

fn collect_text(node: &XmlNode, out: &mut String) {
    out.push_str(&node.text);
    for child in &node.children {
        collect_text(child, out);
    }
}

fn node_text(node: &XmlNode) -> String {
    let mut text = String::new();
    collect_text(node, &mut text);
    text
}

fn parse_number(raw: &str) -> Option<f64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let parsed = trimmed
        .parse::<f64>()
        .ok()
        .or_else(|| trimmed.split_whitespace().next()?.parse::<f64>().ok())?;
    parsed.is_finite().then_some(parsed)
}

fn cells_from_node(node: &XmlNode) -> BTreeMap<String, String> {
    let mut cells = BTreeMap::new();
    for child in &node.children {
        if child.name.eq_ignore_ascii_case("Cell")
            && let Some(name) = node_attr(child, "N")
        {
            let value = node_attr(child, "V").unwrap_or_default().to_string();
            cells.insert(name.to_string(), value);
        }
    }
    cells
}

fn cells_json(cells: &BTreeMap<String, String>) -> Value {
    let mut map = Map::new();
    for (name, value) in cells {
        map.insert(name.clone(), Value::String(value.clone()));
    }
    Value::Object(map)
}

fn section_json(node: &XmlNode) -> Value {
    let mut section = Map::new();
    if let Some(index) = node_attr(node, "IX") {
        section.insert("index".to_string(), Value::String(index.to_string()));
    }
    let direct_cells = cells_from_node(node);
    if !direct_cells.is_empty() {
        section.insert("cells".to_string(), cells_json(&direct_cells));
    }
    let mut rows = Vec::new();
    for child in &node.children {
        if child.name.eq_ignore_ascii_case("Row") {
            let mut row = Map::new();
            if let Some(index) = node_attr(child, "IX") {
                row.insert("index".to_string(), Value::String(index.to_string()));
            }
            if let Some(row_type) = node_attr(child, "T").filter(|value| !value.is_empty()) {
                row.insert("type".to_string(), Value::String(row_type.to_string()));
            }
            let row_cells = cells_from_node(child);
            row.insert("cells".to_string(), cells_json(&row_cells));
            rows.push(Value::Object(row));
        }
    }
    section.insert("rows".to_string(), Value::Array(rows));
    Value::Object(section)
}

fn sections_from_node(node: &XmlNode) -> (Map<String, Value>, Vec<Value>) {
    let mut by_name: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    for child in &node.children {
        if child.name.eq_ignore_ascii_case("Section") {
            let name = node_attr(child, "N")
                .filter(|value| !value.is_empty())
                .unwrap_or("Section")
                .to_string();
            by_name.entry(name).or_default().push(section_json(child));
        }
    }
    let mut geometry = Vec::new();
    let mut sections = Map::new();
    for (name, list) in by_name {
        if name.eq_ignore_ascii_case("Geometry") {
            geometry.extend(list.iter().cloned());
        }
        sections.insert(name, Value::Array(list));
    }
    (sections, geometry)
}

struct ShapeCollector {
    count: usize,
    connectors: Vec<Value>,
    context: String,
}

fn parse_shape(node: &XmlNode, collector: &mut ShapeCollector) -> Result<Value, String> {
    if collector.count >= MAX_VISIO_SHAPES_PER_PAGE {
        return Err(format!("{}: shape count limit exceeded", collector.context));
    }
    collector.count = collector.count.saturating_add(1);
    let mut shape = Map::new();
    for (attribute_name, field) in [
        ("ID", "id"),
        ("NameU", "name_u"),
        ("Name", "name"),
        ("Type", "type"),
        ("Master", "master"),
        ("MasterShape", "master_shape"),
        ("LineStyle", "line_style"),
        ("FillStyle", "fill_style"),
        ("TextStyle", "text_style"),
    ] {
        if let Some(value) = node_attr(node, attribute_name) {
            shape.insert(field.to_string(), Value::String(value.to_string()));
        }
    }
    let known_attributes = [
        "ID",
        "NameU",
        "Name",
        "Type",
        "Master",
        "MasterShape",
        "LineStyle",
        "FillStyle",
        "TextStyle",
    ];
    let mut extra_attributes = Map::new();
    for (key, value) in &node.attributes {
        if !known_attributes.contains(&key.as_str()) {
            extra_attributes.insert(key.clone(), Value::String(value.clone()));
        }
    }
    if !extra_attributes.is_empty() {
        shape.insert("attributes".to_string(), Value::Object(extra_attributes));
    }

    let cells = cells_from_node(node);
    shape.insert("cells".to_string(), cells_json(&cells));

    let (sections, geometry) = sections_from_node(node);
    if !sections.is_empty() {
        shape.insert("sections".to_string(), Value::Object(sections));
    }
    if !geometry.is_empty() {
        shape.insert("geometry".to_string(), Value::Array(geometry));
    }

    let mut text = String::new();
    for child in &node.children {
        if child.name.eq_ignore_ascii_case("Text") {
            collect_text(child, &mut text);
        }
    }
    shape.insert("text".to_string(), Value::String(text));

    let mut sub_shapes = Vec::new();
    for shapes_child in &node.children {
        if shapes_child.name.eq_ignore_ascii_case("Shapes") {
            for sub in &shapes_child.children {
                if sub.name.eq_ignore_ascii_case("Shape") {
                    sub_shapes.push(parse_shape(sub, collector)?);
                }
            }
        }
    }
    if !sub_shapes.is_empty() {
        shape.insert("children".to_string(), Value::Array(sub_shapes));
    }

    let connector = node_attr(node, "Type")
        .is_some_and(|value| value.eq_ignore_ascii_case("Connector"))
        || ["BeginX", "BeginY", "EndX", "EndY"]
            .iter()
            .any(|cell| cells.contains_key(*cell));
    if connector {
        let mut entry = Map::new();
        if let Some(id) = node_attr(node, "ID") {
            entry.insert("shape_id".to_string(), Value::String(id.to_string()));
        }
        if let Some(name_u) = node_attr(node, "NameU") {
            entry.insert("name_u".to_string(), Value::String(name_u.to_string()));
        }
        for (cell_name, field) in [
            ("BeginX", "begin_x"),
            ("BeginY", "begin_y"),
            ("EndX", "end_x"),
            ("EndY", "end_y"),
        ] {
            if let Some(value) = cells.get(cell_name) {
                entry.insert(field.to_string(), Value::String(value.clone()));
            }
        }
        collector.connectors.push(Value::Object(entry));
    }

    Ok(Value::Object(shape))
}

struct PageContentsResult {
    shapes: Vec<Value>,
    shape_count: usize,
    connectors: Vec<Value>,
    connects: Vec<Value>,
}

fn parse_page_contents(root: &XmlNode, context: &str) -> Result<PageContentsResult, String> {
    if !root.name.eq_ignore_ascii_case("PageContents") {
        return Err(format!("{context}: root element must be PageContents"));
    }
    let mut collector = ShapeCollector {
        count: 0,
        connectors: Vec::new(),
        context: context.to_string(),
    };
    let mut shapes = Vec::new();
    for shapes_child in named_children(root, "Shapes") {
        for shape_node in named_children(shapes_child, "Shape") {
            shapes.push(parse_shape(shape_node, &mut collector)?);
        }
    }
    let mut connects = Vec::new();
    for connects_child in named_children(root, "Connects") {
        for connect in named_children(connects_child, "Connect") {
            if connects.len() >= MAX_VISIO_CONNECTS {
                return Err(format!("{context}: connect count limit exceeded"));
            }
            let mut entry = Map::new();
            for (attribute_name, field) in [
                ("FromSheet", "from_sheet"),
                ("FromCell", "from_cell"),
                ("FromPart", "from_part"),
                ("ToSheet", "to_sheet"),
                ("ToCell", "to_cell"),
                ("ToPart", "to_part"),
            ] {
                if let Some(value) = node_attr(connect, attribute_name) {
                    entry.insert(field.to_string(), Value::String(value.to_string()));
                }
            }
            connects.push(Value::Object(entry));
        }
    }
    Ok(PageContentsResult {
        shapes,
        shape_count: collector.count,
        connectors: collector.connectors,
        connects,
    })
}

fn document_sheet_metadata(node: &XmlNode) -> Map<String, Value> {
    let mut metadata = Map::new();
    let cells = cells_from_node(node);
    for (cell_name, field) in [
        ("Title", "title"),
        ("Subject", "subject"),
        ("Creator", "creator"),
        ("Description", "description"),
        ("Company", "company"),
        ("Manager", "manager"),
        ("Category", "category"),
        ("Keywords", "keywords"),
        ("TimeCreated", "created"),
        ("TimeSaved", "modified"),
        ("LastSavedBy", "last_saved_by"),
        ("Language", "language"),
    ] {
        if let Some(value) = cells.get(cell_name) {
            let value = value.trim();
            if !value.is_empty() {
                metadata.insert(field.to_string(), Value::String(value.to_string()));
            }
        }
    }
    metadata
}

fn merge_core_properties(tree: &XmlNode, metadata: &mut Map<String, Value>) {
    for child in &tree.children {
        let key = match child.name.to_ascii_lowercase().as_str() {
            "title" => Some("title"),
            "subject" => Some("subject"),
            "creator" => Some("creator"),
            "description" => Some("description"),
            "keywords" => Some("keywords"),
            "created" => Some("created"),
            "modified" => Some("modified"),
            "lastmodifiedby" => Some("last_saved_by"),
            "category" => Some("category"),
            "language" => Some("language"),
            _ => None,
        };
        if let Some(key) = key {
            let text = node_text(child).trim().to_string();
            let existing_empty = metadata
                .get(key)
                .and_then(Value::as_str)
                .is_some_and(|value| value.trim().is_empty());
            if !text.is_empty() && (metadata.get(key).is_none() || existing_empty) {
                metadata.insert(key.to_string(), Value::String(text));
            }
        }
    }
}

struct PageEntry {
    id: Option<String>,
    name: Option<String>,
    name_u: Option<String>,
    relation_id: Option<String>,
    width: Option<f64>,
    height: Option<f64>,
    sheet_cells: BTreeMap<String, String>,
    sheet_sections: Map<String, Value>,
}

fn parse_pages_xml(root: &XmlNode, context: &str) -> Result<Vec<PageEntry>, String> {
    if !root.name.eq_ignore_ascii_case("Pages") {
        return Err(format!("{context}: root element must be Pages"));
    }
    let mut entries = Vec::new();
    for page in named_children(root, "Page") {
        if entries.len() >= MAX_VISIO_PAGES {
            return Err(format!("{context}: page count limit exceeded"));
        }
        let mut relation_id = None;
        let mut sheet_cells = BTreeMap::new();
        let mut sheet_sections = Map::new();
        let mut width = None;
        let mut height = None;
        if let Some(rel) = named_child(page, "Rel") {
            relation_id = node_attr(rel, "id").map(str::to_string);
        }
        if let Some(sheet) = named_child(page, "PageSheet") {
            sheet_cells = cells_from_node(sheet);
            let (sections, _) = sections_from_node(sheet);
            sheet_sections = sections;
            if let Some(value) = sheet_cells
                .get("PageWidth")
                .and_then(|raw| parse_number(raw))
            {
                width = Some(value);
            }
            if let Some(value) = sheet_cells
                .get("PageHeight")
                .and_then(|raw| parse_number(raw))
            {
                height = Some(value);
            }
        }
        entries.push(PageEntry {
            id: node_attr(page, "ID").map(str::to_string),
            name: node_attr(page, "Name").map(str::to_string),
            name_u: node_attr(page, "NameU").map(str::to_string),
            relation_id,
            width,
            height,
            sheet_cells,
            sheet_sections,
        });
    }
    if entries.is_empty() {
        return Err(format!("{context}: no pages"));
    }
    Ok(entries)
}

fn parse_relationships(
    root: &XmlNode,
    base_dir: &str,
    context: &str,
) -> Result<BTreeMap<String, String>, String> {
    let mut relationships = BTreeMap::new();
    for child in &root.children {
        if !child.name.eq_ignore_ascii_case("Relationship") {
            continue;
        }
        if relationships.len() >= MAX_VISIO_RELATIONSHIPS {
            return Err(format!("{context}: relationship count limit exceeded"));
        }
        if node_attr(child, "TargetMode")
            .is_some_and(|value| value.eq_ignore_ascii_case("External"))
        {
            continue;
        }
        let Some(id) = node_attr(child, "Id") else {
            continue;
        };
        let Some(target) = node_attr(child, "Target").filter(|value| !value.trim().is_empty())
        else {
            continue;
        };
        relationships.insert(id.to_string(), resolve_part_path(base_dir, target));
    }
    Ok(relationships)
}

fn parse_masters(package: &Package<'_>) -> Result<Value, String> {
    let mut masters = Vec::new();
    if let Some((_, root)) = read_xml_tree(package, "visio/masters/masters.xml")? {
        for child in &root.children {
            if !child.name.eq_ignore_ascii_case("Master") {
                continue;
            }
            if masters.len() >= MAX_VISIO_MASTERS {
                return Err("visio/masters/masters.xml: master count limit exceeded".to_string());
            }
            let mut entry = Map::new();
            for (attribute_name, field) in [
                ("ID", "id"),
                ("Name", "name"),
                ("NameU", "name_u"),
                ("BaseID", "base_id"),
                ("UniqueID", "unique_id"),
                ("MatchByName", "match_by_name"),
            ] {
                if let Some(value) = node_attr(child, attribute_name) {
                    entry.insert(field.to_string(), Value::String(value.to_string()));
                }
            }
            masters.push(Value::Object(entry));
        }
    }
    Ok(json!({
        "count": masters.len(),
        "masters": masters,
    }))
}

fn parse_theme(package: &Package<'_>) -> Result<Option<Value>, String> {
    let mut candidates: Vec<String> = package
        .names
        .iter()
        .filter(|name| {
            let lower = name.to_ascii_lowercase();
            lower.starts_with("visio/theme/") && lower.ends_with(".xml")
        })
        .cloned()
        .collect();
    candidates.sort_by(|left, right| {
        left.to_ascii_lowercase()
            .cmp(&right.to_ascii_lowercase())
            .then_with(|| left.cmp(right))
    });
    let Some(source) = candidates.into_iter().next() else {
        return Ok(None);
    };
    let Some((name, root)) = read_xml_tree(package, &source)? else {
        return Ok(None);
    };
    let mut summary = Map::new();
    summary.insert("source".to_string(), Value::String(name));
    if let Some(theme_name) = node_attr(&root, "name") {
        summary.insert("name".to_string(), Value::String(theme_name.to_string()));
    }
    for (element, field) in [
        ("clrScheme", "color_scheme"),
        ("fontScheme", "font_scheme"),
        ("fmtScheme", "format_scheme"),
    ] {
        if let Some(found) = find_first(&root, element)
            && let Some(value) = node_attr(found, "name")
        {
            summary.insert(field.to_string(), Value::String(value.to_string()));
        }
    }
    for (element, field) in [("majorFont", "major_font"), ("minorFont", "minor_font")] {
        if let Some(font) = find_first(&root, element)
            && let Some(latin) = named_child(font, "latin")
            && let Some(typeface) = node_attr(latin, "typeface")
        {
            summary.insert(field.to_string(), Value::String(typeface.to_string()));
        }
    }
    Ok(Some(Value::Object(summary)))
}

fn parse_style_sheets(root: &XmlNode) -> Result<Vec<Value>, String> {
    let mut sheets = Vec::new();
    if let Some(container) = find_first(root, "StyleSheets") {
        for sheet in named_children(container, "StyleSheet") {
            if sheets.len() >= MAX_VISIO_STYLES {
                return Err("visio/document.xml: style sheet count limit exceeded".to_string());
            }
            let mut entry = Map::new();
            for (attribute_name, field) in [
                ("ID", "id"),
                ("Name", "name"),
                ("NameU", "name_u"),
                ("LineStyle", "line_style"),
                ("FillStyle", "fill_style"),
                ("TextStyle", "text_style"),
            ] {
                if let Some(value) = node_attr(sheet, attribute_name) {
                    entry.insert(field.to_string(), Value::String(value.to_string()));
                }
            }
            sheets.push(Value::Object(entry));
        }
    }
    Ok(sheets)
}

/// Parse a Visio `.vsdx` / `.vsdm` package into a deterministic semantic model.
pub fn parse_visio(bytes: &[u8]) -> Result<Value, String> {
    let package = Package::new(bytes)?;
    let Some((_, content_types_xml)) =
        read_part_text(&package, "[Content_Types].xml", MAX_VISIO_XML_BYTES)?
    else {
        return Err("visio: missing [Content_Types].xml".to_string());
    };
    // Validate the content-types part and determine the macro-enabled variant.
    let _ = parse_xml_tree(&content_types_xml, "[Content_Types].xml")?;
    let content_lower = content_types_xml.to_ascii_lowercase();
    let variant = if content_lower.contains("macroenabled") || content_lower.contains(".vsdm") {
        "vsdm"
    } else {
        "vsdx"
    };

    let Some((document_name, document_root)) = read_xml_tree(&package, "visio/document.xml")?
    else {
        return Err("visio: missing visio/document.xml".to_string());
    };
    if !document_root.name.eq_ignore_ascii_case("VisioDocument") {
        return Err(format!(
            "{document_name}: root element must be VisioDocument"
        ));
    }
    let mut metadata = match find_first(&document_root, "DocumentSheet") {
        Some(sheet) => document_sheet_metadata(sheet),
        None => Map::new(),
    };
    if let Some((_, core_root)) = read_xml_tree(&package, "docProps/core.xml")? {
        merge_core_properties(&core_root, &mut metadata);
    }
    let style_sheets = parse_style_sheets(&document_root)?;
    let document_sheet = find_first(&document_root, "DocumentSheet");
    let document_sheet_cells = document_sheet
        .map(|sheet| cells_json(&cells_from_node(sheet)))
        .unwrap_or_else(|| Value::Object(Map::new()));
    let (document_sheet_sections, _) = document_sheet
        .map(sections_from_node)
        .unwrap_or_else(|| (Map::new(), Vec::new()));

    let Some((pages_name, pages_root)) = read_xml_tree(&package, "visio/pages/pages.xml")? else {
        return Err("visio: missing visio/pages/pages.xml".to_string());
    };
    let page_entries = parse_pages_xml(&pages_root, &pages_name)?;
    let mut page_relationships = BTreeMap::new();
    if let Some((rels_name, rels_root)) =
        read_xml_tree(&package, "visio/pages/_rels/pages.xml.rels")?
    {
        page_relationships = parse_relationships(&rels_root, "visio/pages", &rels_name)?;
    }

    let mut pages = Vec::new();
    for (position, entry) in page_entries.into_iter().enumerate() {
        let source = entry
            .relation_id
            .as_deref()
            .and_then(|id| page_relationships.get(id).cloned())
            .unwrap_or_else(|| format!("visio/pages/page{}.xml", position.saturating_add(1)));
        let Some((source_name, page_root)) = read_xml_tree(&package, &source)? else {
            return Err(format!("visio: missing page part {source}"));
        };
        let parsed = parse_page_contents(&page_root, &source_name)?;
        let mut page = Map::new();
        page.insert(
            "index".to_string(),
            Value::from(u64::try_from(position.saturating_add(1)).unwrap_or(u64::MAX)),
        );
        if let Some(id) = entry.id {
            page.insert("id".to_string(), Value::String(id));
        }
        if let Some(name) = entry.name {
            page.insert("name".to_string(), Value::String(name));
        }
        if let Some(name_u) = entry.name_u {
            page.insert("name_u".to_string(), Value::String(name_u));
        }
        if let Some(relation_id) = entry.relation_id {
            page.insert("relation_id".to_string(), Value::String(relation_id));
        }
        page.insert("source".to_string(), Value::String(source_name));
        if let Some(width) = entry.width {
            page.insert(
                "width".to_string(),
                serde_json::Number::from_f64(width)
                    .map(Value::Number)
                    .unwrap_or(Value::Null),
            );
        }
        if let Some(height) = entry.height {
            page.insert(
                "height".to_string(),
                serde_json::Number::from_f64(height)
                    .map(Value::Number)
                    .unwrap_or(Value::Null),
            );
        }
        if !entry.sheet_cells.is_empty() || !entry.sheet_sections.is_empty() {
            let mut sheet = Map::new();
            if !entry.sheet_cells.is_empty() {
                sheet.insert("cells".to_string(), cells_json(&entry.sheet_cells));
            }
            if !entry.sheet_sections.is_empty() {
                sheet.insert("sections".to_string(), Value::Object(entry.sheet_sections));
            }
            page.insert("page_sheet".to_string(), Value::Object(sheet));
        }
        page.insert(
            "shape_count".to_string(),
            Value::from(u64::try_from(parsed.shape_count).unwrap_or(u64::MAX)),
        );
        page.insert("shapes".to_string(), Value::Array(parsed.shapes));
        page.insert("connectors".to_string(), Value::Array(parsed.connectors));
        page.insert("connects".to_string(), Value::Array(parsed.connects));
        pages.push(Value::Object(page));
    }

    let mut media_names: Vec<String> = package
        .names
        .iter()
        .filter(|name| {
            let lower = name.to_ascii_lowercase();
            lower.starts_with("visio/media/") && !lower.ends_with('/')
        })
        .cloned()
        .collect();
    media_names.sort_by(|left, right| {
        left.to_ascii_lowercase()
            .cmp(&right.to_ascii_lowercase())
            .then_with(|| left.cmp(right))
    });
    media_names.dedup();
    if media_names.len() > MAX_VISIO_MEDIA {
        return Err("visio: media entry limit exceeded".to_string());
    }
    let mut media = Map::new();
    for name in &media_names {
        let info = match package.hash_entry(name)? {
            Some((sha256, size)) => json!({
                "present": true,
                "size": size,
                "sha256": sha256,
            }),
            None => json!({ "present": false }),
        };
        media.insert(name.clone(), info);
    }

    let masters = parse_masters(&package)?;
    let theme = parse_theme(&package)?.unwrap_or(Value::Null);

    let mut document = Map::new();
    document.insert("style_sheets".to_string(), Value::Array(style_sheets));
    document.insert("document_sheet_cells".to_string(), document_sheet_cells);
    if !document_sheet_sections.is_empty() {
        document.insert(
            "document_sheet_sections".to_string(),
            Value::Object(document_sheet_sections),
        );
    }

    let page_count = pages.len();
    let mut root = Map::new();
    root.insert("format".to_string(), Value::String("visio".to_string()));
    root.insert("variant".to_string(), Value::String(variant.to_string()));
    root.insert("metadata".to_string(), Value::Object(metadata));
    root.insert("document".to_string(), Value::Object(document));
    root.insert(
        "page_count".to_string(),
        Value::from(u64::try_from(page_count).unwrap_or(u64::MAX)),
    );
    root.insert("pages".to_string(), Value::Array(pages));
    root.insert("media".to_string(), Value::Object(media));
    root.insert("masters".to_string(), masters);
    root.insert("theme".to_string(), theme);
    Ok(Value::Object(root))
}

#[cfg(test)]
#[path = "../../tests/unit/diff/visio.rs"]
mod tests;
