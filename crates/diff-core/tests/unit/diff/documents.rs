//! Unit tests for this module, compiled as its child through `#[path]`.

use super::*;
use std::io::Write;
use std::path::PathBuf;

fn fixture(relative: &str) -> PathBuf {
    let mut path = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    path.pop();
    path.pop();
    path.join("fixtures").join(relative)
}

fn pdf_with_text(text: &[u8]) -> Vec<u8> {
    let mut content = b"BT /F1 12 Tf 72 720 Td (".to_vec();
    content.extend_from_slice(text);
    content.extend_from_slice(b") Tj ET");
    let objects: [Vec<u8>; 5] = [
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>".to_vec(),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".to_vec(),
        {
            let mut stream = format!("<< /Length {} >>\nstream\n", content.len()).into_bytes();
            stream.extend_from_slice(&content);
            stream.extend_from_slice(b"\nendstream");
            stream
        },
    ];
    let mut pdf = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (index, object) in objects.iter().enumerate() {
        offsets.push(pdf.len());
        pdf.extend_from_slice(format!("{} 0 obj\n", index + 1).as_bytes());
        pdf.extend_from_slice(object);
        pdf.extend_from_slice(b"\nendobj\n");
    }
    let xref = pdf.len();
    pdf.extend_from_slice(b"xref\n0 6\n0000000000 65535 f \n");
    for offset in offsets {
        pdf.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(b"trailer\n<< /Size 6 /Root 1 0 R >>\nstartxref\n");
    pdf.extend_from_slice(format!("{xref}\n%%EOF\n").as_bytes());
    pdf
}

fn pdf_with_pages(pages: &[(&str, &str)]) -> Vec<u8> {
    let mut objects = Vec::new();
    objects.push(b"<< /Type /Catalog /Pages 2 0 R >>".to_vec());
    let kids = (0..pages.len())
        .map(|index| format!("{} 0 R", 4 + index * 2))
        .collect::<Vec<_>>()
        .join(" ");
    objects.push(format!("<< /Type /Pages /Kids [{kids}] /Count {} >>", pages.len()).into_bytes());
    objects.push(
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>"
            .to_vec(),
    );
    for (index, (text, attributes)) in pages.iter().enumerate() {
        let page_id = 4 + index * 2;
        let content_id = page_id + 1;
        objects.push(
            format!(
                "<< /Type /Page /Parent 2 0 R /Resources << /Font << /F1 3 0 R >> >> /Contents {content_id} 0 R {attributes} >>"
            )
            .into_bytes(),
        );
        let content = format!("BT /F1 12 Tf 72 720 Td ({text}) Tj ET");
        objects.push(pdf_stream("", content.as_bytes()));
    }
    pdf_from_objects(&objects, 1, None)
}

#[test]
fn pdf_geometry_metadata_aligns_pages_by_content() {
    let left = pdf_with_pages(&[
        ("Alpha", "/MediaBox [0 0 612 792]"),
        ("Beta", "/MediaBox [0 0 612 792]"),
    ]);
    let right = pdf_with_pages(&[
        ("Alpha", "/MediaBox [0 0 612 792]"),
        ("Inserted", "/MediaBox [0 0 200 300] /Rotate 90"),
        ("Beta", "/MediaBox [0 0 612 792]"),
    ]);
    let diff = compare_pdf_documents(&left, &right).expect("valid PDFs");
    assert_eq!(diff.left_pages, Some(2));
    assert_eq!(diff.right_pages, Some(3));
    let size_changes: Vec<_> = diff
        .metadata
        .iter()
        .filter(|field| field.path.ends_with("/size"))
        .collect();
    assert_eq!(size_changes.len(), 1, "{:?}", diff.metadata);
    assert_eq!(size_changes[0].path, "metadata/page[2]/size");
    assert_eq!(size_changes[0].left, None);
    assert_eq!(size_changes[0].right.as_deref(), Some("200.0x300.0"));
    assert!(
        diff.metadata.iter().any(|field| {
            field.path == "metadata/page[2]/rotation"
                && field.left.is_none()
                && field.right.as_deref() == Some("90")
        }),
        "{:?}",
        diff.metadata
    );
    assert!(
        !diff
            .metadata
            .iter()
            .any(|field| field.path.starts_with("metadata/page[3]/")),
        "{:?}",
        diff.metadata
    );

    // A geometry change on a shifted, content-paired page is keyed by the
    // right page index and keeps both values.
    let changed_beta = pdf_with_pages(&[
        ("Alpha", "/MediaBox [0 0 612 792]"),
        ("Inserted", "/MediaBox [0 0 200 300]"),
        ("Beta", "/MediaBox [0 0 400 500]"),
    ]);
    let diff = compare_pdf_documents(&left, &changed_beta).expect("valid PDFs");
    let beta = diff
        .metadata
        .iter()
        .find(|field| field.path == "metadata/page[3]/size")
        .expect("paired page geometry change");
    assert_eq!(beta.left.as_deref(), Some("612.0x792.0"));
    assert_eq!(beta.right.as_deref(), Some("400.0x500.0"));
    assert!(diff.metadata.iter().any(|field| {
        field.path == "metadata/page[2]/size"
            && field.left.is_none()
            && field.right.as_deref() == Some("200.0x300.0")
    }));

    // Removed pages still report their geometry as removed.
    let shorter = pdf_with_pages(&[("Alpha", "/MediaBox [0 0 612 792]")]);
    let diff = compare_pdf_documents(&left, &shorter).expect("valid PDFs");
    let removed = diff
        .metadata
        .iter()
        .find(|field| field.path == "metadata/page[2]/size")
        .expect("removed page geometry");
    assert_eq!(removed.left.as_deref(), Some("612.0x792.0"));
    assert_eq!(removed.right, None);
}

fn pdf_from_objects(objects: &[Vec<u8>], root: u32, info: Option<u32>) -> Vec<u8> {
    let mut pdf = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (index, object) in objects.iter().enumerate() {
        offsets.push(pdf.len());
        pdf.extend_from_slice(format!("{} 0 obj\n", index + 1).as_bytes());
        pdf.extend_from_slice(object);
        pdf.extend_from_slice(b"\nendobj\n");
    }
    let xref = pdf.len();
    pdf.extend_from_slice(
        format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
    );
    for offset in offsets {
        pdf.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    let info_entry = info
        .map(|id| format!(" /Info {id} 0 R"))
        .unwrap_or_default();
    pdf.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root {root} 0 R{info_entry} >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    pdf
}

fn pdf_stream(dict_entries: &str, content: &[u8]) -> Vec<u8> {
    let mut stream =
        format!("<< {dict_entries} /Length {} >>\nstream\n", content.len()).into_bytes();
    stream.extend_from_slice(content);
    stream.extend_from_slice(b"\nendstream");
    stream
}

fn shape(name: &str, text: &str) -> ParsedShape {
    ParsedShape {
        name: name.to_string(),
        kind: "text".to_string(),
        text: text.to_string(),
        geometry: None,
        font_metrics: None,
        table: None,
        media: None,
        media_sha256: None,
        media_size: None,
    }
}

fn table(path: &str, text: &str) -> ParsedTableRows {
    ParsedTableRows {
        path: path.to_string(),
        rows: vec![vec!["header".to_string()], vec![text.to_string()]],
    }
}

#[test]
fn bounds_pdf_operand_array_recursion() {
    let mut nested = lopdf::Object::String(b"deep".to_vec(), lopdf::StringFormat::Literal);
    for _ in 0..PDF_MAX_OPERAND_DEPTH + 10 {
        nested = lopdf::Object::Array(vec![nested]);
    }
    let mut text = String::new();
    decode_pdf_text_operands(&mut text, &PdfFontDecoder::Windows1252, &[nested], 0);
    assert!(text.trim().is_empty(), "{text:?}");

    let shallow = lopdf::Object::Array(vec![lopdf::Object::String(
        b"ok".to_vec(),
        lopdf::StringFormat::Literal,
    )]);
    let mut text = String::new();
    decode_pdf_text_operands(&mut text, &PdfFontDecoder::Windows1252, &[shallow], 0);
    assert!(text.contains("ok"), "{text:?}");
}

#[test]
fn docx_tables_align_by_content_instead_of_index() {
    let left = vec![table("body/tbl[1]", "old"), table("body/tbl[2]", "stable")];
    let right = vec![
        table("body/tbl[1]", "brand new"),
        table("body/tbl[2]", "second new"),
        table("body/tbl[3]", "stable"),
    ];
    let diffs = compare_docx_tables(&left, &right, 100);
    assert_eq!(diffs.len(), 3, "{diffs:?}");
    let mut kinds = Vec::new();
    for diff in &diffs {
        for row in &diff.table.rows {
            kinds.push(row.kind);
        }
    }
    assert!(kinds.contains(&RowChangeKind::Removed), "{kinds:?}");
    assert!(kinds.contains(&RowChangeKind::Added), "{kinds:?}");
    assert_eq!(
        diffs
            .iter()
            .filter(|diff| diff.path == "body/tbl[3]")
            .count(),
        0,
        "the unchanged stable table must not be reported"
    );
}

#[test]
fn oversized_docx_media_marks_the_document_incomplete() {
    let document = r#"<?xml version="1.0"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>same</w:t></w:r></w:p></w:body></w:document>"#;
    let media = "x".repeat(4096);
    let docx = build_zip(&[
        ("word/document.xml", document),
        ("word/media/big.bin", &media),
    ]);
    let diff = compare_docx_documents_with_budget(
        &docx,
        &docx,
        100,
        100,
        Arc::new(ResourceBudget::new(1024 * 1024)),
        1024,
    )
    .unwrap();
    assert!(diff.input_truncated, "{diff:?}");
}

#[test]
fn duplicate_shape_names_keep_every_occurrence() {
    let left = vec![shape("Dup", "Title\nOld body"), shape("Dup", "same")];
    let right = vec![shape("Dup", "Title\nNew body"), shape("Dup", "same")];
    let changes = compare_shapes(&left, &right, 1, 10);
    assert_eq!(changes.len(), 1, "{changes:?}");
    assert_eq!(changes[0].name, "Dup");
    assert!(changes[0].text.is_some(), "{changes:?}");
}

#[test]
fn pdf_font_byte_strings_do_not_collapse_to_replacement_characters() {
    let left = pdf_with_text(b"caf\xe9");
    let right = pdf_with_text(b"caf\xe8");
    let diff = compare_pdf_documents(&left, &right).expect("valid PDFs");
    assert!(
        !diff.blocks.is_empty(),
        "different text should produce a block change"
    );
    let text = diff
        .blocks
        .iter()
        .flat_map(|block| block.left.iter().chain(block.right.iter()))
        .cloned()
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("café"), "{text:?}");
    assert!(text.contains("cafè"), "{text:?}");
    let change = diff
        .blocks
        .iter()
        .find(|block| block.path.contains("/block["))
        .expect("positioned block change");
    assert_eq!(change.left.as_deref(), Some("café"));
    assert_eq!(change.right.as_deref(), Some("cafè"));
}

#[test]
fn pdf_positioned_blocks_decode_tounicode_and_tj_spacing() {
    let cmap = b"/CIDInit /ProcSet findresource begin\n\
12 dict begin\n\
begincmap\n\
1 begincodespacerange\n\
<00> <FF>\n\
endcodespacerange\n\
2 beginbfchar\n\
<01> <0041>\n\
<02> <0042>\n\
endbfchar\n\
1 beginbfrange\n\
<03> <04> <0043>\n\
endbfrange\n\
endcmap\n\
end\n\
end";
    let content = b"BT /F1 12 Tf 72 720 Td <0102> Tj 0 -14 Td [<03> -300 <04>] TJ ET\n\
BT /F1 12 Tf 14 TL 72 600 Td <01> Tj <02> ' 0 0 <03> \" ET";
    let objects = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 4 0 R >> >> /Contents 6 0 R >>".to_vec(),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding /ToUnicode 5 0 R >>".to_vec(),
        pdf_stream("", cmap),
        pdf_stream("", content),
    ];
    let pdf = pdf_from_objects(&objects, 1, None);
    let parsed = parse_pdf(&pdf).unwrap();
    let blocks: Vec<(&str, Option<&str>)> = parsed
        .blocks
        .iter()
        .map(|block| (block.text.as_str(), block.position.as_deref()))
        .collect();
    assert_eq!(
        blocks,
        vec![
            ("AB", Some("x=72.0,y=720.0")),
            ("C D", Some("x=72.0,y=706.0")),
            ("A", Some("x=72.0,y=600.0")),
            ("B", Some("x=72.0,y=586.0")),
            ("C", Some("x=72.0,y=572.0")),
        ]
    );
    assert_eq!(
        parsed.pages,
        vec!["ABC D\nA\nB\nC".to_string()],
        "{:?}",
        parsed.pages
    );
    assert_eq!(parsed.blocks[0].path, "page[1]/block[1]");
}

