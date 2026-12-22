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

fn utf16le_with_bom(text: &str) -> Vec<u8> {
    let mut out = vec![0xFF, 0xFE];
    for unit in text.encode_utf16() {
        out.extend_from_slice(&unit.to_le_bytes());
    }
    out
}

fn visio_parts(
    title: &str,
    first_text: &str,
    second_text: &str,
    utf16_page2: bool,
    vsdm: bool,
    include_rels: bool,
) -> Vec<(String, Vec<u8>)> {
    let document_content_type = if vsdm {
        "application/vnd.ms-visio.drawing.macroEnabled.main+xml"
    } else {
        "application/vnd.ms-visio.document.main+xml"
    };
    let content_types = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="xml" ContentType="application/xml"/>
  <Default Extension="png" ContentType="image/png"/>
  <Override PartName="/visio/document.xml" ContentType="{document_content_type}"/>
  <Override PartName="/visio/pages/pages.xml" ContentType="application/vnd.ms-visio.pages+xml"/>
  <Override PartName="/visio/pages/page1.xml" ContentType="application/vnd.ms-visio.page+xml"/>
  <Override PartName="/visio/pages/page2.xml" ContentType="application/vnd.ms-visio.page+xml"/>
</Types>"#
    );
    let document = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<VisioDocument xmlns="http://schemas.microsoft.com/office/visio/2012/main" xml:space="preserve">
  <StyleSheets>
    <StyleSheet ID="0" NameU="No Style" Name="No Style" LineStyle="0"/>
    <StyleSheet ID="1" NameU="Heading" Name="Heading"/>
  </StyleSheets>
  <DocumentSheet NameU="DocumentSheet" LineStyle="0">
    <Cell N="Title" V="{title}"/>
    <Cell N="Subject" V="Subject"/>
    <Cell N="Creator" V="Alice"/>
    <Cell N="Description" V="A description"/>
    <Cell N="Company" V="Acme"/>
    <Cell N="Keywords" V="document-keyword"/>
    <Cell N="TimeCreated" V="2024-01-02T03:04:05Z"/>
    <Cell N="TimeSaved" V="2024-02-03T04:05:06Z"/>
  </DocumentSheet>
</VisioDocument>"#,
        title = escape_xml(title)
    );
    let core = r#"<?xml version="1.0" encoding="UTF-8"?>
<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dc="http://purl.org/dc/elements/1.1/">
  <dc:title>Core Title</dc:title>
  <dc:creator>Core Alice</dc:creator>
  <dc:description>Core desc</dc:description>
  <cp:lastModifiedBy>Bob</cp:lastModifiedBy>
</cp:coreProperties>"#;
    let pages = r#"<?xml version="1.0" encoding="UTF-8"?>
<Pages xmlns="http://schemas.microsoft.com/office/visio/2012/main" xml:space="preserve">
  <Page ID="0" Name="Page-1" NameU="Page-1">
    <Rel r:id="rId1"/>
    <PageSheet LineStyle="0" FillStyle="0">
      <Cell N="PageWidth" V="8.5"/>
      <Cell N="PageHeight" V="11"/>
      <Cell N="PageScale" V="1"/>
      <Section N="PageProperties"><Cell N="PageBackground" V="0"/></Section>
    </PageSheet>
  </Page>
  <Page ID="1" Name="Page-2" NameU="Page-2">
    <Rel r:id="rId2"/>
    <PageSheet>
      <Cell N="PageWidth" V="11"/>
      <Cell N="PageHeight" V="8.5"/>
    </PageSheet>
  </Page>
</Pages>"#;
    let pages_rels = r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.microsoft.com/visio/2010/relationships/page" Target="page1.xml"/>
  <Relationship Id="rId2" Type="http://schemas.microsoft.com/visio/2010/relationships/page" Target="page2.xml"/>
