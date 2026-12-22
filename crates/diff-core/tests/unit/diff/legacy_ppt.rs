//! Unit tests for the PowerPoint 97-2003 `.ppt` extractor.
use super::*;
use crate::diff::cfb::tests::build_cfb;
use crate::diff::legacy_doc::tests::build_summary_information;

fn utf16(value: &str) -> Vec<u8> {
    value
        .encode_utf16()
        .flat_map(|unit| unit.to_le_bytes())
        .collect()
}

fn ppt_record(rec_type: u16, instance: u16, container: bool, payload: &[u8]) -> Vec<u8> {
    let ver: u16 = if container { 0x0F } else { 0x00 };
    let ver_instance = ((instance & 0x0FFF) << 4) | ver;
    let mut out = Vec::with_capacity(8 + payload.len());
    out.extend_from_slice(&ver_instance.to_le_bytes());
    out.extend_from_slice(&rec_type.to_le_bytes());
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(payload);
    out
}

fn slide_persist(persist_id_ref: u32, slide_id: u32, number_texts: u32) -> Vec<u8> {
    let mut payload = Vec::new();
    payload.extend_from_slice(&persist_id_ref.to_le_bytes());
    payload.extend_from_slice(&0u32.to_le_bytes());
    payload.extend_from_slice(&number_texts.to_le_bytes());
    payload.extend_from_slice(&slide_id.to_le_bytes());
    payload.extend_from_slice(&0u32.to_le_bytes());
    ppt_record(REC_SLIDE_PERSIST_ATOM, 0, false, &payload)
}

fn build_ppt_document() -> Vec<u8> {
    let mut slide_list = Vec::new();
    slide_list.extend(slide_persist(1, 256, 1));
    slide_list.extend(ppt_record(
        REC_TEXT_HEADER_ATOM,
        0,
        false,
        &1u32.to_le_bytes(),
    ));
    slide_list.extend(ppt_record(
        REC_TEXT_CHARS_ATOM,
        0,
        false,
        &utf16("Hello slide"),
    ));
    slide_list.extend(slide_persist(2, 257, 1));
    slide_list.extend(ppt_record(REC_TEXT_BYTES_ATOM, 0, false, b"Second slide"));
    let slide_list_record = ppt_record(REC_SLIDE_LIST_WITH_TEXT, 1, true, &slide_list);
    let mut document_payload = slide_list_record;
    document_payload.extend(ppt_record(REC_CSTRING, 0, false, b"ignored\0"));
    ppt_record(REC_DOCUMENT, 0, true, &document_payload)
}

fn build_current_user() -> Vec<u8> {
    let name = utf16("Alice");
    let mut payload = Vec::new();
    payload.extend_from_slice(&0x14u32.to_le_bytes());
    payload.extend_from_slice(&0xE391_C05Fu32.to_le_bytes());
    payload.extend_from_slice(&0x100u32.to_le_bytes());
    payload.extend_from_slice(&(name.len() as u16).to_le_bytes());
    payload.extend_from_slice(&14u32.to_le_bytes());
    payload.push(0);
    payload.push(3);
    payload.extend_from_slice(&0u16.to_le_bytes());
    payload.extend_from_slice(&name);
    ppt_record(REC_CURRENT_USER_ATOM, 0, false, &payload)
}

#[test]
fn parses_slides_text_atoms_current_user_and_metadata() {
    let document = build_ppt_document();
    let current_user = build_current_user();
    let summary = build_summary_information("Deck Title", "Deck Author");
    let bytes = build_cfb(&[
        ("PowerPoint Document", document.as_slice()),
        ("Current User", current_user.as_slice()),
        ("SummaryInformation", summary.as_slice()),
    ]);
    let value = parse_legacy_ppt(&bytes).expect("ppt should parse");
    assert_eq!(value["format"], "ppt");
    assert_eq!(value["record_count"], 8);
    assert_eq!(value["container_count"], 2);
    assert_eq!(value["malformed"], false);
    assert_eq!(value["truncated"], false);
    assert_eq!(value["text"], "Hello slide\nSecond slide");
    assert_eq!(value["text_chars"], "Hello slide\nSecond slide".len());
    assert_eq!(value["text_atom_count"], 2);
    assert_eq!(value["text_atoms"][0]["type"], "TextCharsAtom");
    assert_eq!(value["text_atoms"][0]["slide"], 0);
    assert_eq!(value["text_atoms"][1]["type"], "TextBytesAtom");
    assert_eq!(value["text_atoms"][1]["slide"], 1);
    assert_eq!(value["slides"].as_array().map(Vec::len), Some(2));
    assert_eq!(value["slides"][0]["persist_id_ref"], 1);
    assert_eq!(value["slides"][0]["slide_id"], 256);
    assert_eq!(value["slides"][0]["text"], "Hello slide");
    assert_eq!(value["slides"][1]["persist_id_ref"], 2);
    assert_eq!(value["slides"][1]["slide_id"], 257);
    assert_eq!(value["slides"][1]["text"], "Second slide");
    assert_eq!(value["slides"][1]["text_atoms"], 1);
    assert_eq!(value["record_types"]["Document"], 1);
    assert_eq!(value["record_types"]["SlideListWithText"], 1);
    assert_eq!(value["record_types"]["TextCharsAtom"], 1);
    assert_eq!(value["record_types"]["TextBytesAtom"], 1);
    assert_eq!(value["record_types"]["CString"], 1);
    assert_eq!(value["current_user"]["offset_to_current_edit"], 256);
    assert_eq!(value["current_user"]["user_name"], "Alice");
    assert_eq!(value["current_user"]["header_token"], 0xE391_C05Fu32);
    assert_eq!(value["current_user"]["header_token_hex"], "0xE391C05F");
    assert_eq!(value["current_user"]["doc_file_version"], 14);
    assert_eq!(value["current_user"]["major_version"], 3);
    assert_eq!(value["metadata"]["title"], "Deck Title");
    assert_eq!(value["metadata"]["author"], "Deck Author");
}

#[test]
fn reports_malformed_records_and_depth_caps_without_panicking() {
    let mut malformed = Vec::new();
    malformed.extend_from_slice(&0u16.to_le_bytes());
    malformed.extend_from_slice(&REC_TEXT_CHARS_ATOM.to_le_bytes());
    malformed.extend_from_slice(&100u32.to_le_bytes());
    malformed.push(b'x');
    let bytes = build_cfb(&[("PowerPoint Document", malformed.as_slice())]);
    let value = parse_legacy_ppt(&bytes).expect("malformed tail is reported");
    assert_eq!(value["malformed"], true);
    assert_eq!(value["truncated"], true);
    assert_eq!(value["text"], "");

    let mut nested = ppt_record(REC_TEXT_CHARS_ATOM, 0, false, &utf16("deep"));
    for _ in 0..70 {
        nested = ppt_record(REC_DOCUMENT, 0, true, &nested);
    }
    let bytes = build_cfb(&[("PowerPoint Document", nested.as_slice())]);
    let value = parse_legacy_ppt(&bytes).expect("deep nesting is capped");
    assert_eq!(value["depth_truncated"], true);
    assert_eq!(value["truncated"], true);
    assert_eq!(value["text"], "");
}

#[test]
fn malformed_ppt_inputs_return_errors() {
    assert!(parse_legacy_ppt(b"not a CFB").is_err());
    let missing = build_cfb(&[("Current User", &[0u8; 32])]);
    assert!(parse_legacy_ppt(&missing).is_err());
    let bytes = build_cfb(&[("PowerPoint Document", &build_ppt_document())]);
    assert!(parse_legacy_ppt(&bytes[..520]).is_err());
}