#[test]
fn pdf_positioned_blocks_decode_multibyte_tounicode_codes() {
    let cmap = b"/CIDInit /ProcSet findresource begin\n\
12 dict begin\n\
begincmap\n\
1 begincodespacerange\n\
<0000> <FFFF>\n\
endcodespacerange\n\
2 beginbfchar\n\
<0001> <4E2D>\n\
<0002> <6587>\n\
endbfchar\n\
endcmap\n\
end\n\
end";
    let content = b"BT /F1 12 Tf 72 720 Td <00010002> Tj ET";
    let objects = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 4 0 R >> >> /Contents 6 0 R >>".to_vec(),
        b"<< /Type /Font /Subtype /Type0 /BaseFont /Test /Encoding /Identity-H /ToUnicode 5 0 R >>".to_vec(),
        pdf_stream("", cmap),
        pdf_stream("", content),
    ];
    let pdf = pdf_from_objects(&objects, 1, None);
    let parsed = parse_pdf(&pdf).unwrap();
    assert_eq!(parsed.pages, vec!["中文".to_string()]);
    assert_eq!(parsed.blocks.len(), 1, "{:?}", parsed.blocks);
    assert_eq!(parsed.blocks[0].text, "中文");
    assert_eq!(parsed.blocks[0].position.as_deref(), Some("x=72.0,y=720.0"));
}

#[test]
fn pdf_tracks_text_lines_matrices_and_rotation() {
    let font = b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>"
        .to_vec();
    let make = |content: &[u8]| {
        let objects = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>".to_vec(),
            font.clone(),
            pdf_stream("", content),
        ];
        pdf_from_objects(&objects, 1, None)
    };
    let content = b"BT /F1 12 Tf 16 TL 72 720 Td (A) Tj T* (B) Tj 0 -4 TD (C) Tj T* (D) Tj ET\n\
BT /F1 12 Tf 0 1 -1 0 100 200 Tm (Up) Tj ET";
    let pdf = make(content);
    let parsed = parse_pdf(&pdf).unwrap();
    let blocks: Vec<(&str, Option<&str>)> = parsed
        .blocks
        .iter()
        .map(|block| (block.text.as_str(), block.position.as_deref()))
        .collect();
    assert_eq!(
        blocks,
        vec![
            ("A", Some("x=72.0,y=720.0")),
            ("B", Some("x=72.0,y=704.0")),
            ("C", Some("x=72.0,y=700.0")),
            ("D", Some("x=72.0,y=696.0")),
            ("Up", Some("x=100.0,y=200.0,rotate=90.0")),
        ]
    );

    let left = make(
        b"BT /F1 12 Tf 16 TL 72 720 Td (A) Tj T* (B) Tj 0 -4 TD (C) Tj T* (D) Tj ET\n\
BT /F1 12 Tf 1 0 0 1 100 200 Tm (Up) Tj ET",
    );
    let right = make(content);
    let diff = compare_pdf_documents(&left, &right).expect("valid PDFs");
    let up = diff
        .blocks
        .iter()
        .find(|block| block.right.as_deref() == Some("Up"))
        .expect("rotated block change");
    assert_eq!(up.change, ChangeKind::Changed);
    let position = up.position.as_ref().expect("position change");
    assert_eq!(position.left.as_deref(), Some("x=100.0,y=200.0"));
    assert_eq!(
        position.right.as_deref(),
        Some("x=100.0,y=200.0,rotate=90.0")
    );
}

#[test]
fn pdf_extracts_positioned_text_from_form_xobjects() {
    let form_content = b"BT /F1 12 Tf 10 20 Td (In form) Tj ET";
    let page_content = b"q 1 0 0 1 5 7 cm /Fm1 Do Q BT /F1 12 Tf 0 0 Td (Top) Tj ET";
    let objects = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 4 0 R >> /XObject << /Fm1 5 0 R >> >> /Contents 6 0 R >>".to_vec(),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".to_vec(),
        pdf_stream(
            "/Type /XObject /Subtype /Form /BBox [0 0 100 100] /Matrix [2 0 0 2 50 60] /Resources << /Font << /F1 4 0 R >> >>",
            form_content,
        ),
        pdf_stream("", page_content),
    ];
    let pdf = pdf_from_objects(&objects, 1, None);
    let parsed = parse_pdf(&pdf).unwrap();
    assert_eq!(parsed.pages, vec!["In form\nTop".to_string()]);
    assert_eq!(parsed.blocks.len(), 2, "{:?}", parsed.blocks);
    assert_eq!(parsed.blocks[0].text, "In form");
    assert_eq!(parsed.blocks[0].path, "page[1]/block[1]");
    assert_eq!(
        parsed.blocks[0].position.as_deref(),
        Some("x=75.0,y=107.0,scale=2.00x2.00")
    );
    assert_eq!(parsed.blocks[1].text, "Top");
    assert_eq!(parsed.blocks[1].path, "page[1]/block[2]");
    assert_eq!(parsed.blocks[1].position.as_deref(), Some("x=0.0,y=0.0"));
}

