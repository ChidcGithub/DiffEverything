//! Unit tests for this module, compiled as its child through `#[path]`.
use super::*;

#[allow(clippy::duplicate_mod)]
#[path = "../../support/malicious.rs"]
mod malicious;
use sha2::{Digest, Sha256};
use std::io::Write as _;

fn build_zip(files: &[(String, Vec<u8>)], reverse: bool) -> Vec<u8> {
    let mut ordered: Vec<&(String, Vec<u8>)> = files.iter().collect();
    if reverse {
        ordered.reverse();
    }
    let mut buffer = Vec::new();
    {
        let mut writer = zip::ZipWriter::new(std::io::Cursor::new(&mut buffer));
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        for (name, data) in ordered {
            writer.start_file(name.as_str(), options).unwrap();
            writer.write_all(data).unwrap();
        }
        writer.finish().unwrap();
    }
    buffer
}

fn escape_xml(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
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

fn build_xps(
    variant: &str,
    title: &str,
    first_text: &str,
    second_text: &str,
    reverse: bool,
) -> Vec<u8> {
    let (namespace, content_scheme) = if variant == "oxps" {
        (
            "http://schemas.openxps.org/oxps/v1.0",
            "application/vnd.ms-package.oxps-fixeddocumentsequence+xml",
        )
    } else {
        (
            "http://schemas.microsoft.com/xps/2005/06",
            "application/vnd.ms-package.xps-fixeddocumentsequence+xml",
        )
    };
    let content_types = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="fdseq" ContentType="{content_scheme}"/>
  <Default Extension="fd" ContentType="application/vnd.ms-package.xps-fixeddocument+xml"/>
  <Default Extension="fxml" ContentType="application/vnd.ms-package.xps-fixedpage+xml"/>
  <Default Extension="odttf" ContentType="application/vnd.ms-package.xps-font+xml"/>
  <Default Extension="png" ContentType="image/png"/>
</Types>"#
    );
    let root_rels = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="{namespace}/fixedrepresentation" Target="FixedDocumentSequence.fdseq"/>
</Relationships>"#
    );
    let fdseq = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<FixedDocumentSequence xmlns="{namespace}">
  <DocumentReference Source="/Documents/1/FixedDocument.fd"/>
</FixedDocumentSequence>"#
    );
    let fixed_document = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<FixedDocument xmlns="{namespace}">
  <PageContent Source="/Documents/1/Pages/1.fxml" Width="816" Height="1056"/>
  <PageContent Source="/Documents/1/Pages/2.fxml"/>
</FixedDocument>"#
    );
    let page_one = format!(
        r##"<?xml version="1.0" encoding="UTF-8"?>
<FixedPage Width="816" Height="1056" xml:lang="en-US" xmlns="{namespace}">
  <Glyphs OriginX="96" OriginY="120" UnicodeString="{first}" FontRenderingEmSize="12" FontUri="/Resources/Fonts/Test.odttf" BidiLevel="0" Fill="#ff000000"/>
  <Path Stroke="#ff000000"><Path.Data><PathGeometry Figures="M 1,1 L 5,5"/></Path.Data></Path>
  <Path Fill="#ffffffff" Data="M 0,0 L 10,10"/>
  <ImageBrush ImageSource="/Resources/Images/logo.png" Viewbox="0,0,10,10"/>
  <ImageBrush ImageSource="/Resources/Images/missing.png"/>
</FixedPage>"##,
        first = escape_xml(first_text)
    );
    let page_two = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<FixedPage Width="612" Height="792" xml:lang="fr-FR" xmlns="{namespace}">
  <Canvas>
    <Glyphs OriginX="10" OriginY="20" UnicodeString="{second}" FontRenderingEmSize="10" FontUri="../../../Resources/Fonts/Test.odttf" BidiLevel="1"/>
  </Canvas>
</FixedPage>"#,
        second = escape_xml(second_text)
    );
    let core = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:dcterms="http://purl.org/dc/terms/">
  <dc:title>{title}</dc:title>
  <dc:creator>Alice</dc:creator>
  <dc:subject>Spec</dc:subject>
  <dc:description>Desc &amp; more</dc:description>
  <dcterms:created>2024-01-02T03:04:05Z</dcterms:created>
</cp:coreProperties>"#,
        title = escape_xml(title)
    );
    let files = vec![
        (
            "[Content_Types].xml".to_string(),
            content_types.into_bytes(),
        ),
        ("_rels/.rels".to_string(), root_rels.into_bytes()),
        (
            "FixedDocumentSequence.fdseq".to_string(),
            fdseq.into_bytes(),
        ),
        (
            "Documents/1/FixedDocument.fd".to_string(),
            fixed_document.into_bytes(),
        ),
        (
            "Documents/1/Pages/1.fxml".to_string(),
            page_one.into_bytes(),
        ),
        (
            "Documents/1/Pages/2.fxml".to_string(),
            page_two.into_bytes(),
        ),
        ("docProps/core.xml".to_string(), core.into_bytes()),
        (
            "Resources/Fonts/Test.odttf".to_string(),
            b"font-bytes".to_vec(),
        ),
        (
            "Resources/Images/logo.png".to_string(),
            b"image-bytes".to_vec(),
        ),
    ];
    build_zip(&files, reverse)
}

