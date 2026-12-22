//! Unit tests for the Word 97-2003 `.doc` extractor.
use super::*;
use crate::diff::cfb::tests::build_cfb;

fn utf16(value: &str) -> Vec<u8> {
    value
        .encode_utf16()
        .flat_map(|unit| unit.to_le_bytes())
        .collect()
}

fn lpstr_value(value: &str) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&0x001Eu32.to_le_bytes());
    out.extend_from_slice(&((value.len() + 1) as u32).to_le_bytes());
    out.extend_from_slice(value.as_bytes());
    out.push(0);
    out
}

fn i4_value(value: i32) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&0x0003u32.to_le_bytes());
    out.extend_from_slice(&value.to_le_bytes());
    out
}

fn filetime_value(value: u64) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&0x0040u32.to_le_bytes());
    out.extend_from_slice(&value.to_le_bytes());
    out
}

pub(crate) fn build_summary_information(title: &str, author: &str) -> Vec<u8> {
    let properties = vec![
        (2u32, lpstr_value(title)),
        (4u32, lpstr_value(author)),
        (12u32, filetime_value(116_444_736_000_000_000)),
        (14u32, i4_value(3)),
    ];
    let values_start = 8 + properties.len() * 8;
    let mut section = Vec::new();
    section.extend_from_slice(&0u32.to_le_bytes());
    section.extend_from_slice(&(properties.len() as u32).to_le_bytes());
    let mut offset = values_start;
    for (id, value) in &properties {
        section.extend_from_slice(&id.to_le_bytes());
        section.extend_from_slice(&(offset as u32).to_le_bytes());
        offset += value.len();
    }
    for (_, value) in &properties {
        section.extend_from_slice(value);
    }
    let section_size = section.len() as u32;
    section[0..4].copy_from_slice(&section_size.to_le_bytes());

    let mut header = vec![0u8; 48];
    header[0..2].copy_from_slice(&0xFFFEu16.to_le_bytes());
    header[2..4].copy_from_slice(&0u16.to_le_bytes());
    header[4..8].copy_from_slice(&0x00020006u32.to_le_bytes());
    header[24..28].copy_from_slice(&1u32.to_le_bytes());
    let fmtid: [u8; 16] = [
        0xE0, 0x85, 0x9F, 0xF2, 0xF9, 0x4F, 0x68, 0x10, 0xAB, 0x91, 0x08, 0x00, 0x2B, 0x27, 0xB3,
        0xD9,
    ];
    header[28..44].copy_from_slice(&fmtid);
    header[44..48].copy_from_slice(&48u32.to_le_bytes());
    header.extend_from_slice(&section);
    header
}

fn build_clx() -> Vec<u8> {
    let mut clx = Vec::new();
    // Prc entry that must be skipped before the Pcdt.
    clx.push(0x01);
    clx.extend_from_slice(&2u16.to_le_bytes());
    clx.extend_from_slice(&[0xAA, 0xBB]);
    clx.push(0x02);
    let piece_count = 2u32;
    let plc_len = 4 * (piece_count + 1) + 8 * piece_count;
    clx.extend_from_slice(&plc_len.to_le_bytes());
    for cp in [0u32, 6, 11] {
        clx.extend_from_slice(&cp.to_le_bytes());
    }
    // Piece 1: compressed text at WordDocument offset 0x200.
    let fc1 = (0x200u32 * 2) | 0x4000_0000;
    clx.extend_from_slice(&[0, 0]);
    clx.extend_from_slice(&fc1.to_le_bytes());
    clx.extend_from_slice(&[0, 0]);
    // Piece 2: UTF-16LE text at WordDocument offset 0x210.
    let fc2 = 0x210u32;
    clx.extend_from_slice(&[0, 0]);
    clx.extend_from_slice(&fc2.to_le_bytes());
    clx.extend_from_slice(&[0, 0]);
    clx
}

fn build_word_document(use_1_table: bool, clx_len: u32) -> Vec<u8> {
    let mut word = vec![0u8; 0x200];
    word[0..2].copy_from_slice(&FIB_IDENT.to_le_bytes());
    word[2..4].copy_from_slice(&0x00C1u16.to_le_bytes());
    let flags: u16 = if use_1_table { 0x0200 } else { 0x0000 };
    word[0x0A..0x0C].copy_from_slice(&flags.to_le_bytes());
    word[0x4C..0x50].copy_from_slice(&11u32.to_le_bytes());
    word[0x98..0x9A].copy_from_slice(&93u16.to_le_bytes());
    let clx_offset = FIB_FC_LCB_OFFSET + FIB_CLX_PAIR_INDEX * 8;
    word[clx_offset..clx_offset + 4].copy_from_slice(&0u32.to_le_bytes());
    word[clx_offset + 4..clx_offset + 8].copy_from_slice(&clx_len.to_le_bytes());
    word.extend_from_slice(b"Hello "); // offset 0x200
    word.resize(0x210, 0);
    word.extend_from_slice(&utf16("World")); // offset 0x210
    word
}