#[test]
fn pdf_page_boxes_inherit_geometry_and_decode_metadata() {
    let make = |parent_attrs: &str, page_attrs: &str, content: &[u8]| {
        let objects = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            format!("<< /Type /Pages /Kids [3 0 R] /Count 1 {parent_attrs} >>").into_bytes(),
            format!(
                "<< /Type /Page /Parent 2 0 R /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R {page_attrs} >>"
            )
            .into_bytes(),
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>"
                .to_vec(),
            pdf_stream("", content),
            b"<< /Title (caf\xe9) /Author <FEFF00410042> /Keywords (old) >>".to_vec(),
        ];
        pdf_from_objects(&objects, 1, Some(6))
    };
    let content = b"BT /F1 12 Tf 72 720 Td (Page box) Tj ET";
    let left = make(
        "/MediaBox [10 20 622 812] /Rotate 90",
        "/CropBox [20 30 522 732]",
        content,
    );
    let parsed = parse_pdf(&left).unwrap();
    assert_eq!(
        parsed.metadata.get("info/Title").map(String::as_str),
        Some("café")
    );
    assert_eq!(
        parsed.metadata.get("info/Author").map(String::as_str),
        Some("AB")
    );
    assert_eq!(
        parsed.metadata.get("info/Keywords").map(String::as_str),
        Some("old")
    );
    assert_eq!(
        parsed.metadata.get("page[1]/size").map(String::as_str),
        Some("612.0x792.0")
    );
    assert_eq!(
        parsed.metadata.get("page[1]/crop-box").map(String::as_str),
        Some("20.0,30.0,522.0,732.0")
    );
    assert_eq!(
        parsed.metadata.get("page[1]/rotation").map(String::as_str),
        Some("90")
    );

    let right = make(
        "/MediaBox [0 0 612 792] /Rotate 0",
        "/CropBox [0 0 612 792]",
        content,
    );
    let diff = compare_pdf_documents(&left, &right).expect("valid PDFs");
    assert!(
        diff.metadata
            .iter()
            .any(|field| field.path == "metadata/page[1]/rotation"),
        "{:?}",
        diff.metadata
    );
    assert!(
        diff.metadata
            .iter()
            .any(|field| field.path == "metadata/page[1]/crop-box"),
        "{:?}",
        diff.metadata
    );
    assert!(
        !diff
            .metadata
            .iter()
            .any(|field| field.path == "metadata/page[1]/size"),
        "{:?}",
        diff.metadata
    );
    assert!(diff.blocks.is_empty(), "{:?}", diff.blocks);
}

#[test]
fn extracts_pdf_text_with_page_markers() {
    let bytes = std::fs::read(fixture("pdf/new.pdf")).unwrap();
    let text = extract_pdf_text(&bytes).unwrap();
    assert!(text.starts_with("# PDF pages: 14"), "{text:.120}");
    assert!(text.contains("# Page 1"));
    assert!(text.contains("# Page 2"));
    assert!(text.contains("Trace-based Just-in-Time"));
}

fn build_zip(files: &[(&str, &str)]) -> Vec<u8> {
    let mut buffer = Vec::new();
    {
        let mut writer = zip::ZipWriter::new(std::io::Cursor::new(&mut buffer));
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        for (name, data) in files {
            writer.start_file(*name, options).unwrap();
            writer.write_all(data.as_bytes()).unwrap();
        }
        writer.finish().unwrap();
    }
    buffer
}

#[test]
fn extracts_ofd_text() {
    let content = r#"<?xml version="1.0"?>
<ofd:Page xmlns:ofd="http://www.ofdspec.org/2016">
  <ofd:Content>
<ofd:TextObject>
  <ofd:TextCode X="10" Y="10">Hello OFD</ofd:TextCode>
  <ofd:TextCode X="10" Y="20">Second line</ofd:TextCode>
</ofd:TextObject>
  </ofd:Content>
</ofd:Page>"#;
    let bytes = build_zip(&[
        ("OFD.xml", "<ofd:OFD/>"),
        ("Doc_0/Pages/Page_0/Content.xml", content),
    ]);
    let text = extract_ofd_text(&bytes).unwrap();
    assert!(text.contains("Hello OFD"));
    assert!(text.contains("Second line"));
    assert!(text.contains("# Page 1"));
}

fn ofd_page_xml(text: &str) -> String {
    format!(
        r#"<?xml version="1.0"?>
<ofd:Page xmlns:ofd="http://www.ofdspec.org/2016">
  <ofd:Content>
    <ofd:TextObject ID="1">
      <ofd:TextCode X="0" Y="0">{text}</ofd:TextCode>
    </ofd:TextObject>
  </ofd:Content>
</ofd:Page>"#
    )
}

fn ofd_with_ordered_pages(title: &str, pages: &[(&str, &str)]) -> Vec<u8> {
    let manifest = format!(
        r#"<?xml version="1.0"?>
<ofd:OFD xmlns:ofd="http://www.ofdspec.org/2016" Version="1.0">
  <ofd:DocBody>
    <ofd:DocInfo><ofd:Title>{title}</ofd:Title></ofd:DocInfo>
    <ofd:DocRoot>Doc_0/Document.xml</ofd:DocRoot>
  </ofd:DocBody>
</ofd:OFD>"#
    );
    let mut document = String::from(
        r#"<?xml version="1.0"?><ofd:Document xmlns:ofd="http://www.ofdspec.org/2016"><ofd:Pages>"#,
    );
    for (index, (part, _)) in pages.iter().enumerate() {
        document.push_str(&format!(
            r#"<ofd:Page ID="{id}" BaseLoc="Pages/{part}/Content.xml"/>"#,
            id = index + 1,
            part = part
        ));
    }
    document.push_str("</ofd:Pages></ofd:Document>");

    let mut owned: Vec<(String, String)> = vec![
        ("OFD.xml".to_string(), manifest),
        ("Doc_0/Document.xml".to_string(), document),
    ];
    for (part, text) in pages {
        owned.push((
            format!("Doc_0/Pages/{part}/Content.xml"),
            ofd_page_xml(text),
        ));
    }
    let files: Vec<(&str, &str)> = owned
        .iter()
        .map(|(name, data)| (name.as_str(), data.as_str()))
        .collect();
    build_zip(&files)
}

#[test]
fn ofd_page_order_follows_document_then_natural_fallback() {
    let manifest = r#"<?xml version="1.0"?>
<ofd:OFD xmlns:ofd="http://www.ofdspec.org/2016">
  <ofd:DocBody>
    <ofd:DocInfo><ofd:Title>Ordered</ofd:Title></ofd:DocInfo>
    <ofd:DocRoot>Doc_0/Document.xml</ofd:DocRoot>
  </ofd:DocBody>
</ofd:OFD>"#;
    let document = r#"<?xml version="1.0"?>
<ofd:Document xmlns:ofd="http://www.ofdspec.org/2016">
  <ofd:Pages>
    <ofd:Page ID="2" BaseLoc="Pages/Page_1/Content.xml"/>
    <ofd:Page ID="1" BaseLoc="Pages/Page_0/Content.xml"/>
  </ofd:Pages>
</ofd:Document>"#;
    let page_zero = ofd_page_xml("File zero");
    let page_one = ofd_page_xml("File one");
    let ordered = build_zip(&[
        ("OFD.xml", manifest),
        ("Doc_0/Document.xml", document),
        ("Doc_0/Pages/Page_0/Content.xml", page_zero.as_str()),
        ("Doc_0/Pages/Page_1/Content.xml", page_one.as_str()),
    ]);
    let text = extract_ofd_text(&ordered).unwrap();
    let first = text.find("# Page 1\nFile one").unwrap();
    let second = text.find("# Page 2\nFile zero").unwrap();
    assert!(first < second, "{text}");

    let page_two = ofd_page_xml("Two");
    let page_ten = ofd_page_xml("Ten");
    let annotation = ofd_page_xml("Ignored annotation");
    let fallback = build_zip(&[
        ("OFD.xml", manifest),
        ("Doc_0/Pages/Page_10/Content.xml", page_ten.as_str()),
        ("Doc_0/Pages/Page_2/Content.xml", page_two.as_str()),
        ("Doc_0/Pages/Page_2/Annotations.xml", annotation.as_str()),
    ]);
    let text = extract_ofd_text(&fallback).unwrap();
    let two = text.find("# Page 1\nTwo").unwrap();
    let ten = text.find("# Page 2\nTen").unwrap();
    assert!(two < ten, "{text}");
    assert!(!text.contains("Ignored annotation"), "{text}");
}

#[test]
fn ofd_decodes_entities_and_compares_positions_sizes_and_fonts() {
    let make = |size: &str, boundary: &str, font_size: &str, second_line: &str| {
        let content = format!(
            r#"<?xml version="1.0"?>
<ofd:Page xmlns:ofd="http://www.ofdspec.org/2016">
  <ofd:Area><ofd:PhysicalBox>{size}</ofd:PhysicalBox></ofd:Area>
  <ofd:Content>
    <ofd:TextObject ID="1" Boundary="{boundary}" Font="F1" Size="{font_size}">
      <ofd:TextCode X="5" Y="6">AT&amp;T &lt;x&gt; &#x4E2D;&#25991; &quot;ok&quot;</ofd:TextCode>
      <ofd:TextCode X="5" Y="16">{second_line}</ofd:TextCode>
    </ofd:TextObject>
  </ofd:Content>
</ofd:Page>"#
        );
        build_zip(&[
            (
                "OFD.xml",
                r#"<ofd:OFD xmlns:ofd="http://www.ofdspec.org/2016"><ofd:DocBody><ofd:DocRoot>Doc_0/Document.xml</ofd:DocRoot></ofd:DocBody></ofd:OFD>"#,
            ),
            ("Doc_0/Pages/Page_0/Content.xml", content.as_str()),
        ])
    };
    let left = make("0 0 210 297", "10 20 100 40", "4.2", "Line &amp; two");
    let right = make("0 0 210 300", "12 20 100 40", "5.0", "Line &amp; changed");
    let text = extract_ofd_text(&left).unwrap();
    assert!(
        text.contains("AT&T <x> 中文 \"ok\""),
        "entities were not decoded: {text}"
    );
    assert!(text.contains("Line & two"), "{text}");

    let diff = compare_ofd_documents(&left, &right).unwrap();
    assert_eq!(diff.left_pages, Some(1));
    assert_eq!(diff.right_pages, Some(1));
    let size = diff
        .metadata
        .iter()
        .find(|field| field.path == "metadata/page[1]/size")
        .expect("page size metadata change");
    assert_eq!(size.left.as_deref(), Some("210.0x297.0"));
    assert_eq!(size.right.as_deref(), Some("210.0x300.0"));

    let first = diff
        .blocks
        .iter()
        .find(|block| block.path == "page[1]/block[1]")
        .expect("first positioned OFD block");
    assert_eq!(first.left.as_deref(), Some("AT&T <x> 中文 \"ok\""));
    let style = first.style.as_ref().expect("font style change");
    assert_eq!(style.left.as_deref(), Some("font=F1;size=4.2"));
    assert_eq!(style.right.as_deref(), Some("font=F1;size=5.0"));
    let position = first.position.as_ref().expect("position change");
    assert_eq!(position.left.as_deref(), Some("x=15.0,y=26.0"));
    assert_eq!(position.right.as_deref(), Some("x=17.0,y=26.0"));

    let second = diff
        .blocks
        .iter()
        .find(|block| block.path == "page[1]/block[2]")
        .expect("second positioned OFD block");
    assert_eq!(second.change, ChangeKind::Changed);
    assert_eq!(second.left.as_deref(), Some("Line & two"));
    assert_eq!(second.right.as_deref(), Some("Line & changed"));
}

