//! Unit tests for this module, compiled as its child through `#[path]`.
use super::*;
use sha2::{Digest, Sha256};
use std::io::Write as _;

fn build_zip(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut buffer = Vec::new();
    {
        let mut writer = zip::ZipWriter::new(std::io::Cursor::new(&mut buffer));
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        for (name, data) in files {
            writer.start_file(*name, options).unwrap();
            writer.write_all(data).unwrap();
        }
        writer.finish().unwrap();
    }
    buffer
}

fn build_ora(extra: &[(&str, &[u8])], stack_xml: &str) -> Vec<u8> {
    let mut files: Vec<(&str, &[u8])> = vec![
        ("mimetype", b"image/openraster"),
        ("stack.xml", stack_xml.as_bytes()),
    ];
    files.extend_from_slice(extra);
    build_zip(&files)
}

fn hex_digest(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    let mut out = String::new();
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

const SAMPLE_STACK: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<image w="64" h="48" name="Test" version="0.0.3" xres="72" yres="96">
  <stack>
    <layer name="Background" src="data/background.png" x="0" y="0" opacity="1.0" visibility="visible" composite-op="svg:src-over"/>
    <stack name="Group" opacity="0.5" visibility="hidden" composite-op="svg:multiply" x="4" y="5">
      <layer name="Top" src="data/top.png" x="-2" y="3" opacity="0.75" composite-op="svg:src-over" locked="true"/>
    </stack>
  </stack>
</image>"#;

#[test]
fn parses_ora_layers_stacks_and_referenced_images() {
    let background = b"fake-png-background";
    let bytes = build_ora(&[("data/background.png", background)], SAMPLE_STACK);
    let value = parse_ora(&bytes).unwrap();
    assert_eq!(value["format"], "ora");
    assert_eq!(value["mimetype"], "image/openraster");
    assert_eq!(value["image"]["width"], 64);
    assert_eq!(value["image"]["height"], 48);
    assert_eq!(value["image"]["name"], "Test");
    assert_eq!(value["image"]["version"], "0.0.3");
    assert_eq!(value["image"]["xres"], 72.0);
    assert_eq!(value["image"]["yres"], 96.0);
    assert_eq!(value["layer_count"], 2);
    assert_eq!(value["stack_count"], 2);
    let stack = &value["stack"];
    assert_eq!(stack["type"], "stack");
    assert_eq!(stack["opacity"], 1.0);
    assert_eq!(stack["visibility"], "visible");
    assert_eq!(stack["composite_op"], "svg:src-over");
    assert_eq!(stack["x"], 0);
    assert_eq!(stack["y"], 0);
    let children = stack["children"].as_array().unwrap();
    assert_eq!(children.len(), 2);
    assert_eq!(children[0]["type"], "layer");
    assert_eq!(children[0]["name"], "Background");
    assert_eq!(children[0]["src"], "data/background.png");
    assert_eq!(children[1]["type"], "stack");
    assert_eq!(children[1]["name"], "Group");
    assert_eq!(children[1]["opacity"], 0.5);
    assert_eq!(children[1]["visibility"], "hidden");
    assert_eq!(children[1]["composite_op"], "svg:multiply");
    assert_eq!(children[1]["x"], 4);
    assert_eq!(children[1]["y"], 5);
    let nested = children[1]["children"].as_array().unwrap();
    assert_eq!(nested.len(), 1);
    assert_eq!(nested[0]["name"], "Top");
    assert_eq!(nested[0]["src"], "data/top.png");
    assert_eq!(nested[0]["x"], -2);
    assert_eq!(nested[0]["y"], 3);
    assert_eq!(nested[0]["opacity"], 0.75);
    assert_eq!(nested[0]["attributes"]["locked"], "true");
    assert_eq!(value["images"]["data/background.png"]["present"], true);
    assert_eq!(
        value["images"]["data/background.png"]["size"],
        background.len()
    );
    assert_eq!(
        value["images"]["data/background.png"]["sha256"],
        hex_digest(background)
    );
    assert_eq!(value["images"]["data/top.png"]["present"], false);
    assert_eq!(parse_ora(&bytes).unwrap(), value);
}

#[test]
fn normalizes_layer_defaults_and_handles_empty_image_stack() {
    let xml = r#"<image w="10" h="20"><stack><layer name="A" src="a.png"/></stack></image>"#;
    let bytes = build_ora(&[], xml);
    let value = parse_ora(&bytes).unwrap();
    let layer = &value["stack"]["children"][0];
    assert_eq!(layer["opacity"], 1.0);
    assert_eq!(layer["visibility"], "visible");
    assert_eq!(layer["composite_op"], "svg:src-over");
    assert_eq!(layer["x"], 0);
    assert_eq!(layer["y"], 0);
    assert_eq!(value["images"]["a.png"]["present"], false);
    assert!(value["image"].get("name").is_none());

    let empty_stack = r#"<image w="1" h="1"><stack/></image>"#;
    let bytes = build_ora(&[], empty_stack);
    let value = parse_ora(&bytes).unwrap();
    assert_eq!(value["layer_count"], 0);
    assert_eq!(value["stack_count"], 1);
    assert!(value["stack"]["children"].as_array().unwrap().is_empty());
}

#[test]
fn ora_rejects_invalid_packages_and_xml() {
    assert!(parse_ora(b"not a zip").is_err());
    assert!(parse_ora(&build_zip(&[("stack.xml", b"<image/>")])).is_err());
    assert!(
        parse_ora(&build_zip(&[
            ("mimetype", b"application/zip"),
            ("stack.xml", b"<image w=\"1\" h=\"1\"><stack/></image>"),
        ]))
        .is_err()
    );
    assert!(parse_ora(&build_zip(&[("mimetype", b"image/openraster")])).is_err());
    assert!(parse_ora(&build_ora(&[], "<image w=\"1\" h=\"1\"><stack>")).is_err());
    assert!(
        parse_ora(&build_ora(
            &[],
            "<notimage w=\"1\" h=\"1\"><stack/></notimage>"
        ))
        .is_err()
    );
    assert!(parse_ora(&build_ora(&[], "<image w=\"1\" h=\"1\"></image>")).is_err());
    assert!(parse_ora(&build_ora(&[], "<image w=\"0\" h=\"1\"><stack/></image>")).is_err());
    assert!(parse_ora(&build_ora(&[], "<image h=\"1\"><stack/></image>")).is_err());
    assert!(
        parse_ora(&build_ora(
            &[],
            "<image w=\"1\" h=\"1\"><stack><layer opacity=\"NaN\"/></stack></image>"
        ))
        .is_err()
    );
    assert!(
        parse_ora(&build_ora(
            &[],
            "<image w=\"1\" h=\"1\"><stack><layer x=\"abc\"/></stack></image>"
        ))
        .is_err()
    );
    assert!(
        parse_ora(&build_ora(
            &[],
            "<!DOCTYPE image><image w=\"1\" h=\"1\"><stack/></image>"
        ))
        .is_err()
    );

    let mut deep = String::from("<image w=\"1\" h=\"1\">");
    for _ in 0..70 {
        deep.push_str("<stack>");
    }
    for _ in 0..70 {
        deep.push_str("</stack>");
    }
    deep.push_str("</image>");
    assert!(parse_ora(&build_ora(&[], &deep)).is_err());
}

#[test]
fn ora_xml_entities_and_attribute_limits() {
    let xml = r#"<image w="2" h="3" name="A &amp; B"><stack><layer name="L&#233;ger" src="x.png" y="2"/></stack></image>"#;
    let bytes = build_ora(&[], xml);
    let value = parse_ora(&bytes).unwrap();
    assert_eq!(value["image"]["name"], "A & B");
    assert_eq!(value["stack"]["children"][0]["name"], "Léger");

    let mut attributes = String::new();
    for index in 0..70 {
        attributes.push_str(&format!(" a{index}=\"v\""));
    }
    let xml = format!("<image w=\"1\" h=\"1\"{attributes}><stack/></image>");
    assert!(parse_ora(&build_ora(&[], &xml)).is_err());
}
