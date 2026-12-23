//! Unit tests for this module, compiled as its child through `#[path]`.
use super::*;
use std::io::Write;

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
fn decodes_quoted_printable_crlf_soft_breaks() {
    assert_eq!(decode_quoted_printable("Hello =\r\nworld"), b"Hello world");
    assert_eq!(decode_quoted_printable("Hello =\nworld"), b"Hello world");
    assert_eq!(decode_quoted_printable("Hello = \r\nworld"), b"Hello world");
}

#[test]
fn parses_basic_rtf() {
    let value = parse_rtf(br"{\rtf1\ansi Hello \b world\b0!\par Second paragraph.}").unwrap();
    assert_eq!(value["paragraphs"][0], "Hello world!");
    assert_eq!(value["paragraphs"][1], "Second paragraph.");
}

#[test]
fn decodes_rtf_unicode_fallbacks_and_surrogates() {
    let value =
        parse_rtf(br"{\rtf1\ansi\uc2\u233\'e9\'e9 ok\par\uc0\u8212!\par\uc1\u-10179?\u-8704?\par}")
            .unwrap();
    assert_eq!(value["paragraphs"][0], "é ok");
    assert_eq!(value["paragraphs"][1], "—!");
    assert_eq!(value["paragraphs"][2], "😀");
}

#[test]
fn decodes_rtf_codepage_specials_tables_and_destinations() {
    let cyrillic = parse_rtf(br"{\rtf1\ansi\ansicpg1251 \'cf\'f0\'e8\'e2\'e5\'f2}").unwrap();
    assert_eq!(cyrillic["paragraphs"][0], "Привет");

    let value = parse_rtf(
        b"{\\rtf1\\ansi {\\*\\generator Test;} \\lquote Hi\\rquote\\par A\\cell B\\row C\\emdash D\\par\nline\r\nwrapped}",
    )
    .unwrap();
    assert_eq!(value["paragraphs"][0], "‘Hi’");
    assert_eq!(value["paragraphs"][1], "A\tB");
    assert_eq!(value["paragraphs"][2], "C—D");
    assert_eq!(value["paragraphs"][3], "linewrapped");
}

#[test]
fn rejects_excessive_rtf_group_nesting() {
    let input = b"{".repeat(MAX_RTF_GROUP_DEPTH + 1);
    let error = parse_rtf(&input).unwrap_err();
    assert!(error.contains("nesting exceeds"), "{error}");
}

#[test]
fn rejects_excessive_mime_parts() {
    let mut message =
        String::from("MIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=b\r\n\r\n");
    for _ in 0..MAX_MIME_PARTS {
        message.push_str("--b\r\nContent-Type: text/plain\r\n\r\nx\r\n");
    }
    message.push_str("--b--\r\n");
    let error = parse_eml(message.as_bytes()).unwrap_err();
    assert!(error.contains("part count"), "{error}");
}

#[test]
fn parses_basic_eml() {
    let message = "From: a@example.com\r\nTo: b@example.com\r\nSubject: Test\r\nMIME-Version: 1.0\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nHello\r\n";
    let value = parse_eml(message.as_bytes()).unwrap();
    assert_eq!(value["headers"]["subject"], "Test");
    assert_eq!(value["text"], "Hello");
}