#[test]
fn ofd_compares_docinfo_templates_media_and_signatures() {
    let make = |title: &str,
                author: &str,
                default_size: &str,
                header: &str,
                media: &str,
                signature: &str| {
        let manifest = format!(
            r#"<?xml version="1.0"?>
<ofd:OFD xmlns:ofd="http://www.ofdspec.org/2016" Version="1.0">
  <ofd:DocBody>
    <ofd:DocInfo>
      <ofd:DocID>doc-1</ofd:DocID>
      <ofd:Title>{title}</ofd:Title>
      <ofd:Author>{author}</ofd:Author>
      <ofd:CustomDatas><ofd:CustomData Name="Dept">R&amp;D</ofd:CustomData></ofd:CustomDatas>
    </ofd:DocInfo>
    <ofd:DocRoot>Doc_0/Document.xml</ofd:DocRoot>
    <ofd:Signatures>Doc_0/Signs/Signatures.xml</ofd:Signatures>
  </ofd:DocBody>
</ofd:OFD>"#
        );
        let document = format!(
            r#"<?xml version="1.0"?>
<ofd:Document xmlns:ofd="http://www.ofdspec.org/2016">
  <ofd:CommonData>
    <ofd:PageArea><ofd:PhysicalBox>{default_size}</ofd:PhysicalBox></ofd:PageArea>
  </ofd:CommonData>
  <ofd:Pages><ofd:Page ID="1" BaseLoc="Pages/Page_0/Content.xml"/></ofd:Pages>
</ofd:Document>"#
        );
        let page = r#"<?xml version="1.0"?>
<ofd:Page xmlns:ofd="http://www.ofdspec.org/2016">
  <ofd:Content>
    <ofd:TextObject ID="1"><ofd:TextCode X="0" Y="0">Body</ofd:TextCode></ofd:TextObject>
  </ofd:Content>
  <ofd:Templates><ofd:TemplatePage ID="2" BaseLoc="Tpls/Tpl_0/Content.xml"/></ofd:Templates>
</ofd:Page>"#;
        let template = ofd_page_xml(header);
        let signatures = format!(
            r#"<?xml version="1.0"?><ofd:Signatures xmlns:ofd="http://www.ofdspec.org/2016">{signature}</ofd:Signatures>"#
        );
        build_zip(&[
            ("OFD.xml", manifest.as_str()),
            ("Doc_0/Document.xml", document.as_str()),
            ("Doc_0/Pages/Page_0/Content.xml", page),
            ("Doc_0/Tpls/Tpl_0/Content.xml", template.as_str()),
            ("Doc_0/Res/image_0.png", media),
            ("Doc_0/Signs/Signatures.xml", signatures.as_str()),
        ])
    };
    let left = make(
        "A &amp; B",
        "Alice &amp; Bob",
        "0 0 100 200",
        "Old header",
        "old-image",
        "sig-a",
    );
    let right = make(
        "A &amp; C",
        "Alice &amp; Carol",
        "0 0 100 300",
        "New header",
        "new-image",
        "sig-b",
    );

    let text = extract_ofd_text(&left).unwrap();
    assert!(text.contains("Old header"), "{text}");
    assert!(text.contains("Body"), "{text}");

    let diff = compare_ofd_documents(&left, &right).unwrap();
    let title = diff
        .metadata
        .iter()
        .find(|field| field.path == "metadata/docinfo/Title")
        .expect("DocInfo title change");
    assert_eq!(title.left.as_deref(), Some("A & B"));
    assert_eq!(title.right.as_deref(), Some("A & C"));
    let author = diff
        .metadata
        .iter()
        .find(|field| field.path == "metadata/docinfo/Author")
        .expect("DocInfo author change");
    assert_eq!(author.left.as_deref(), Some("Alice & Bob"));
    assert_eq!(author.right.as_deref(), Some("Alice & Carol"));
    assert!(
        diff.metadata
            .iter()
            .any(|field| field.path == "metadata/page[1]/size"),
        "{:?}",
        diff.metadata
    );
    assert!(
        diff.metadata
            .iter()
            .any(|field| field.path.starts_with("metadata/signature/")),
        "{:?}",
        diff.metadata
    );
    assert!(
        diff.blocks.iter().any(|block| {
            block.path == "page[1]/block[2]"
                && block.left.as_deref() == Some("Old header")
                && block.right.as_deref() == Some("New header")
        }),
        "{:?}",
        diff.blocks
    );
    let media = diff
        .media
        .iter()
        .find(|media| media.path == "Doc_0/Res/image_0.png")
        .expect("OFD media change");
    assert_eq!(media.kind, "image");
    assert!(media.left_size.is_some() && media.right_size.is_some());
}

#[test]
fn ofd_page_insertion_and_move_align_without_shifting_blocks() {
    let left = ofd_with_ordered_pages("Pages", &[("Page_0", "Alpha"), ("Page_1", "Beta")]);
    let right = ofd_with_ordered_pages(
        "Pages",
        &[
            ("Page_0", "Alpha"),
            ("Page_1", "Inserted"),
            ("Page_2", "Beta"),
        ],
    );
    let diff = compare_ofd_documents(&left, &right).unwrap();
    assert_eq!(diff.left_pages, Some(2));
    assert_eq!(diff.right_pages, Some(3));
    assert_eq!(diff.blocks.len(), 1, "{:?}", diff.blocks);
    assert_eq!(diff.blocks[0].change, ChangeKind::Added);
    assert_eq!(diff.blocks[0].path, "page[2]/block[1]");
    assert_eq!(diff.blocks[0].right.as_deref(), Some("Inserted"));

    let left = ofd_with_ordered_pages(
        "Pages",
        &[("Page_0", "Alpha"), ("Page_1", "Beta"), ("Page_2", "Gamma")],
    );
    let right = ofd_with_ordered_pages(
        "Pages",
        &[("Page_0", "Beta"), ("Page_1", "Gamma"), ("Page_2", "Alpha")],
    );
    let diff = compare_ofd_documents(&left, &right).unwrap();
    let moved = diff
        .blocks
        .iter()
        .find(|block| block.change == ChangeKind::Moved)
        .expect("moved page block");
    assert_eq!(moved.right.as_deref(), Some("Alpha"));
    assert_eq!(moved.moved_from.as_deref(), Some("page[1]/block[1]"));
    assert_eq!(moved.path, "page[3]/block[1]");
}

#[test]
fn ofd_budgeted_comparison_reports_block_and_budget_truncation() {
    let left = ofd_with_ordered_pages("Pages", &[("Page_0", "Alpha"), ("Page_1", "Beta")]);
    let right = ofd_with_ordered_pages("Pages", &[("Page_0", "Alpha"), ("Page_1", "Beta")]);
    let diff = compare_ofd_documents_with_budget(
        &left,
        &right,
        1,
        Arc::new(ResourceBudget::new(1024 * 1024)),
        1024 * 1024,
    )
    .unwrap();
    assert!(diff.truncated, "{diff:?}");
    assert!(diff.blocks.is_empty(), "{:?}", diff.blocks);

    let error = compare_ofd_documents_with_budget(
        &left,
        &right,
        100,
        Arc::new(ResourceBudget::new(8)),
        1024 * 1024,
    )
    .unwrap_err();
    assert!(error.contains("expanded-bytes budget exhausted"), "{error}");
}

#[test]
fn ofd_rejects_wrong_manifest_root() {
    let page = ofd_page_xml("Hello");
    let bad_manifest = build_zip(&[
        (
            "OFD.xml",
            r#"<ofd:NotOFD xmlns:ofd="http://www.ofdspec.org/2016"/>"#,
        ),
        ("Doc_0/Pages/Page_0/Content.xml", page.as_str()),
    ]);
    let error = extract_ofd_text(&bad_manifest).unwrap_err();
    assert!(error.contains("OFD.xml root is not OFD"), "{error}");
}

