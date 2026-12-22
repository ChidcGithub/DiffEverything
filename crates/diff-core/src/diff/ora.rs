//! Bounded OpenRaster (ORA) parser.
//!
//! Validates the ZIP `mimetype` (`image/openraster`) and `stack.xml`, parses
//! the layer/stack tree, and hashes referenced layer image entries without
//! unpacking full bitmaps.

use crate::diff::package::Package;
use quick_xml::events::{BytesStart, Event};
use quick_xml::{Reader, XmlVersion};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};

const MAX_ORA_XML_BYTES: usize = 4 * 1024 * 1024;
const MAX_ORA_DEPTH: usize = 64;
const MAX_ORA_ELEMENTS: usize = 8192;
const MAX_ORA_ATTRIBUTES: usize = 64;
const MAX_ORA_ATTRIBUTE_LENGTH: usize = 4096;

struct OraNode {
    name: String,
    attributes: BTreeMap<String, String>,
    children: Vec<OraNode>,
}

fn parse_attributes(start: &BytesStart<'_>) -> Result<BTreeMap<String, String>, String> {
    let mut attributes = BTreeMap::new();
    for attribute in start.attributes() {
        let attribute = attribute.map_err(|error| error.to_string())?;
        if attributes.len() >= MAX_ORA_ATTRIBUTES {
            return Err("ORA stack.xml attribute count limit exceeded".to_string());
        }
        let key = attribute.key.as_ref().to_string();
        let value = attribute
            .normalized_value(XmlVersion::Implicit1_0)
            .map_err(|error| error.to_string())?
            .into_owned();
        if value.len() > MAX_ORA_ATTRIBUTE_LENGTH {
            return Err("ORA stack.xml attribute value exceeds limit".to_string());
        }
        attributes.insert(key, value);
    }
    Ok(attributes)
}

fn parse_stack_xml(xml: &str) -> Result<OraNode, String> {
    if xml.len() > MAX_ORA_XML_BYTES {
        return Err("ORA stack.xml exceeds size limit".to_string());
    }
    let mut reader = Reader::from_str(xml);
    let config = reader.config_mut();
    config.trim_text(false);
    config.check_end_names = true;

    let mut stack: Vec<OraNode> = Vec::new();
    let mut root: Option<OraNode> = None;
    let mut elements = 0usize;

    loop {
        match reader.read_event() {
            Ok(Event::Start(start)) => {
                elements += 1;
                if elements > MAX_ORA_ELEMENTS {
                    return Err("ORA stack.xml element limit exceeded".to_string());
                }
                if stack.len() >= MAX_ORA_DEPTH {
                    return Err("ORA stack.xml nesting limit exceeded".to_string());
                }
                let name = start.local_name().as_ref().to_string();
                let attributes = parse_attributes(&start)?;
                stack.push(OraNode {
                    name,
                    attributes,
                    children: Vec::new(),
                });
            }
            Ok(Event::Empty(start)) => {
                elements += 1;
                if elements > MAX_ORA_ELEMENTS {
                    return Err("ORA stack.xml element limit exceeded".to_string());
                }
                let name = start.local_name().as_ref().to_string();
                let attributes = parse_attributes(&start)?;
                let node = OraNode {
                    name,
                    attributes,
                    children: Vec::new(),
                };
                attach_ora_node(node, &mut stack, &mut root)?;
            }
            Ok(Event::End(_)) => {
                let Some(node) = stack.pop() else {
                    return Err("ORA stack.xml has an unexpected closing tag".to_string());
                };
                attach_ora_node(node, &mut stack, &mut root)?;
            }
            Ok(Event::DocType(_)) => {
                return Err("ORA stack.xml must not contain a DOCTYPE".to_string());
            }
            Ok(Event::Eof) => break,
            Ok(_) => {}
            Err(error) => return Err(error.to_string()),
        }
    }
    if !stack.is_empty() {
        return Err("ORA stack.xml has unclosed elements".to_string());
    }
    root.ok_or_else(|| "ORA stack.xml has no root element".to_string())
}