#[test]
fn parses_xps_pages_text_geometry_and_resources() {
    let bytes = build_xps("xps", "Old Doc", "Hello & <welcome>", "Second page", false);
    let value = parse_xps(&bytes).unwrap();
    assert_eq!(value["format"], "xps");
    assert_eq!(value["variant"], "xps");
    assert_eq!(value["document_sequence"], "FixedDocumentSequence.fdseq");
    assert_eq!(value["document_count"], 1);
    assert_eq!(value["page_count"], 2);
    assert_eq!(value["metadata"]["title"], "Old Doc");
    assert_eq!(value["metadata"]["creator"], "Alice");
    assert_eq!(value["metadata"]["subject"], "Spec");
    assert_eq!(value["metadata"]["description"], "Desc & more");
    assert_eq!(value["metadata"]["created"], "2024-01-02T03:04:05Z");

    let pages = value["pages"].as_array().unwrap();
    assert_eq!(pages.len(), 2);
    let first = &pages[0];
    assert_eq!(first["index"], 1);
    assert_eq!(first["source"], "Documents/1/Pages/1.fxml");
    assert_eq!(first["document"], "Documents/1/FixedDocument.fd");
    assert_eq!(first["width"], 816.0);
    assert_eq!(first["height"], 1056.0);
    assert_eq!(first["language"], "en-US");
    assert_eq!(first["glyph_count"], 1);
    assert_eq!(first["path_count"], 2);
    assert_eq!(first["image_count"], 2);
    assert_eq!(first["text"], "Hello & <welcome>");
    let blocks = first["blocks"].as_array().unwrap();
    assert_eq!(blocks.len(), 5);
    assert_eq!(blocks[0]["type"], "glyphs");
    assert_eq!(blocks[0]["text"], "Hello & <welcome>");
    assert_eq!(blocks[0]["origin_x"], 96.0);
    assert_eq!(blocks[0]["origin_y"], 120.0);
    assert_eq!(blocks[0]["font_size"], 12.0);
    assert_eq!(blocks[0]["font_uri"], "/Resources/Fonts/Test.odttf");
    assert_eq!(blocks[0]["bidi_level"], 0);
    assert_eq!(blocks[0]["fill"], "#ff000000");
    assert_eq!(blocks[1]["type"], "path");
    assert_eq!(blocks[1]["data"], "M 1,1 L 5,5");
    assert_eq!(blocks[1]["stroke"], "#ff000000");
    assert_eq!(blocks[2]["type"], "path");
    assert_eq!(blocks[2]["data"], "M 0,0 L 10,10");
    assert_eq!(blocks[3]["type"], "image");
    assert_eq!(blocks[3]["source"], "/Resources/Images/logo.png");
    assert_eq!(blocks[4]["source"], "/Resources/Images/missing.png");

    let second = &pages[1];
    assert_eq!(second["width"], 612.0);
    assert_eq!(second["height"], 792.0);
    assert_eq!(second["language"], "fr-FR");
    assert_eq!(second["text"], "Second page");
    assert_eq!(second["blocks"][0]["origin_x"], 10.0);
    assert_eq!(second["blocks"][0]["origin_y"], 20.0);
    assert_eq!(second["blocks"][0]["font_size"], 10.0);
    assert_eq!(second["blocks"][0]["bidi_level"], 1);
    assert_eq!(
        second["blocks"][0]["font_uri"],
        "../../../Resources/Fonts/Test.odttf"
    );

    let resources = value["resources"].as_object().unwrap();
    assert_eq!(resources.len(), 4);
    let font = &value["resources"]["/Resources/Fonts/Test.odttf"];
    assert_eq!(font["present"], true);
    assert_eq!(font["path"], "Resources/Fonts/Test.odttf");
    assert_eq!(font["size"], 10);
    assert_eq!(font["sha256"], hex_digest(b"font-bytes"));
    let relative_font = &value["resources"]["../../../Resources/Fonts/Test.odttf"];
    assert_eq!(relative_font["present"], true);
    assert_eq!(relative_font["path"], "Resources/Fonts/Test.odttf");
    let logo = &value["resources"]["/Resources/Images/logo.png"];
    assert_eq!(logo["present"], true);
    assert_eq!(logo["sha256"], hex_digest(b"image-bytes"));
    let missing = &value["resources"]["/Resources/Images/missing.png"];
    assert_eq!(missing["present"], false);

    assert_eq!(value["text"], "Hello & <welcome>\n\nSecond page");
}