#[test]
fn extracts_docx_text_and_headers() {
    let document = r#"<?xml version="1.0"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
<w:p><w:r><w:t>Hello </w:t></w:r><w:r><w:t>world</w:t></w:r></w:p>
<w:p><w:r><w:t>Second paragraph</w:t></w:r></w:p>
  </w:body>
</w:document>"#;
    let header = r#"<?xml version="1.0"?>
<w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:p><w:r><w:t>Confidential header</w:t></w:r></w:p>
</w:hdr>"#;
    let bytes = build_zip(&[
        ("word/document.xml", document),
        ("word/header1.xml", header),
    ]);
    let text = extract_docx_text(&bytes).unwrap();
    assert!(text.contains("Hello world"));
    assert!(text.contains("Second paragraph"));
    assert!(text.contains("Confidential header"));
}

#[test]
fn docx_table_input_stops_at_the_row_cap() {
    let rows: String = (0..10)
        .map(|index| {
            format!("<w:tr><w:tc><w:p><w:r><w:t>row {index}</w:t></w:r></w:p></w:tc></w:tr>")
        })
        .collect();
    let document = format!(
        "<?xml version=\"1.0\"?><w:document xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\"><w:body><w:tbl>{rows}</w:tbl></w:body></w:document>"
    );
    let bytes = build_zip(&[("word/document.xml", &document)]);
    let package = Package::new(&bytes).unwrap();
    let parsed = parse_docx(&package, 100, 2).unwrap();
    assert!(parsed.truncated);
    assert_eq!(parsed.tables.len(), 1);
    assert_eq!(parsed.tables[0].rows.len(), 2);
}

#[test]
fn follows_presentation_order_and_maps_notes() {
    let presentation = r#"<?xml version="1.0"?>
<p:presentation xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main"
                xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <p:sldIdLst>
    <p:sldId id="256" r:id="rId2"/>
    <p:sldId id="257" r:id="rId1"/>
  </p:sldIdLst>
</p:presentation>"#;
    let rels = r#"<?xml version="1.0"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide" Target="slides/slide1.xml"/>
  <Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide" Target="slides/slide2.xml"/>
</Relationships>"#;
    let slide = |text: &str| {
        format!(
            r#"<?xml version="1.0"?>
<p:sld xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"
       xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main">
  <p:cSld><p:spTree><p:sp><p:txBody>
    <a:p><a:r><a:t>{text}</a:t></a:r></a:p>
  </p:txBody></p:sp></p:spTree></p:cSld>
</p:sld>"#
        )
    };
    let notes = r#"<?xml version="1.0"?>
<p:notes xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">
  <p:cSld><p:spTree><p:sp><p:txBody>
    <a:p><a:r><a:t>Note for first</a:t></a:r></a:p>
  </p:txBody></p:sp></p:spTree></p:cSld>
</p:notes>"#;
    let slide_rels = r#"<?xml version="1.0"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/notesSlide" Target="../notesSlides/notesSlide1.xml"/>
</Relationships>"#;
    let slide_one = slide("First slide");
    let slide_two = slide("Second slide");
    let bytes = build_zip(&[
        ("ppt/presentation.xml", presentation),
        ("ppt/_rels/presentation.xml.rels", rels),
        ("ppt/slides/slide1.xml", slide_one.as_str()),
        ("ppt/slides/slide2.xml", slide_two.as_str()),
        ("ppt/slides/_rels/slide1.xml.rels", slide_rels),
        ("ppt/notesSlides/notesSlide1.xml", notes),
    ]);
    let text = extract_pptx_text(&bytes).unwrap();
    let second = text.find("# Slide 1\nSecond slide").unwrap();
    let first = text.find("# Slide 2\nFirst slide").unwrap();
    assert!(second < first, "{text}");
    let note = text.find("# Notes 2\nNote for first").unwrap();
    assert!(note > first, "{text}");
}

#[test]
fn page_insertion_does_not_shift_later_pages() {
    let diff = compare_page_documents(
        "pdf",
        &["Page A".to_string()],
        &["Inserted".to_string(), "Page A".to_string()],
    )
    .unwrap();
    assert_eq!(diff.left_pages, Some(1));
    assert_eq!(diff.right_pages, Some(2));
    assert_eq!(diff.blocks.len(), 1, "{:?}", diff.blocks);
    assert_eq!(diff.blocks[0].change, ChangeKind::Added);
    assert_eq!(diff.blocks[0].path, "page[1]");
}

#[test]
fn compares_docx_paragraphs_by_path() {
    let left = r#"<?xml version="1.0"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p><w:r><w:t>First paragraph</w:t></w:r></w:p>
    <w:p><w:r><w:t>Old value</w:t></w:r></w:p>
  </w:body>
</w:document>"#;
    let right = r#"<?xml version="1.0"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p><w:r><w:t>First paragraph</w:t></w:r></w:p>
    <w:p><w:r><w:t>New value</w:t></w:r></w:p>
  </w:body>
</w:document>"#;
    let left_bytes = build_zip(&[("word/document.xml", left)]);
    let right_bytes = build_zip(&[("word/document.xml", right)]);
    let diff = compare_docx_documents(&left_bytes, &right_bytes, 100, 100).unwrap();
    assert_eq!(diff.format, "docx");
    assert_eq!(diff.blocks.len(), 1);
    assert_eq!(diff.blocks[0].path, "body/p[2]");
    assert_eq!(diff.blocks[0].change, ChangeKind::Changed);
    assert_eq!(diff.blocks[0].left.as_deref(), Some("Old value"));
    assert_eq!(diff.blocks[0].right.as_deref(), Some("New value"));
}

#[test]
fn reports_docx_run_formatting_changes() {
    let left = r#"<?xml version="1.0"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body><w:p><w:r><w:t>Hello</w:t></w:r></w:p></w:body>
</w:document>"#;
    let right = r#"<?xml version="1.0"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body><w:p><w:r><w:rPr><w:b/></w:rPr><w:t>Hello</w:t></w:r></w:p></w:body>
</w:document>"#;
    let left_bytes = build_zip(&[("word/document.xml", left)]);
    let right_bytes = build_zip(&[("word/document.xml", right)]);
    let diff = compare_docx_documents(&left_bytes, &right_bytes, 100, 100).unwrap();
    assert_eq!(diff.blocks.len(), 1, "{:?}", diff.blocks);
    assert_eq!(diff.blocks[0].change, ChangeKind::Changed);
    let style = diff.blocks[0].style.as_ref().expect("style change");
    assert_eq!(style.left, None);
    assert_eq!(style.right.as_deref(), Some("b"));
}

#[test]
fn detects_hidden_slides_in_presentation_xml() {
    let xml = r#"<?xml version="1.0"?>
<p:presentation xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main"
                xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <p:sldIdLst>
    <p:sldId id="256" r:id="rId1" show="0"/>
    <p:sldId id="257" r:id="rId2"/>
  </p:sldIdLst>
</p:presentation>"#;
    let ids = presentation_slide_ids(xml).unwrap();
    assert_eq!(ids.len(), 2);
    assert!(ids[0].1);
    assert!(!ids[1].1);
}

#[test]
fn reports_docx_paragraph_metrics() {
    let left = r#"<?xml version="1.0"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body><w:p><w:r><w:t>Same</w:t></w:r></w:p></w:body>
</w:document>"#;
    let right = r#"<?xml version="1.0"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body><w:p><w:pPr><w:spacing w:before="240" w:line="360" w:lineRule="auto"/><w:jc w:val="center"/></w:pPr><w:r><w:t>Same</w:t></w:r></w:p></w:body>
</w:document>"#;
    let left_bytes = build_zip(&[("word/document.xml", left)]);
    let right_bytes = build_zip(&[("word/document.xml", right)]);
    let diff = compare_docx_documents(&left_bytes, &right_bytes, 100, 100).unwrap();
    let style = diff.blocks[0].style.as_ref().expect("metric change");
    let right_style = style.right.as_deref().unwrap_or_default();
    assert!(right_style.contains("spacing-before:240"), "{right_style}");
    assert!(right_style.contains("align:center"), "{right_style}");
}

#[test]
fn docx_extracts_self_closing_heading_list_and_run_metadata() {
    let document = r#"<?xml version="1.0"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p><w:pPr><w:pStyle w:val="Heading2"/><w:outlineLvl w:val="1"/><w:tabs><w:tab w:val="left" w:pos="720"/></w:tabs></w:pPr><w:r><w:t>Section title</w:t></w:r></w:p>
    <w:p><w:pPr><w:pStyle w:val="Heading2"/></w:pPr><w:r><w:t>Styled heading</w:t></w:r></w:p>
    <w:p><w:pPr><w:numPr><w:ilvl w:val="1"/><w:numId w:val="7"/></w:numPr></w:pPr><w:r><w:rPr><w:rStyle w:val="Emphasis"/><w:vertAlign w:val="superscript"/><w:b/></w:rPr><w:t>List item</w:t></w:r></w:p>
    <w:p><w:pPr><w:rPr><w:b/></w:rPr></w:pPr><w:r><w:rPr><w:i/></w:rPr><w:t>Paragraph mark props</w:t></w:r></w:p>
  </w:body>
</w:document>"#;
    let bytes = build_zip(&[("word/document.xml", document)]);
    let package = Package::new(&bytes).unwrap();
    let parsed = parse_docx(&package, 100, 100).unwrap();
    assert_eq!(parsed.blocks.len(), 4, "{:?}", parsed.blocks);

    let heading = &parsed.blocks[0];
    assert_eq!(heading.kind, "heading");
    assert_eq!(heading.text, "Section title");
    let heading_style = heading.style.as_deref().expect("heading style");
    assert!(heading_style.contains("style=Heading2"), "{heading_style}");
    assert!(heading_style.contains("outline-level:1"), "{heading_style}");

    assert_eq!(parsed.blocks[1].kind, "heading");
    assert_eq!(parsed.blocks[1].style.as_deref(), Some("style=Heading2"));

    let item = &parsed.blocks[2];
    assert_eq!(item.kind, "list-item");
    let item_style = item.style.as_deref().expect("list style");
    for tag in [
        "list-level:1",
        "num-id:7",
        "run-style:Emphasis",
        "vert-align:superscript",
        "b",
    ] {
        assert!(
            item_style.split(';').any(|part| part == tag),
            "missing {tag} in {item_style}"
        );
    }

    assert_eq!(parsed.blocks[3].style.as_deref(), Some("i"));
}