</Relationships>"#;
    let page_one = format!(
        r##"<?xml version="1.0" encoding="UTF-8"?>
<PageContents xmlns="http://schemas.microsoft.com/office/visio/2012/main" xml:space="preserve">
  <Shapes>
    <Shape ID="1" NameU="Sheet.1" Name="Sheet.1" Type="Shape" Master="0" MasterShape="0" LineStyle="0" FillStyle="0" TextStyle="0">
      <Cell N="PinX" V="4.25"/>
      <Cell N="PinY" V="5.5"/>
      <Cell N="Width" V="1.5"/>
      <Section N="Line"><Cell N="Pattern" V="1"/><Cell N="Weight" V="0.01"/></Section>
      <Section N="Char"><Row IX="0"><Cell N="Size" V="0.1666666666666667"/><Cell N="Color" V="#ff000000"/></Row></Section>
      <Section N="Paragraph"><Row IX="0"><Cell N="HorzAlign" V="1"/></Row></Section>
      <Section N="Geometry" IX="0">
        <Row IX="0" T="MoveTo"><Cell N="X" V="0"/><Cell N="Y" V="0"/></Row>
        <Row IX="1" T="LineTo"><Cell N="X" V="1"/><Cell N="Y" V="1"/></Row>
      </Section>
      <Text>{first}<cp IX="0"/>!</Text>
      <Shapes>
        <Shape ID="2" NameU="Sheet.2" Name="Sheet.2" Type="Shape">
          <Cell N="PinX" V="1"/>
          <Text>Nested &amp; child</Text>
        </Shape>
      </Shapes>
    </Shape>
    <Shape ID="3" NameU="Connector.3" Name="Connector.3" Type="Shape">
      <Cell N="BeginX" V="1"/>
      <Cell N="BeginY" V="2"/>
      <Cell N="EndX" V="3"/>
      <Cell N="EndY" V="4"/>
    </Shape>
  </Shapes>
  <Connects>
    <Connect FromSheet="3" FromCell="BeginX" FromPart="9" ToSheet="1" ToCell="PinX" ToPart="3"/>
  </Connects>
</PageContents>"##,
        first = escape_xml(first_text)
    );
    let page_two_xml = format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<PageContents xmlns="http://schemas.microsoft.com/office/visio/2012/main" xml:space="preserve">
  <Shapes>
    <Shape ID="4" NameU="Sheet.4" Name="Sheet.4" Type="Shape">
      <Cell N="PinX" V="2"/>
      <Text>{second}</Text>
    </Shape>
  </Shapes>
</PageContents>"#,
        second = escape_xml(second_text)
    );
    let page_two = if utf16_page2 {
        utf16le_with_bom(&page_two_xml)
    } else {
        page_two_xml.into_bytes()
    };
    let masters = r#"<?xml version="1.0" encoding="UTF-8"?>
<Masters xmlns="http://schemas.microsoft.com/office/visio/2012/main">
  <Master ID="0" Name="Master" NameU="Master" BaseID="0"/>
  <Master ID="1" Name="Arrow" NameU="Arrow"/>
</Masters>"#;
    let theme = r#"<?xml version="1.0" encoding="UTF-8"?>
<a:theme xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" name="Office Theme">
  <a:themeElements>
    <a:clrScheme name="Office"><a:dk1><a:srgbClr val="000000"/></a:dk1></a:clrScheme>
    <a:fontScheme name="Office">
      <a:majorFont><a:latin typeface="Calibri Light"/></a:majorFont>
      <a:minorFont><a:latin typeface="Calibri"/></a:minorFont>
    </a:fontScheme>
    <a:fmtScheme name="Office"/>
  </a:themeElements>
</a:theme>"#;
    let mut parts = vec![
        (
            "[Content_Types].xml".to_string(),
            content_types.into_bytes(),
        ),
        ("docProps/core.xml".to_string(), core.as_bytes().to_vec()),
        ("visio/document.xml".to_string(), document.into_bytes()),
        (
            "visio/pages/pages.xml".to_string(),
            pages.as_bytes().to_vec(),
        ),
        ("visio/pages/page1.xml".to_string(), page_one.into_bytes()),
        ("visio/pages/page2.xml".to_string(), page_two),
        (
            "visio/masters/masters.xml".to_string(),
            masters.as_bytes().to_vec(),
        ),
        (
            "visio/theme/theme1.xml".to_string(),
            theme.as_bytes().to_vec(),
        ),
        ("visio/media/image1.png".to_string(), b"png-media".to_vec()),
        ("visio/media/drawing.emf".to_string(), b"emf-media".to_vec()),
    ];
    if include_rels {
        parts.push((
            "visio/pages/_rels/pages.xml.rels".to_string(),
            pages_rels.as_bytes().to_vec(),
        ));
    }
    parts
}

fn build_visio(
    title: &str,
    first_text: &str,
    second_text: &str,
    utf16_page2: bool,
    vsdm: bool,
    include_rels: bool,
    reverse: bool,
) -> Vec<u8> {
    let parts = visio_parts(
        title,
        first_text,
        second_text,
        utf16_page2,
        vsdm,
        include_rels,
    );
    build_zip(&parts, reverse)
}

fn replace_part(parts: &mut [(String, Vec<u8>)], name: &str, data: Vec<u8>) {
    for (part_name, part_data) in parts.iter_mut() {
        if part_name == name {
            *part_data = data;
            return;
        }
    }
    parts[0].1 = data;
}