#[test]
fn decodes_eml_encoded_headers_and_rfc2231_filenames() {
    let message = concat!(
        "From: =?UTF-8?B?QWxpY2U=?= <alice@example.com>\r\n",
        "Subject: =?UTF-8?Q?Caf=C3=A9?=\r\n",
        " =?UTF-8?B?IHJlcG9ydA==?=\r\n",
        "MIME-Version: 1.0\r\n",
        "Content-Type: multipart/mixed; boundary=\"b1\"\r\n",
        "\r\n",
        "--b1\r\n",
        "Content-Type: text/plain; charset=utf-8\r\n",
        "Content-Transfer-Encoding: 8bit\r\n",
        "\r\n",
        "Hello =?not-a-word?= body\r\n",
        "--b1\r\n",
        "Content-Type: application/octet-stream\r\n",
        "Content-Transfer-Encoding: base64\r\n",
        "Content-Disposition: attachment;\r\n",
        " filename*=UTF-8''report%20%E2%9C%93.txt\r\n",
        "Content-ID: <x>\r\n",
        "\r\n",
        "SGVsbG8=\r\n",
        "--b1--\r\n",
    );
    let value = parse_eml(message.as_bytes()).unwrap();
    assert_eq!(value["headers"]["from"], "Alice <alice@example.com>");
    assert_eq!(value["headers"]["subject"], "Café report");
    assert_eq!(value["text"], "Hello =?not-a-word?= body");
    assert_eq!(value["attachments"][0]["filename"], "report ✓.txt");
    assert_eq!(value["attachments"][0]["size"], 5);
    assert_eq!(
        value["attachments"][0]["sha256"],
        hex(&Sha256::digest(b"Hello"))
    );
}

#[test]
fn preserves_raw_eml_bytes_and_classifies_text_attachments() {
    let mut message = b"From: a@example.com\r\nSubject: Raw\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=\"raw\"\r\n\r\n--raw\r\nContent-Type: text/plain; charset=iso-8859-1\r\nContent-Transfer-Encoding: 8bit\r\n\r\nCaf".to_vec();
    message.push(0xE9);
    message.extend_from_slice(b" --raw inline\r\n");
    message.extend_from_slice(
        b"--raw\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Disposition: attachment; filename=\"note.txt\"\r\nContent-Transfer-Encoding: base64\r\n\r\nbm90ZSBib2R5\r\n--raw\r\nContent-Type: application/octet-stream\r\nContent-Transfer-Encoding: 8bit\r\nContent-Disposition: attachment; filename=\"raw.bin\"\r\n\r\n",
    );
    let raw_attachment = [0x00, 0xFF, 0x80, b'A'];
    message.extend_from_slice(&raw_attachment);
    message.extend_from_slice(b"\r\n--raw--\r\n");

    let value = parse_eml(&message).unwrap();
    assert_eq!(value["text"], "Café --raw inline");
    let attachments = value["attachments"].as_array().unwrap();
    assert_eq!(attachments.len(), 2);
    assert_eq!(attachments[0]["filename"], "note.txt");
    assert_eq!(attachments[0]["content_type"], "text/plain");
    assert_eq!(attachments[0]["size"], 9);
    assert_eq!(attachments[1]["filename"], "raw.bin");
    assert_eq!(
        attachments[1]["sha256"],
        hex(&Sha256::digest(raw_attachment))
    );
}

#[test]
fn parses_odf_text_entities_spaces_and_skips_hidden_content() {
    let content = r#"<?xml version="1.0" encoding="UTF-8"?>
<office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0" xmlns:dc="http://purl.org/dc/elements/1.1/">
<office:body><office:text>
<text:tracked-changes><text:changed-region><text:deletion><text:p>Deleted</text:p></text:deletion></text:changed-region></text:tracked-changes>
<text:p>Hello<text:s text:c="2"/>world<text:tab/>tab<text:line-break/>line &amp; more<office:annotation><dc:creator>Bob</dc:creator><text:p>Hidden comment</text:p></office:annotation></text:p>
<text:h text:style-name="Heading_20_1">Title</text:h>
</office:text></office:body></office:document-content>"#;
    let meta = r#"<?xml version="1.0"?>
<office:document-meta xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:meta="urn:oasis:names:tc:opendocument:xmlns:meta:1.0">
<office:meta><dc:title>
  Old &amp; New
</dc:title><dc:creator>A &lt; B</dc:creator></office:meta>
</office:document-meta>"#;
    let bytes = build_zip(&[
        ("mimetype", "application/vnd.oasis.opendocument.text"),
        ("content.xml", content),
        ("meta.xml", meta),
    ]);
    let value = parse_odt(&bytes).unwrap();
    assert_eq!(value["format"], "odt");
    assert_eq!(value["metadata"]["title"], "Old & New");
    assert_eq!(value["metadata"]["creator"], "A < B");
    assert_eq!(value["paragraphs"].as_u64(), Some(2));
    assert_eq!(value["text"], "Hello  world\ttab\nline & more\nTitle");
    assert_eq!(extract_odt_text(&bytes).unwrap(), value["text"]);
}