fn attach_ora_node(
    node: OraNode,
    stack: &mut [OraNode],
    root: &mut Option<OraNode>,
) -> Result<(), String> {
    if let Some(parent) = stack.last_mut() {
        parent.children.push(node);
    } else if root.is_none() {
        *root = Some(node);
    } else {
        return Err("ORA stack.xml has multiple root elements".to_string());
    }
    Ok(())
}

fn parse_integer(value: &str, context: &str) -> Result<i64, String> {
    value
        .trim()
        .parse::<i64>()
        .map_err(|_| format!("{context}: invalid integer '{value}'"))
}

fn parse_opacity(value: Option<&String>) -> Result<f64, String> {
    let Some(raw) = value else {
        return Ok(1.0);
    };
    let parsed = raw
        .trim()
        .parse::<f64>()
        .map_err(|_| format!("ORA invalid opacity '{raw}'"))?;
    if !parsed.is_finite() {
        return Err("ORA opacity must be finite".to_string());
    }
    Ok(if parsed == 0.0 { 0.0 } else { parsed })
}

fn normalized_visibility(attributes: &BTreeMap<String, String>) -> String {
    attributes
        .get("visibility")
        .map(|value| value.trim().to_ascii_lowercase())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "visible".to_string())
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

fn node_common(
    node: &OraNode,
    node_type: &str,
    known: &[&str],
) -> Result<Map<String, Value>, String> {
    let mut map = Map::new();
    map.insert("type".to_string(), Value::String(node_type.to_string()));
    map.insert(
        "name".to_string(),
        Value::String(node.attributes.get("name").cloned().unwrap_or_default()),
    );
    map.insert(
        "opacity".to_string(),
        Value::Number(
            serde_json::Number::from_f64(parse_opacity(node.attributes.get("opacity"))?)
                .ok_or_else(|| "ORA opacity is not representable".to_string())?,
        ),
    );
    map.insert(
        "visibility".to_string(),
        Value::String(normalized_visibility(&node.attributes)),
    );
    map.insert(
        "composite_op".to_string(),
        Value::String(
            node.attributes
                .get("composite-op")
                .cloned()
                .unwrap_or_else(|| "svg:src-over".to_string()),
        ),
    );
    let x = node
        .attributes
        .get("x")
        .map(|value| parse_integer(value, "ORA x"))
        .transpose()?
        .unwrap_or(0);
    let y = node
        .attributes
        .get("y")
        .map(|value| parse_integer(value, "ORA y"))
        .transpose()?
        .unwrap_or(0);
    map.insert("x".to_string(), Value::from(x));
    map.insert("y".to_string(), Value::from(y));
    let extra = extra_attributes(&node.attributes, known);
    if !extra.is_empty() {
        map.insert("attributes".to_string(), Value::Object(extra));
    }
    Ok(map)
}

struct OraCounts {
    layers: usize,
    stacks: usize,
    image_sources: BTreeSet<String>,
}

fn convert_stack_node(node: &OraNode, counts: &mut OraCounts) -> Result<Value, String> {
    let known = ["name", "opacity", "visibility", "composite-op", "x", "y"];
    let mut map = node_common(node, "stack", &known)?;
    counts.stacks = counts.stacks.saturating_add(1);
    let mut children = Vec::new();
    for child in &node.children {
        match child.name.as_str() {
            "layer" => {
                let known_layer = [
                    "name",
                    "src",
                    "x",
                    "y",
                    "opacity",
                    "visibility",
                    "composite-op",
                ];
                let mut layer = node_common(child, "layer", &known_layer)?;
                let src = child.attributes.get("src").cloned().unwrap_or_default();
                if !src.is_empty() {
                    counts.image_sources.insert(src.clone());
                }
                layer.insert("src".to_string(), Value::String(src));
                counts.layers = counts.layers.saturating_add(1);
                children.push(Value::Object(layer));
            }
            "stack" => {
                children.push(convert_stack_node(child, counts)?);
            }
            _ => {}
        }
    }
    map.insert("children".to_string(), Value::Array(children));
    Ok(Value::Object(map))
}