#[test]
fn parses_visio_metadata_pages_shapes_connectors_and_media() {
    let bytes = build_visio(
        "Old Drawing",
        "Hello & World",
        "Second page",
        false,
        false,
        true,
        false,
    );
    let value = parse_visio(&bytes).unwrap();
    assert_eq!(value["format"], "visio");
    assert_eq!(value["variant"], "vsdx");
    assert_eq!(value["metadata"]["title"], "Old Drawing");
    assert_eq!(value["metadata"]["creator"], "Alice");
    assert_eq!(value["metadata"]["subject"], "Subject");
    assert_eq!(value["metadata"]["description"], "A description");
    assert_eq!(value["metadata"]["company"], "Acme");
    assert_eq!(value["metadata"]["keywords"], "document-keyword");
    assert_eq!(value["metadata"]["created"], "2024-01-02T03:04:05Z");
    assert_eq!(value["metadata"]["modified"], "2024-02-03T04:05:06Z");
    assert_eq!(value["metadata"]["last_saved_by"], "Bob");

    assert_eq!(
        value["document"]["style_sheets"].as_array().unwrap().len(),
        2
    );
    assert_eq!(value["document"]["style_sheets"][1]["name_u"], "Heading");
    assert_eq!(
        value["document"]["document_sheet_cells"]["Title"],
        "Old Drawing"
    );

    assert_eq!(value["masters"]["count"], 2);
    assert_eq!(value["masters"]["masters"][1]["name_u"], "Arrow");
    assert_eq!(value["theme"]["name"], "Office Theme");
    assert_eq!(value["theme"]["color_scheme"], "Office");
    assert_eq!(value["theme"]["font_scheme"], "Office");
    assert_eq!(value["theme"]["format_scheme"], "Office");
    assert_eq!(value["theme"]["major_font"], "Calibri Light");
    assert_eq!(value["theme"]["minor_font"], "Calibri");

    assert_eq!(value["page_count"], 2);
    let pages = value["pages"].as_array().unwrap();
    let first = &pages[0];
    assert_eq!(first["index"], 1);
    assert_eq!(first["id"], "0");
    assert_eq!(first["name"], "Page-1");
    assert_eq!(first["name_u"], "Page-1");
    assert_eq!(first["relation_id"], "rId1");
    assert_eq!(first["source"], "visio/pages/page1.xml");
    assert_eq!(first["width"], 8.5);
    assert_eq!(first["height"], 11.0);
    assert_eq!(first["page_sheet"]["cells"]["PageScale"], "1");
    assert_eq!(first["shape_count"], 3);
    let shapes = first["shapes"].as_array().unwrap();
    assert_eq!(shapes.len(), 2);
    let shape = &shapes[0];
    assert_eq!(shape["id"], "1");
    assert_eq!(shape["name_u"], "Sheet.1");
    assert_eq!(shape["type"], "Shape");
    assert_eq!(shape["master"], "0");
    assert_eq!(shape["master_shape"], "0");
    assert_eq!(shape["cells"]["PinX"], "4.25");
    assert_eq!(shape["cells"]["PinY"], "5.5");
    assert_eq!(shape["sections"]["Line"][0]["cells"]["Pattern"], "1");
    assert_eq!(
        shape["sections"]["Char"][0]["rows"][0]["cells"]["Size"],
        "0.1666666666666667"
    );
    assert_eq!(
        shape["sections"]["Paragraph"][0]["rows"][0]["cells"]["HorzAlign"],
        "1"
    );
    let geometry = shape["geometry"].as_array().unwrap();
    assert_eq!(geometry.len(), 1);
    assert_eq!(geometry[0]["index"], "0");
    let rows = geometry[0]["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["index"], "0");
    assert_eq!(rows[0]["type"], "MoveTo");
    assert_eq!(rows[0]["cells"]["X"], "0");
    assert_eq!(rows[1]["type"], "LineTo");
    assert_eq!(rows[1]["cells"]["Y"], "1");
    assert_eq!(shape["text"], "Hello & World!");
    let children = shape["children"].as_array().unwrap();
    assert_eq!(children.len(), 1);
    assert_eq!(children[0]["id"], "2");
    assert_eq!(children[0]["text"], "Nested & child");

    let connectors = first["connectors"].as_array().unwrap();
    assert_eq!(connectors.len(), 1);
    assert_eq!(connectors[0]["shape_id"], "3");
    assert_eq!(connectors[0]["name_u"], "Connector.3");
    assert_eq!(connectors[0]["begin_x"], "1");
    assert_eq!(connectors[0]["end_x"], "3");
    let connects = first["connects"].as_array().unwrap();
    assert_eq!(connects.len(), 1);
    assert_eq!(connects[0]["from_sheet"], "3");
    assert_eq!(connects[0]["from_cell"], "BeginX");
    assert_eq!(connects[0]["to_sheet"], "1");
    assert_eq!(connects[0]["to_cell"], "PinX");

    let second = &pages[1];
    assert_eq!(second["id"], "1");
    assert_eq!(second["name"], "Page-2");
    assert_eq!(second["width"], 11.0);
    assert_eq!(second["height"], 8.5);
    assert_eq!(second["shape_count"], 1);
    assert_eq!(second["shapes"][0]["text"], "Second page");
    assert_eq!(second["shapes"][0]["id"], "4");

    let media = value["media"].as_object().unwrap();
    assert_eq!(media.len(), 2);
    let image = &value["media"]["visio/media/image1.png"];
    assert_eq!(image["present"], true);
    assert_eq!(image["size"], 9);
    assert_eq!(image["sha256"], hex_digest(b"png-media"));
    let drawing = &value["media"]["visio/media/drawing.emf"];
    assert_eq!(drawing["sha256"], hex_digest(b"emf-media"));
}

#[test]
fn parses_utf16_page_xml_and_macro_enabled_variant() {
    let bytes = build_visio(
        "Macro Drawing",
        "First",
        "Second & <page>",
        true,
        true,
        true,
        false,
    );
    let value = parse_visio(&bytes).unwrap();
    assert_eq!(value["variant"], "vsdm");
    assert_eq!(value["pages"][1]["shapes"][0]["text"], "Second & <page>");
    assert_eq!(
        parse_visio(&bytes).unwrap(),
        value,
        "repeated parsing must be deterministic"
    );
    let reversed = build_visio(
        "Macro Drawing",
        "First",
        "Second & <page>",
        true,
        true,
        true,
        true,
    );
    assert_eq!(
        parse_visio(&reversed).unwrap(),
        value,
        "ZIP entry order must not change the semantic model"
    );
}

#[test]
fn falls_back_to_deterministic_page_filenames_without_relationships() {
    let bytes = build_visio("No Rels", "First", "Second", false, false, false, false);
    let value = parse_visio(&bytes).unwrap();
    assert_eq!(value["page_count"], 2);
    assert_eq!(value["pages"][0]["source"], "visio/pages/page1.xml");
    assert_eq!(value["pages"][1]["source"], "visio/pages/page2.xml");
    assert_eq!(value["pages"][0]["shapes"][0]["text"], "First!");
}

#[test]
fn rejects_malformed_and_over_limit_visio_packages() {
    assert!(parse_visio(b"not a zip").is_err());

    let mut parts = visio_parts("Bad", "x", "y", false, false, true);
    let content_types = parts
        .iter()
        .find(|(name, _)| name == "[Content_Types].xml")
        .map(|(_, data)| data.clone())
        .unwrap();
    assert!(
        parse_visio(&build_zip(
            &[("[Content_Types].xml".to_string(), content_types)],
            false
        ))
        .is_err()
    );

    let mut missing_document = visio_parts("Bad", "x", "y", false, false, true);
    missing_document.retain(|(name, _)| name != "visio/document.xml");
    assert!(parse_visio(&build_zip(&missing_document, false)).is_err());

    let mut missing_pages = visio_parts("Bad", "x", "y", false, false, true);
    missing_pages.retain(|(name, _)| name != "visio/pages/pages.xml");
    assert!(parse_visio(&build_zip(&missing_pages, false)).is_err());

    replace_part(
        &mut parts,
        "visio/pages/page1.xml",
        b"<PageContents><Shapes>".to_vec(),
    );
    assert!(parse_visio(&build_zip(&parts, false)).is_err());

    replace_part(
        &mut parts,
        "visio/pages/page1.xml",
        b"<!DOCTYPE PageContents><PageContents/>".to_vec(),
    );
    assert!(parse_visio(&build_zip(&parts, false)).is_err());

    let mut deep = String::from("<PageContents>");
    for _ in 0..80 {
        deep.push_str("<Shapes>");
    }
    deep.push_str("</PageContents>");
    replace_part(&mut parts, "visio/pages/page1.xml", deep.into_bytes());
    assert!(parse_visio(&build_zip(&parts, false)).is_err());

    let mut bad_root = visio_parts("Bad", "x", "y", false, false, true);
    replace_part(&mut bad_root, "visio/document.xml", b"<NotVisio/>".to_vec());
    assert!(parse_visio(&build_zip(&bad_root, false)).is_err());

    let mut bad_page_root = visio_parts("Bad", "x", "y", false, false, true);
    replace_part(
        &mut bad_page_root,
        "visio/pages/page1.xml",
        b"<NotPage/>".to_vec(),
    );
    assert!(parse_visio(&build_zip(&bad_page_root, false)).is_err());
}

#[test]
fn visio_survives_generic_malformed_corpus() {
    let seed = build_visio("Title", "One", "Two", false, false, true, false);
    malicious::audit_parser("visio", &seed, &[], parse_visio);
}