fn build_doc_fixture(
    use_1_table: bool,
    table: &[u8],
    summary: Option<&[u8]>,
    word_override: Option<&[u8]>,
) -> Vec<u8> {
    let clx_len = table.len() as u32;
    let word = word_override
        .map(|bytes| bytes.to_vec())
        .unwrap_or_else(|| build_word_document(use_1_table, clx_len));
    let table_name = if use_1_table { "1Table" } else { "0Table" };
    let mut streams: Vec<(&str, &[u8])> =
        vec![("WordDocument", word.as_slice()), (table_name, table)];
    if let Some(summary) = summary {
        streams.push(("SummaryInformation", summary));
    }
    build_cfb(&streams)
}

#[test]
fn parses_piece_table_text_and_summary_metadata() {
    let clx = build_clx();
    let summary = build_summary_information("Doc Title", "Doc Author");
    let bytes = build_doc_fixture(true, &clx, Some(&summary), None);
    let value = parse_legacy_doc(&bytes).expect("doc should parse");
    assert_eq!(value["format"], "doc");
    assert_eq!(value["n_fib"], 0x00C1);
    assert_eq!(value["f_complex"], false);
    assert_eq!(value["encrypted"], false);
    assert_eq!(value["table_stream"], "1Table");
    assert_eq!(value["ccp_text"], 11);
    assert_eq!(value["piece_count"], 2);
    assert_eq!(value["pieces_truncated"], false);
    assert_eq!(value["text"], "Hello World");
    assert_eq!(value["text_chars"], 11);
    assert_eq!(value["text_truncated"], false);
    let pieces = value["pieces"].as_array().expect("pieces");
    assert_eq!(pieces.len(), 2);
    assert_eq!(pieces[0]["compressed"], true);
    assert_eq!(pieces[0]["cp_start"], 0);
    assert_eq!(pieces[0]["cp_end"], 6);
    assert_eq!(pieces[1]["compressed"], false);
    assert_eq!(pieces[1]["cp_start"], 6);
    assert_eq!(pieces[1]["cp_end"], 11);
    let metadata = &value["metadata"];
    assert_eq!(metadata["title"], "Doc Title");
    assert_eq!(metadata["author"], "Doc Author");
    assert_eq!(metadata["page_count"], 3);
    assert_eq!(metadata["create_time"], "1970-01-01T00:00:00Z");
}

#[test]
fn parses_zero_table_stream_and_truncates_bounded_text() {
    let clx = build_clx();
    let bytes = build_doc_fixture(false, &clx, None, None);
    let value = parse_legacy_doc(&bytes).expect("doc with 0Table should parse");
    assert_eq!(value["table_stream"], "0Table");
    assert_eq!(value["text"], "Hello World");

    let mut clx = Vec::new();
    clx.push(0x02);
    let chars = (MAX_DOC_TEXT_CHARS + 100) as u32;
    let plc_len = 4u32 * 2 + 8;
    clx.extend_from_slice(&plc_len.to_le_bytes());
    clx.extend_from_slice(&0u32.to_le_bytes());
    clx.extend_from_slice(&chars.to_le_bytes());
    let fc = (0x200u32 * 2) | 0x4000_0000;
    clx.extend_from_slice(&[0, 0]);
    clx.extend_from_slice(&fc.to_le_bytes());
    clx.extend_from_slice(&[0, 0]);

    let mut word = vec![0u8; 0x200];
    word[0..2].copy_from_slice(&FIB_IDENT.to_le_bytes());
    word[2..4].copy_from_slice(&0x00C1u16.to_le_bytes());
    word[0x0A..0x0C].copy_from_slice(&0x0200u16.to_le_bytes());
    word[0x4C..0x50].copy_from_slice(&chars.to_le_bytes());
    word[0x98..0x9A].copy_from_slice(&93u16.to_le_bytes());
    let clx_offset = FIB_FC_LCB_OFFSET + FIB_CLX_PAIR_INDEX * 8;
    word[clx_offset..clx_offset + 4].copy_from_slice(&0u32.to_le_bytes());
    word[clx_offset + 4..clx_offset + 8].copy_from_slice(&(clx.len() as u32).to_le_bytes());
    word.extend(std::iter::repeat_n(b'A', chars as usize));
    let bytes = build_cfb(&[
        ("WordDocument", word.as_slice()),
        ("1Table", clx.as_slice()),
    ]);
    let value = parse_legacy_doc(&bytes).expect("large piece should parse");
    assert_eq!(value["text_chars"], MAX_DOC_TEXT_CHARS);
    assert_eq!(value["text_truncated"], true);
    assert_eq!(
        value["text"].as_str().map(|text| text.chars().count()),
        Some(MAX_DOC_TEXT_CHARS)
    );
}

#[test]
fn malformed_doc_inputs_return_errors() {
    assert!(parse_legacy_doc(b"not a CFB").is_err());
    let clx = build_clx();
    let missing_word = build_cfb(&[("1Table", clx.as_slice())]);
    assert!(parse_legacy_doc(&missing_word).is_err());
    let bad_ident = build_doc_fixture(true, &clx, None, Some(&vec![0u8; 0x200]));
    assert!(parse_legacy_doc(&bad_ident).is_err());
    let malformed_clx = build_doc_fixture(true, b"\x02\xFF\xFF\xFF\xFF", None, None);
    assert!(parse_legacy_doc(&malformed_clx).is_err());
    let missing_table = build_cfb(&[(
        "WordDocument",
        build_word_document(true, clx.len() as u32).as_slice(),
    )]);
    assert!(parse_legacy_doc(&missing_table).is_err());
}