fn image_attributes(node: &OraNode) -> Result<Map<String, Value>, String> {
    let width = node
        .attributes
        .get("w")
        .ok_or_else(|| "ORA image is missing its w attribute".to_string())
        .and_then(|value| parse_integer(value, "ORA image width"))
        .and_then(|value| {
            u64::try_from(value).map_err(|_| "ORA image width must be positive".to_string())
        })?;
    let height = node
        .attributes
        .get("h")
        .ok_or_else(|| "ORA image is missing its h attribute".to_string())
        .and_then(|value| parse_integer(value, "ORA image height"))
        .and_then(|value| {
            u64::try_from(value).map_err(|_| "ORA image height must be positive".to_string())
        })?;
    if width == 0 || height == 0 {
        return Err("ORA image dimensions must be positive".to_string());
    }
    let mut image = Map::new();
    image.insert("width".to_string(), Value::from(width));
    image.insert("height".to_string(), Value::from(height));
    for key in ["name", "version"] {
        if let Some(value) = node.attributes.get(key) {
            image.insert(key.to_string(), Value::String(value.clone()));
        }
    }
    for key in ["xres", "yres"] {
        if let Some(value) = node.attributes.get(key) {
            if let Ok(parsed) = value.trim().parse::<f64>()
                && let Some(number) = serde_json::Number::from_f64(parsed)
            {
                image.insert(key.to_string(), Value::Number(number));
            } else {
                image.insert(key.to_string(), Value::String(value.clone()));
            }
        }
    }
    let known = ["w", "h", "name", "version", "xres", "yres"];
    let extra = extra_attributes(&node.attributes, &known);
    if !extra.is_empty() {
        image.insert("attributes".to_string(), Value::Object(extra));
    }
    Ok(image)
}

/// Parse an OpenRaster archive into a deterministic semantic model.
pub fn parse_ora(bytes: &[u8]) -> Result<Value, String> {
    let package = Package::new(bytes)?;
    if !package.contains("mimetype") {
        return Err("ORA archive is missing mimetype".to_string());
    }
    let mimetype = package.read_text("mimetype")?;
    let mimetype = mimetype.trim_start_matches('\u{feff}').trim();
    if mimetype != "image/openraster" {
        return Err(format!(
            "ORA mimetype must be image/openraster, found '{mimetype}'"
        ));
    }
    if !package.contains("stack.xml") {
        return Err("ORA archive is missing stack.xml".to_string());
    }
    let stack_xml = package.read_text("stack.xml")?;
    let stack_xml = stack_xml.trim_start_matches('\u{feff}');
    let root = parse_stack_xml(stack_xml)?;
    if root.name != "image" {
        return Err(format!(
            "ORA stack.xml root element must be image, found '{}'",
            root.name
        ));
    }
    let image = image_attributes(&root)?;
    let stack_node = root
        .children
        .iter()
        .find(|child| child.name == "stack")
        .ok_or_else(|| "ORA stack.xml is missing a stack element".to_string())?;
    let mut counts = OraCounts {
        layers: 0,
        stacks: 0,
        image_sources: BTreeSet::new(),
    };
    let stack = convert_stack_node(stack_node, &mut counts)?;

    let mut images = Map::new();
    for source in &counts.image_sources {
        match package.hash_entry(source)? {
            Some((sha256, size)) => {
                images.insert(
                    source.clone(),
                    json!({
                        "present": true,
                        "size": size,
                        "sha256": sha256,
                    }),
                );
            }
            None => {
                images.insert(source.clone(), json!({ "present": false }));
            }
        }
    }

    Ok(json!({
        "format": "ora",
        "mimetype": "image/openraster",
        "image": Value::Object(image),
        "layer_count": counts.layers,
        "stack_count": counts.stacks,
        "stack": stack,
        "images": Value::Object(images),
    }))
}

#[cfg(test)]
#[path = "../../tests/unit/diff/ora.rs"]
mod tests;