#[test]
fn parses_oxps_variant_and_is_deterministic_across_zip_order() {
    let bytes = build_xps("oxps", "Open Doc", "OpenXPS text", "Page two", false);
    let value = parse_xps(&bytes).unwrap();
    assert_eq!(value["format"], "xps");
    assert_eq!(value["variant"], "oxps");
    assert_eq!(value["metadata"]["title"], "Open Doc");
    assert_eq!(value["pages"][0]["text"], "OpenXPS text");
    let reversed = build_xps("oxps", "Open Doc", "OpenXPS text", "Page two", true);
    assert_eq!(parse_xps(&reversed).unwrap(), value);
    assert_eq!(parse_xps(&bytes).unwrap(), value);
}

#[test]
fn resolves_document_structure_from_deterministic_fallbacks() {
    let files = vec![
        (
            "[Content_Types].xml".to_string(),
            br#"<?xml version="1.0"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"/>"#.to_vec(),
        ),
        (
            "FixedDocumentSequence.fdseq".to_string(),
            br#"<?xml version="1.0"?><FixedDocumentSequence/>"#.to_vec(),
        ),
        (
            "Documents/1/FixedDocument.fd".to_string(),
            br#"<?xml version="1.0"?><FixedDocument><PageContent Source="Pages/1.fxml"/></FixedDocument>"#.to_vec(),
        ),
        (
            "Documents/1/Pages/1.fxml".to_string(),
            br#"<?xml version="1.0"?><FixedPage Width="100" Height="200"><Glyphs UnicodeString="Fallback" FontRenderingEmSize="9"/></FixedPage>"#.to_vec(),
        ),
    ];
    let bytes = build_zip(&files, false);
    let value = parse_xps(&bytes).unwrap();
    assert_eq!(value["page_count"], 1);
    assert_eq!(value["pages"][0]["source"], "Documents/1/Pages/1.fxml");
    assert_eq!(value["pages"][0]["width"], 100.0);
    assert_eq!(value["pages"][0]["height"], 200.0);
    assert_eq!(value["pages"][0]["text"], "Fallback");
}

#[test]
fn rejects_malformed_and_over_limit_xps_packages() {
    assert!(parse_xps(b"not a zip").is_err());
    let missing_types = build_zip(
        &[(
            "FixedDocumentSequence.fdseq".to_string(),
            b"<FixedDocumentSequence/>".to_vec(),
        )],
        false,
    );
    assert!(parse_xps(&missing_types).is_err());

    let files = vec![
        (
            "[Content_Types].xml".to_string(),
            br#"<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"/>"#.to_vec(),
        ),
        (
            "FixedDocumentSequence.fdseq".to_string(),
            br#"<FixedDocumentSequence><DocumentReference Source="Doc.fd"/></FixedDocumentSequence>"#.to_vec(),
        ),
        (
            "Doc.fd".to_string(),
            br#"<FixedDocument><PageContent Source="Page.fxml"/></FixedDocument>"#.to_vec(),
        ),
        (
            "Page.fxml".to_string(),
            b"<FixedPage><Glyphs UnicodeString=\"broken\"></FixedPage>".to_vec(),
        ),
    ];
    assert!(parse_xps(&build_zip(&files, false)).is_err());

    let mut do_files = files.clone();
    do_files[3].1 = b"<!DOCTYPE FixedPage><FixedPage/>".to_vec();
    assert!(parse_xps(&build_zip(&do_files, false)).is_err());

    let mut numeric_files = files.clone();
    numeric_files[3].1 =
        b"<FixedPage><Glyphs UnicodeString=\"bad\" OriginX=\"not-a-number\"/></FixedPage>".to_vec();
    assert!(parse_xps(&build_zip(&numeric_files, false)).is_err());

    let mut deep_files = files.clone();
    let mut deep = String::from("<FixedPage>");
    for _ in 0..80 {
        deep.push_str("<Canvas>");
    }
    deep.push_str("</FixedPage>");
    deep_files[3].1 = deep.into_bytes();
    assert!(parse_xps(&build_zip(&deep_files, false)).is_err());

    let mut no_root_rels_files = files;
    no_root_rels_files[2].1 =
        b"<FixedDocument><PageContent Source=\"Missing.fxml\"/></FixedDocument>".to_vec();
    assert!(parse_xps(&build_zip(&no_root_rels_files, false)).is_err());
}

#[test]
fn xps_survives_generic_malformed_corpus() {
    let seed = build_xps("xps", "Title", "One", "Two", false);
    malicious::audit_parser("xps", &seed, &[], parse_xps);
}