#[test]
fn parses_odp_slides_and_spaces() {
    let content = r#"<?xml version="1.0" encoding="UTF-8"?>
<office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:draw="urn:oasis:names:tc:opendocument:xmlns:drawing:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0">
<office:body><office:presentation>
<draw:page draw:name="Slide 1"><draw:frame><draw:text-box><text:p>Slide<text:s/>one</text:p></draw:text-box></draw:frame></draw:page>
<draw:page draw:name="Slide 2"><draw:frame><draw:text-box><text:p>Second</text:p></draw:text-box></draw:frame></draw:page>
</office:presentation></office:body></office:document-content>"#;
    let bytes = build_zip(&[
        (
            "mimetype",
            "application/vnd.oasis.opendocument.presentation",
        ),
        ("content.xml", content),
    ]);
    let value = parse_odp(&bytes).unwrap();
    assert_eq!(value["format"], "odp");
    assert_eq!(value["slides"].as_u64(), Some(2));
    assert_eq!(value["text"], "Slide one\nSecond");
}

#[test]
fn parses_epub_body_text_paths_and_metadata() {
    let container = r#"<?xml version="1.0"?><container xmlns="urn:oasis:names:tc:opendocument:xmlns:container" version="1.0"><rootfiles><rootfile full-path="./OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#;
    let opf = r#"<?xml version="1.0" encoding="UTF-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="3.0" unique-identifier="id"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>
  Old &amp; New
</dc:title><dc:language>en</dc:language><dc:identifier id="id">urn:uuid:old</dc:identifier></metadata><manifest><item id="c1" href="chapter%201.xhtml" media-type="application/xhtml+xml"/></manifest><spine><itemref idref="c1"/></spine></package>"#;
    let chapter = r#"<?xml version="1.0" encoding="UTF-8"?><html xmlns="http://www.w3.org/1999/xhtml"><head><title>Hidden Head</title><style>p{color:red}</style></head><body><h1>Chapter &amp; One</h1><p>Hel<b>lo</b> <span>world</span><script>alert(1)</script></p><p>Second<br/>line</p></body></html>"#;
    let bytes = build_zip(&[
        ("mimetype", "application/epub+zip"),
        ("META-INF/container.xml", container),
        ("OEBPS/content.opf", opf),
        ("OEBPS/chapter 1.xhtml", chapter),
    ]);
    let value = parse_epub(&bytes).unwrap();
    assert_eq!(value["rootfile"], "OEBPS/content.opf");
    assert_eq!(value["metadata"]["title"], "Old & New");
    assert_eq!(value["chapters"][0]["href"], "OEBPS/chapter 1.xhtml");
    assert_eq!(
        value["chapters"][0]["text"],
        "Chapter & One\nHello world\nSecond\nline"
    );
}