#[test]
fn docx_ignores_tracked_deletions_and_property_snapshots() {
    let document = r#"<?xml version="1.0"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p>
      <w:pPr><w:pPrChange w:id="1" w:author="A"><w:pPr><w:jc w:val="center"/><w:spacing w:before="480"/></w:pPr></w:pPrChange></w:pPr>
      <w:r><w:rPr><w:b/><w:rPrChange w:id="2" w:author="A"><w:rPr><w:i/><w:sz w:val="72"/></w:rPr></w:rPrChange></w:rPr><w:t xml:space="preserve">Hello </w:t></w:r>
      <w:del w:id="3" w:author="A"><w:r><w:rPr><w:strike/></w:rPr><w:delText>removed </w:delText></w:r></w:del>
      <w:ins w:id="4" w:author="A"><w:r><w:t>world</w:t></w:r></w:ins>
    </w:p>
    <w:p>
      <w:r><w:t xml:space="preserve">Moved </w:t></w:r>
      <w:moveFrom w:id="5" w:author="A"><w:r><w:delText>old</w:delText></w:r></w:moveFrom>
      <w:moveTo w:id="6" w:author="A"><w:r><w:t>new</w:t></w:r></w:moveTo>
    </w:p>
  </w:body>
</w:document>"#;
    let bytes = build_zip(&[("word/document.xml", document)]);
    let package = Package::new(&bytes).unwrap();
    let parsed = parse_docx(&package, 100, 100).unwrap();
    assert_eq!(parsed.blocks.len(), 2, "{:?}", parsed.blocks);
    assert_eq!(parsed.blocks[0].text, "Hello world");
    assert_eq!(parsed.blocks[0].style.as_deref(), Some("b"));
    assert_eq!(parsed.blocks[1].text, "Moved new");
    assert_eq!(parsed.blocks[1].style, None);
}

#[test]
fn docx_nested_tables_and_textboxes_preserve_content() {
    let document = r#"<?xml version="1.0"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
            xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006">
  <w:body>
    <w:tbl>
      <w:tr>
        <w:tc>
          <w:p><w:r><w:t>Outer A</w:t></w:r></w:p>
          <w:tbl>
            <w:tr>
              <w:tc><w:p><w:r><w:t>Nested 1</w:t></w:r></w:p></w:tc>
              <w:tc><w:p><w:r><w:t>Nested 2</w:t></w:r></w:p></w:tc>
            </w:tr>
          </w:tbl>
          <w:p><w:r><w:t>Outer B</w:t></w:r></w:p>
        </w:tc>
        <w:tc><w:p><w:r><w:t>Right cell</w:t></w:r></w:p></w:tc>
      </w:tr>
    </w:tbl>
    <w:p>
      <w:r><w:t xml:space="preserve">Before </w:t></w:r>
      <w:r><w:drawing><w:txbxContent><w:p><w:r><w:t>Inside box</w:t></w:r></w:p></w:txbxContent></w:drawing></w:r>
      <w:r><w:t>After</w:t></w:r>
    </w:p>
    <w:p>
      <mc:AlternateContent>
        <mc:Choice Requires="wps"><w:r><w:t>Choice text</w:t></w:r></mc:Choice>
        <mc:Fallback><w:r><w:t>Fallback text</w:t></w:r></mc:Fallback>
      </mc:AlternateContent>
    </w:p>
  </w:body>
</w:document>"#;
    let bytes = build_zip(&[("word/document.xml", document)]);
    let package = Package::new(&bytes).unwrap();
    let parsed = parse_docx(&package, 100, 100).unwrap();
    assert_eq!(parsed.tables.len(), 1, "{:?}", parsed.tables);
    assert_eq!(parsed.tables[0].path, "body/tbl[1]");
    assert_eq!(
        parsed.tables[0].rows,
        vec![vec![
            "Outer A\nNested 1\nNested 2\nOuter B".to_string(),
            "Right cell".to_string()
        ]]
    );
    let paragraphs: Vec<&str> = parsed
        .blocks
        .iter()
        .filter(|block| block.kind == "paragraph")
        .map(|block| block.text.as_str())
        .collect();
    assert_eq!(
        paragraphs,
        vec!["Before \nInside box\nAfter", "Choice text"]
    );
    assert!(
        parsed
            .blocks
            .iter()
            .all(|block| !block.text.contains("Fallback text"))
    );
}

#[test]
fn docx_note_parts_use_entry_scoped_paths_and_skip_separators() {
    let document = r#"<?xml version="1.0"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body><w:p><w:r><w:t>Body</w:t></w:r></w:p></w:body>
</w:document>"#;
    let footnotes = r#"<?xml version="1.0"?>
<w:footnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:footnote w:type="separator" w:id="-1"><w:p><w:r><w:t>Separator noise</w:t></w:r></w:p></w:footnote>
  <w:footnote w:type="continuationSeparator" w:id="0"><w:p><w:r><w:t>Continuation noise</w:t></w:r></w:p></w:footnote>
  <w:footnote w:id="2"><w:p><w:r><w:t>First note</w:t></w:r></w:p><w:p><w:r><w:t>First note second</w:t></w:r></w:p></w:footnote>
  <w:footnote w:id="5"><w:p><w:r><w:t>Second note</w:t></w:r></w:p></w:footnote>
</w:footnotes>"#;
    let endnotes = r#"<?xml version="1.0"?>
<w:endnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:endnote w:id="3"><w:p><w:r><w:t>End note</w:t></w:r></w:p></w:endnote>
</w:endnotes>"#;
    let comments = r#"<?xml version="1.0"?>
<w:comments xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:comment w:id="0" w:author="A"><w:p><w:r><w:t>Comment zero</w:t></w:r></w:p></w:comment>
  <w:comment w:id="4" w:author="A"><w:p><w:r><w:t>Comment four</w:t></w:r></w:p></w:comment>
</w:comments>"#;
    let bytes = build_zip(&[
        ("word/document.xml", document),
        ("word/footnotes.xml", footnotes),
        ("word/endnotes.xml", endnotes),
        ("word/comments.xml", comments),
    ]);
    let package = Package::new(&bytes).unwrap();
    let parsed = parse_docx(&package, 100, 100).unwrap();
    let blocks: Vec<(&str, &str)> = parsed
        .blocks
        .iter()
        .map(|block| (block.path.as_str(), block.text.as_str()))
        .collect();
    assert_eq!(
        blocks,
        vec![
            ("body/p[1]", "Body"),
            ("footnote[2]/p[1]", "First note"),
            ("footnote[2]/p[2]", "First note second"),
            ("footnote[5]/p[1]", "Second note"),
            ("endnote[3]/p[1]", "End note"),
            ("comment[0]/p[1]", "Comment zero"),
            ("comment[4]/p[1]", "Comment four"),
        ]
    );
}

#[test]
fn docx_ragged_table_rows_are_padded_for_comparison() {
    let left = vec![ParsedTableRows {
        path: "body/tbl[1]".to_string(),
        rows: vec![
            vec!["Name".to_string(), "Value".to_string()],
            vec!["Merged only".to_string()],
            vec!["Other".to_string(), "same".to_string()],
        ],
    }];
    let right = vec![ParsedTableRows {
        path: "body/tbl[1]".to_string(),
        rows: vec![
            vec!["Name".to_string(), "Value".to_string()],
            vec!["Changed".to_string()],
            vec!["Other".to_string(), "same".to_string()],
        ],
    }];
    let diffs = compare_docx_tables(&left, &right, 100);
    assert_eq!(diffs.len(), 1, "{diffs:?}");
    assert!(
        !diffs[0].table.rows.is_empty(),
        "the ragged-row change was dropped: {:?}",
        diffs[0].table
    );
}

#[test]
fn reports_pptx_shape_font_metrics() {
    let slide = |size: &str| {
        format!(
            r#"<?xml version="1.0"?>
<p:sld xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"
       xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main">
  <p:cSld><p:spTree><p:sp>
    <p:nvSpPr><p:cNvPr id="1" name="Title 1"/></p:nvSpPr>
    <p:txBody><a:p><a:r><a:rPr sz="{size}" b="1"><a:latin typeface="Arial"/></a:rPr><a:t>Same</a:t></a:r></a:p></p:txBody>
  </p:sp></p:spTree></p:cSld>
</p:sld>"#
        )
    };
    let left = build_zip(&[("ppt/slides/slide1.xml", slide("1800").as_str())]);
    let right = build_zip(&[("ppt/slides/slide1.xml", slide("2400").as_str())]);
    let diff = compare_pptx_documents(&left, &right, 100, 100).unwrap();
    let shape = diff.slides[0]
        .shapes
        .iter()
        .find(|shape| shape.name == "Title 1")
        .expect("shape change");
    let font = shape.font.as_ref().expect("font change");
    assert!(font.left.as_deref().unwrap_or("").contains("sz:18.00pt"));
    assert!(font.right.as_deref().unwrap_or("").contains("sz:24.00pt"));
}