#[test]
fn reports_epub_encrypted_chapters() {
    let container = r#"<?xml version="1.0"?><container xmlns="urn:oasis:names:tc:opendocument:xmlns:container" version="1.0"><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#;
    let opf = r#"<?xml version="1.0"?><package xmlns="http://www.idpf.org/2007/opf" version="3.0"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>Locked</dc:title></metadata><manifest><item id="c1" href="chapter1.xhtml" media-type="application/xhtml+xml"/></manifest><spine><itemref idref="c1"/></spine></package>"#;
    let encryption = r#"<?xml version="1.0"?><encryption xmlns="urn:oasis:names:tc:opendocument:xmlns:container" xmlns:enc="http://www.w3.org/2001/04/xmlenc#"><enc:EncryptedData><enc:EncryptionMethod Algorithm="http://www.w3.org/2001/04/xmlenc#aes128-cbc"/><enc:CipherData><enc:CipherReference URI="OEBPS/chapter1.xhtml"/></enc:CipherData></enc:EncryptedData></encryption>"#;
    let bytes = build_zip(&[
        ("mimetype", "application/epub+zip"),
        ("META-INF/container.xml", container),
        ("META-INF/encryption.xml", encryption),
        ("OEBPS/content.opf", opf),
        ("OEBPS/chapter1.xhtml", "not readable plain text"),
    ]);
    let value = parse_epub(&bytes).unwrap();
    assert_eq!(
        value["encryption"]["OEBPS/chapter1.xhtml"],
        "http://www.w3.org/2001/04/xmlenc#aes128-cbc"
    );
    assert_eq!(value["chapters"][0]["encrypted"], true);
    assert_eq!(
        value["chapters"][0]["algorithm"],
        "http://www.w3.org/2001/04/xmlenc#aes128-cbc"
    );
    assert_eq!(value["chapters"][0]["text"], "");
}

#[test]
fn rejects_invalid_zip_documents() {
    assert!(parse_odt(b"not a zip").is_err());
    assert!(parse_epub(b"not a zip").is_err());
}

#[test]
fn extracts_epub_blocks_with_shared_paths_and_caps() {
    let container = r#"<?xml version="1.0"?><container xmlns="urn:oasis:names:tc:opendocument:xmlns:container" version="1.0"><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#;
    let opf = r#"<?xml version="1.0"?><package xmlns="http://www.idpf.org/2007/opf" version="3.0"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>Block Book</dc:title><dc:creator>Alice</dc:creator></metadata><manifest><item id="c1" href="chapter1.xhtml" media-type="application/xhtml+xml"/><item id="c2" href="chapter2.xhtml" media-type="application/xhtml+xml"/></manifest><spine><itemref idref="c1"/><itemref idref="c2"/></spine></package>"#;
    let chapter = r#"<?xml version="1.0"?><html xmlns="http://www.w3.org/1999/xhtml"><head><title>Hidden</title><style>p{color:red}</style></head><body><h1>Chapter &amp; One</h1><p>Hello <b>world</b><br/>Second line</p><script>alert(1)</script><ul><li>Item one</li></ul></body></html>"#;
    let bytes = build_zip(&[
        ("mimetype", "application/epub+zip"),
        ("META-INF/container.xml", container),
        ("OEBPS/content.opf", opf),
        ("OEBPS/chapter1.xhtml", chapter),
    ]);
    let parsed = extract_epub_blocks(&bytes, 100).unwrap();
    assert_eq!(
        parsed.metadata.get("title").map(String::as_str),
        Some("Block Book")
    );
    let blocks: Vec<(&str, &str, &str)> = parsed
        .blocks
        .iter()
        .map(|block| {
            (
                block.path.as_str(),
                block.kind.as_str(),
                block.text.as_str(),
            )
        })
        .collect();
    assert_eq!(
        blocks,
        vec![
            ("chapter[1]/p[1]", "heading", "Chapter & One"),
            ("chapter[1]/p[2]", "paragraph", "Hello world\nSecond line"),
            ("chapter[1]/p[3]", "list-item", "Item one"),
        ]
    );

    let capped = extract_epub_blocks(&bytes, 1).unwrap();
    assert!(capped.truncated);
    assert_eq!(capped.blocks.len(), 1);
    assert_eq!(capped.blocks[0].text, "Chapter & One");
}

#[test]
fn rejects_malformed_epub_blocks() {
    assert!(extract_epub_blocks(b"not a zip", 10).is_err());
    let bytes = build_zip(&[("META-INF/container.xml", "<container><rootfiles>")]);
    assert!(extract_epub_blocks(&bytes, 10).is_err());
}