#[test]
fn reports_pptx_shape_geometry_changes() {
    let slide = |x: &str| {
        format!(
            r#"<?xml version="1.0"?>
<p:sld xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"
       xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main">
  <p:cSld><p:spTree><p:sp>
    <p:nvSpPr><p:cNvPr id="1" name="Title 1"/></p:nvSpPr>
    <p:spPr><a:xfrm><a:off x="{x}" y="0"/><a:ext cx="100" cy="100"/></a:xfrm></p:spPr>
    <p:txBody><a:p><a:r><a:t>Same text</a:t></a:r></a:p></p:txBody>
  </p:sp></p:spTree></p:cSld>
</p:sld>"#
        )
    };
    let left = build_zip(&[("ppt/slides/slide1.xml", slide("0").as_str())]);
    let right = build_zip(&[("ppt/slides/slide1.xml", slide("50").as_str())]);
    let diff = compare_pptx_documents(&left, &right, 100, 100).unwrap();
    assert_eq!(diff.slides.len(), 1, "{:?}", diff.slides);
    let shape = diff.slides[0]
        .shapes
        .iter()
        .find(|shape| shape.name == "Title 1")
        .expect("shape change");
    let geometry = shape.geometry.as_ref().expect("geometry change");
    assert_eq!(geometry.left.as_deref(), Some("pos(0,0) size(100,100)"));
    assert_eq!(geometry.right.as_deref(), Some("pos(50,0) size(100,100)"));
}

#[test]
fn extracts_pptx_slide_and_notes_text() {
    let slide = r#"<?xml version="1.0"?>
<p:sld xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main">
  <p:cSld><p:spTree><p:sp><p:txBody>
<a:p><a:r><a:t>Slide title</a:t></a:r></a:p>
  </p:txBody></p:sp></p:spTree></p:cSld>
</p:sld>"#;
    let notes = r#"<?xml version="1.0"?>
<p:notes xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">
  <p:cSld><p:spTree><p:sp><p:txBody>
<a:p><a:r><a:t>Speaker notes</a:t></a:r></a:p>
  </p:txBody></p:sp></p:spTree></p:cSld>
</p:notes>"#;
    let bytes = build_zip(&[
        ("ppt/slides/slide1.xml", slide),
        ("ppt/notesSlides/notesSlide1.xml", notes),
    ]);
    let text = extract_pptx_text(&bytes).unwrap();
    assert!(text.contains("Slide title"));
    assert!(text.contains("# Slide 1"));
    assert!(text.contains("Speaker notes"));
    assert!(text.contains("# Notes 1"));
}

#[test]
fn detects_hidden_slides_from_slide_root_show_attribute() {
    let slide = |show: &str| {
        let show = if show.is_empty() {
            String::new()
        } else {
            format!(" show=\"{show}\"")
        };
        format!(
            r#"<?xml version="1.0"?>
<p:sld xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"
       xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main"{show}>
  <p:cSld><p:spTree><p:sp>
    <p:nvSpPr><p:cNvPr id="1" name="Title 1"/></p:nvSpPr>
    <p:txBody><a:p><a:r><a:t>Same slide</a:t></a:r></a:p></p:txBody>
  </p:sp></p:spTree></p:cSld>
</p:sld>"#
        )
    };
    let left = build_zip(&[("ppt/slides/slide1.xml", slide("").as_str())]);
    let right = build_zip(&[("ppt/slides/slide1.xml", slide("0").as_str())]);
    let diff = compare_pptx_documents(&left, &right, 100, 100).unwrap();
    assert_eq!(diff.slides.len(), 1, "{:?}", diff.slides);
    let visibility = diff.slides[0]
        .visibility
        .as_ref()
        .expect("visibility change");
    assert_eq!(visibility.path, "slide[1]/hidden");
    assert_eq!(visibility.left.as_deref(), Some("false"));
    assert_eq!(visibility.right.as_deref(), Some("true"));
}

#[test]
fn applies_group_shape_transforms_to_child_geometry() {
    let slide = |group_x: &str| {
        format!(
            r#"<?xml version="1.0"?>
<p:sld xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"
       xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main">
  <p:cSld><p:spTree><p:grpSp>
    <p:nvGrpSpPr><p:cNvPr id="1" name="Group 1"/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr>
    <p:grpSpPr><a:xfrm>
      <a:off x="{group_x}" y="2000"/>
      <a:ext cx="1000" cy="1000"/>
      <a:chOff x="0" y="0"/>
      <a:chExt cx="2000" cy="2000"/>
    </a:xfrm></p:grpSpPr>
    <p:sp>
      <p:nvSpPr><p:cNvPr id="2" name="Child 1"/><p:cNvSpPr/><p:nvPr/></p:nvSpPr>
      <p:spPr><a:xfrm><a:off x="100" y="200"/><a:ext cx="300" cy="400"/></a:xfrm></p:spPr>
      <p:txBody><a:p><a:r><a:t>Child text</a:t></a:r></a:p></p:txBody>
    </p:sp>
  </p:grpSp></p:spTree></p:cSld>
</p:sld>"#
        )
    };
    let left = build_zip(&[("ppt/slides/slide1.xml", slide("1000").as_str())]);
    let right = build_zip(&[("ppt/slides/slide1.xml", slide("3000").as_str())]);
    let diff = compare_pptx_documents(&left, &right, 100, 100).unwrap();
    assert_eq!(diff.slides.len(), 1, "{:?}", diff.slides);
    let shape = diff.slides[0]
        .shapes
        .iter()
        .find(|shape| shape.name == "Child 1")
        .expect("child shape change");
    let geometry = shape.geometry.as_ref().expect("geometry change");
    assert_eq!(
        geometry.left.as_deref(),
        Some("pos(1050,2100) size(150,200)")
    );
    assert_eq!(
        geometry.right.as_deref(),
        Some("pos(3050,2100) size(150,200)")
    );
}

#[test]
fn shape_geometry_ignores_extension_list_ext_elements() {
    let slide = r#"<?xml version="1.0"?>
<p:sld xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"
       xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main"
       xmlns:a14="http://schemas.microsoft.com/office/drawing/2010/main">
  <p:cSld><p:spTree><p:sp>
    <p:nvSpPr><p:cNvPr id="1" name="Title 1"/></p:nvSpPr>
    <p:spPr>
      <a:xfrm rot="5400000"><a:off x="0" y="0"/><a:ext cx="100" cy="100"/></a:xfrm>
      <a:extLst>
        <a:ext uri="{AAA}"><a14:example/></a:ext>
        <a:ext uri="{BBB}"/>
      </a:extLst>
    </p:spPr>
    <p:txBody><a:p><a:r><a:t>Same text</a:t></a:r></a:p></p:txBody>
  </p:sp></p:spTree></p:cSld>
</p:sld>"#;
    let shapes = parse_slide_shapes(slide).unwrap();
    assert_eq!(shapes.len(), 1, "{shapes:?}");
    assert_eq!(
        shapes[0].geometry.as_deref(),
        Some("pos(0,0) size(100,100) rot(5400000)")
    );
}

#[test]
fn pptx_self_closing_run_properties_and_underline_values_are_compared() {
    let slide = |title_size: &str, underline: &str| {
        format!(
            r#"<?xml version="1.0"?>
<p:sld xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"
       xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main">
  <p:cSld><p:spTree>
    <p:sp>
      <p:nvSpPr><p:cNvPr id="1" name="Title 1"/></p:nvSpPr>
      <p:txBody><a:p><a:r><a:rPr sz="{title_size}" b="1"/><a:t>Same</a:t></a:r></a:p></p:txBody>
    </p:sp>
    <p:sp>
      <p:nvSpPr><p:cNvPr id="2" name="Body 1"/></p:nvSpPr>
      <p:txBody><a:p><a:r><a:rPr u="{underline}"/><a:t>Body</a:t></a:r></a:p></p:txBody>
    </p:sp>
    <p:sp>
      <p:nvSpPr><p:cNvPr id="3" name="Plain 1"/></p:nvSpPr>
      <p:txBody><a:p><a:r><a:rPr sz="1000"><a:latin typeface="Arial"/></a:rPr><a:t>Plain</a:t></a:r></a:p></p:txBody>
    </p:sp>
  </p:spTree></p:cSld>
</p:sld>"#
        )
    };
    let left = build_zip(&[("ppt/slides/slide1.xml", slide("1800", "none").as_str())]);
    let right = build_zip(&[("ppt/slides/slide1.xml", slide("2400", "sng").as_str())]);
    let diff = compare_pptx_documents(&left, &right, 100, 100).unwrap();
    assert_eq!(diff.slides.len(), 1, "{:?}", diff.slides);
    let changes = &diff.slides[0].shapes;
    assert_eq!(changes.len(), 2, "{changes:?}");
    let title = changes
        .iter()
        .find(|shape| shape.name == "Title 1")
        .expect("title change");
    let title_font = title.font.as_ref().expect("title font change");
    assert!(
        title_font
            .left
            .as_deref()
            .unwrap_or("")
            .contains("sz:18.00pt"),
        "{title_font:?}"
    );
    assert!(
        title_font
            .right
            .as_deref()
            .unwrap_or("")
            .contains("sz:24.00pt"),
        "{title_font:?}"
    );
    let body = changes
        .iter()
        .find(|shape| shape.name == "Body 1")
        .expect("body change");
    let body_font = body.font.as_ref().expect("body font change");
    assert_eq!(body_font.left.as_deref(), Some("no-u"));
    assert_eq!(body_font.right.as_deref(), Some("u"));
}

#[test]
fn pptx_notes_skip_boilerplate_placeholders() {
    let notes = |number: &str| {
        format!(
            r#"<?xml version="1.0"?>
<p:notes xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"
         xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main">
  <p:cSld><p:spTree>
    <p:sp>
      <p:nvSpPr><p:cNvPr id="2" name="Notes Placeholder 1"/><p:cNvSpPr/>
        <p:nvPr><p:ph type="body" idx="1"/></p:nvPr></p:nvSpPr>
      <p:txBody><a:p><a:r><a:t>Speaker notes</a:t></a:r></a:p></p:txBody>
    </p:sp>
    <p:sp>
      <p:nvSpPr><p:cNvPr id="3" name="Slide Number 2"/><p:cNvSpPr/>
        <p:nvPr><p:ph type="sldNum" idx="5"/></p:nvPr></p:nvSpPr>
      <p:txBody><a:p><a:fld id="{{1}}" type="slidenum"><a:t>{number}</a:t></a:fld></a:p></p:txBody>
    </p:sp>
    <p:sp>
      <p:nvSpPr><p:cNvPr id="4" name="Footer 3"/><p:cNvSpPr/>
        <p:nvPr><p:ph type="ftr" idx="6"/></p:nvPr></p:nvSpPr>
      <p:txBody><a:p><a:r><a:t>Footer noise</a:t></a:r></a:p></p:txBody>
    </p:sp>
  </p:spTree></p:cSld>
</p:notes>"#
        )
    };
    let slide = r#"<?xml version="1.0"?>
<p:sld xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"
       xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main">
  <p:cSld><p:spTree><p:sp>
    <p:nvSpPr><p:cNvPr id="1" name="Title 1"/></p:nvSpPr>
    <p:txBody><a:p><a:r><a:t>Same slide</a:t></a:r></a:p></p:txBody>
  </p:sp></p:spTree></p:cSld>
</p:sld>"#;
    let slide_rels = r#"<?xml version="1.0"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/notesSlide" Target="../notesSlides/notesSlide1.xml"/>
</Relationships>"#;
    let build = |number: &str| {
        let notes_xml = notes(number);
        build_zip(&[
            ("ppt/slides/slide1.xml", slide),
            ("ppt/slides/_rels/slide1.xml.rels", slide_rels),
            ("ppt/notesSlides/notesSlide1.xml", notes_xml.as_str()),
        ])
    };
    let left = build("1");
    let right = build("2");
    let diff = compare_pptx_documents(&left, &right, 100, 100).unwrap();
    assert!(diff.slides.is_empty(), "{:?}", diff.slides);
    let text = extract_pptx_text(&right).unwrap();
    assert!(text.contains("Speaker notes"), "{text}");
    assert!(!text.contains("Footer noise"), "{text}");
    assert!(!text.contains("# Notes 1\n1"), "{text}");
}

#[test]
fn pptx_relationships_resolve_from_the_slide_part_directory() {
    let deck = |image: &str, layout: &str, note: &str| {
        let presentation = r#"<?xml version="1.0"?>
<p:presentation xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main"
                xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <p:sldIdLst><p:sldId id="256" r:id="rId1"/></p:sldIdLst>
</p:presentation>"#;
        let presentation_rels = r#"<?xml version="1.0"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide" Target="decks/slide1.xml"/>
</Relationships>"#;
        let slide = r#"<?xml version="1.0"?>
<p:sld xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"
       xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main"
       xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <p:cSld><p:spTree>
    <p:sp>
      <p:nvSpPr><p:cNvPr id="1" name="Title 1"/></p:nvSpPr>
      <p:txBody><a:p><a:r><a:t>Slide</a:t></a:r></a:p></p:txBody>
    </p:sp>
    <p:pic>
      <p:nvPicPr><p:cNvPr id="2" name="Picture 1"/><p:cNvPicPr/><p:nvPr/></p:nvPicPr>
      <p:blipFill><a:blip r:embed="rId2"/></p:blipFill>
    </p:pic>
  </p:spTree></p:cSld>
</p:sld>"#;
        let slide_rels = format!(
            r#"<?xml version="1.0"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideLayout" Target="../slideLayouts/{layout}"/>
  <Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="../media/image1.png"/>
  <Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/notesSlide" Target="../notesSlides/notesSlide1.xml"/>
</Relationships>"#
        );
        let notes_xml = format!(
            r#"<?xml version="1.0"?>
<p:notes xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"
         xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main">
  <p:cSld><p:spTree><p:sp>
    <p:nvSpPr><p:cNvPr id="2" name="Notes Placeholder 1"/><p:cNvSpPr/>
      <p:nvPr><p:ph type="body" idx="1"/></p:nvPr></p:nvSpPr>
    <p:txBody><a:p><a:r><a:t>{note}</a:t></a:r></a:p></p:txBody>
  </p:sp></p:spTree></p:cSld>
</p:notes>"#
        );
        let layout_xml = r#"<?xml version="1.0"?><p:sldLayout xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main"/>"#;
        build_zip(&[
            ("ppt/presentation.xml", presentation),
            ("ppt/_rels/presentation.xml.rels", presentation_rels),
            ("ppt/decks/slide1.xml", slide),
            ("ppt/decks/_rels/slide1.xml.rels", slide_rels.as_str()),
            ("ppt/slideLayouts/slideLayout1.xml", layout_xml),
            ("ppt/slideLayouts/slideLayout2.xml", layout_xml),
            ("ppt/media/image1.png", image),
            ("ppt/notesSlides/notesSlide1.xml", notes_xml.as_str()),
        ])
    };
    let left = deck("image-old", "slideLayout1.xml", "Notes A");
    let right = deck("image-new", "slideLayout2.xml", "Notes B");
    let diff = compare_pptx_documents(&left, &right, 100, 100).unwrap();
    assert_eq!(diff.slides.len(), 1, "{:?}", diff.slides);
    let slide = &diff.slides[0];
    let layout = slide.layout.as_ref().expect("layout change");
    assert_eq!(
        layout.left.as_deref(),
        Some("ppt/slideLayouts/slideLayout1.xml")
    );
    assert_eq!(
        layout.right.as_deref(),
        Some("ppt/slideLayouts/slideLayout2.xml")
    );
    assert!(slide.notes.is_some(), "{:?}", slide.notes);
    let picture = slide
        .shapes
        .iter()
        .find(|shape| shape.name == "Picture 1")
        .expect("picture change");
    let media = picture.media.as_ref().expect("media change");
    assert_eq!(media.path, "ppt/media/image1.png");
    assert!(media.left_sha256.is_some(), "{media:?}");
    assert!(media.right_sha256.is_some(), "{media:?}");
    assert_ne!(media.left_sha256, media.right_sha256);
}

#[test]
fn pptx_table_self_closing_line_break_stays_in_cell() {
    let slide = r#"<?xml version="1.0"?>
<p:sld xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"
       xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main">
  <p:cSld><p:spTree><p:graphicFrame>
    <p:nvGraphicFramePr><p:cNvPr id="1" name="Table 1"/></p:nvGraphicFramePr>
    <p:xfrm><a:off x="0" y="0"/><a:ext cx="100" cy="100"/></p:xfrm>
    <a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/table">
      <a:tbl><a:tr>
        <a:tc><a:txBody><a:p>
          <a:r><a:t>Line1</a:t></a:r><a:br/><a:r><a:t>Line2</a:t></a:r>
        </a:p></a:txBody></a:tc>
        <a:tc><a:txBody><a:p><a:r><a:t>Right</a:t></a:r></a:p></a:txBody></a:tc>
      </a:tr></a:tbl>
    </a:graphicData></a:graphic>
  </p:graphicFrame></p:spTree></p:cSld>
</p:sld>"#;
    let shapes = parse_slide_shapes(slide).unwrap();
    assert_eq!(shapes.len(), 1, "{shapes:?}");
    assert_eq!(shapes[0].kind, "table");
    assert!(shapes[0].text.is_empty(), "{:?}", shapes[0].text);
    let rows = shapes[0].table.as_ref().expect("table rows");
    assert_eq!(
        rows,
        &vec![vec!["Line1\nLine2".to_string(), "Right".to_string()]]
    );
}

#[test]
fn oversized_pptx_media_marks_the_presentation_incomplete() {
    let slide = r#"<?xml version="1.0"?>
<p:sld xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"
       xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main"
       xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <p:cSld><p:spTree><p:pic>
    <p:nvPicPr><p:cNvPr id="2" name="Picture 1"/><p:cNvPicPr/><p:nvPr/></p:nvPicPr>
    <p:blipFill><a:blip r:embed="rId1"/></p:blipFill>
  </p:pic></p:spTree></p:cSld>
</p:sld>"#;
    let slide_rels = r#"<?xml version="1.0"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="../media/big.bin"/>
</Relationships>"#;
    let media = "x".repeat(4096);
    let deck = build_zip(&[
        ("ppt/slides/slide1.xml", slide),
        ("ppt/slides/_rels/slide1.xml.rels", slide_rels),
        ("ppt/media/big.bin", media.as_str()),
    ]);
    let diff = compare_pptx_documents_with_budget(
        &deck,
        &deck,
        100,
        100,
        Arc::new(ResourceBudget::new(1024 * 1024)),
        1024,
    )
    .unwrap();
    assert!(diff.input_truncated, "{diff:?}");
}
