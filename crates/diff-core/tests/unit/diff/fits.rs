//! Unit tests for the FITS parser with synthesized primary/extension HDUs.
use super::*;

#[allow(clippy::duplicate_mod)]
#[path = "../../support/malicious.rs"]
mod malicious;
use serde_json::json;
use sha2::{Digest, Sha256};

fn sha256_hex(data: &[u8]) -> String {
    Sha256::digest(data)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn blank_card() -> [u8; CARD_SIZE] {
    [b' '; CARD_SIZE]
}

fn keyword_card(keyword: &str) -> [u8; CARD_SIZE] {
    let mut card = blank_card();
    let bytes = keyword.as_bytes();
    let len = bytes.len().min(8);
    card[..len].copy_from_slice(&bytes[..len]);
    card
}

fn value_card(keyword: &str, value: &str, comment: &str) -> [u8; CARD_SIZE] {
    let mut card = keyword_card(keyword);
    card[8] = b'=';
    card[9] = b' ';
    let bytes = value.as_bytes();
    if value.starts_with('\'') {
        let len = bytes.len().min(22);
        card[10..10 + len].copy_from_slice(&bytes[..len]);
    } else {
        let len = bytes.len().min(20);
        let start = 30 - len;
        card[start..30].copy_from_slice(&bytes[..len]);
    }
    if !comment.is_empty() {
        card[32] = b'/';
        card[33] = b' ';
        let cbytes = comment.as_bytes();
        let len = cbytes.len().min(CARD_SIZE - 34);
        card[34..34 + len].copy_from_slice(&cbytes[..len]);
    }
    card
}

fn text_card(keyword: &str, text: &str) -> [u8; CARD_SIZE] {
    let mut card = keyword_card(keyword);
    let bytes = text.as_bytes();
    let len = bytes.len().min(CARD_SIZE - 8);
    card[8..8 + len].copy_from_slice(&bytes[..len]);
    card
}

fn continue_card(chunk: &str) -> [u8; CARD_SIZE] {
    let mut card = keyword_card("CONTINUE");
    let quoted = format!("'{chunk}'");
    let bytes = quoted.as_bytes();
    let len = bytes.len().min(CARD_SIZE - 10);
    card[10..10 + len].copy_from_slice(&bytes[..len]);
    card
}

fn end_card() -> [u8; CARD_SIZE] {
    keyword_card("END")
}

fn pack_header(cards: &[[u8; CARD_SIZE]]) -> Vec<u8> {
    let mut bytes = Vec::new();
    for card in cards {
        bytes.extend_from_slice(card);
    }
    bytes.extend_from_slice(&end_card());
    let remainder = bytes.len() % BLOCK_SIZE;
    if remainder != 0 {
        bytes.resize(bytes.len() + (BLOCK_SIZE - remainder), b' ');
    }
    bytes
}

fn pack_data(data: &[u8]) -> Vec<u8> {
    let mut bytes = data.to_vec();
    let remainder = bytes.len() % BLOCK_SIZE;
    if remainder != 0 {
        bytes.resize(bytes.len() + (BLOCK_SIZE - remainder), 0);
    }
    bytes
}

fn hdu_file(hdus: &[(&[[u8; CARD_SIZE]], &[u8])]) -> Vec<u8> {
    let mut bytes = Vec::new();
    for (cards, data) in hdus {
        bytes.extend_from_slice(&pack_header(cards));
        bytes.extend_from_slice(&pack_data(data));
    }
    bytes
}

fn primary_cards() -> Vec<[u8; CARD_SIZE]> {
    vec![
        value_card("SIMPLE", "T", ""),
        value_card("BITPIX", "16", "bits per pixel"),
        value_card("NAXIS", "2", ""),
        value_card("NAXIS1", "2", ""),
        value_card("NAXIS2", "2", ""),
        value_card("EXTEND", "T", ""),
        value_card("OBJECT", "'Test Object'", "target"),
        text_card("COMMENT", "synthetic FITS test header"),
    ]
}

#[test]
fn parses_primary_image_header_keywords_data_and_stats() {
    let data = [0u8, 1, 0, 2, 0, 3, 0, 4];
    let cards = primary_cards();
    let bytes = hdu_file(&[(&cards, &data)]);
    let value = parse_fits(&bytes).expect("valid FITS");
    assert_eq!(value["format"], "fits");
    assert_eq!(value["hdu_count"], 1);
    assert_eq!(value["file_size"], 5760);
    let hdu = &value["hdus"][0];
    assert_eq!(hdu["hdu_type"], "primary");
    assert_eq!(hdu["data_class"], "image");
    assert_eq!(hdu["extend"], true);
    assert_eq!(hdu["header_offset"], 0);
    assert_eq!(hdu["header_bytes"], 2880);
    assert_eq!(hdu["data_offset"], 2880);
    assert_eq!(hdu["data_bytes"], 8);
    assert_eq!(hdu["data_padded_bytes"], 2880);
    assert_eq!(hdu["data_sha256"], sha256_hex(&data));
    assert_eq!(hdu["bitpix"], 16);
    assert_eq!(hdu["naxis"], 2);
    assert_eq!(hdu["axes"], json!([2, 2]));
    assert_eq!(hdu["pcount"], 0);
    assert_eq!(hdu["gcount"], 1);
    assert_eq!(hdu["scalar_type"], "I16");
    assert_eq!(hdu["stats"]["elements"], 4);
    assert_eq!(hdu["stats"]["finite_count"], 4);
    assert_eq!(hdu["stats"]["min"], 1.0);
    assert_eq!(hdu["stats"]["max"], 4.0);
    assert_eq!(hdu["stats"]["mean"], 2.5);
    assert_eq!(hdu["keyword_map"]["SIMPLE"], true);
    assert_eq!(hdu["keyword_map"]["BITPIX"], 16);
    assert_eq!(hdu["keyword_map"]["NAXIS1"], 2);
    assert_eq!(hdu["keyword_map"]["OBJECT"], "Test Object");
    let keywords = hdu["keywords"].as_array().expect("keywords");
    let bitpix = keywords
        .iter()
        .find(|entry| entry["keyword"] == "BITPIX")
        .expect("BITPIX card");
    assert_eq!(bitpix["value"], 16);
    assert_eq!(bitpix["comment"], "bits per pixel");
    let comment = keywords
        .iter()
        .find(|entry| entry["keyword"] == "COMMENT")
        .expect("COMMENT card");
    assert_eq!(comment["text"], "synthetic FITS test header");
    assert_eq!(value["summary"]["image_hdus"], 1);
    assert_eq!(value["summary"]["table_hdus"], 0);
    assert_eq!(value["summary"]["total_data_bytes"], 8);

    let serialized = serde_json::to_string(&value).expect("serialize");
    let second = parse_fits(&bytes).expect("deterministic");
    assert_eq!(
        serialized,
        serde_json::to_string(&second).expect("serialize second")
    );
}

#[test]
fn parses_keyword_value_types_continue_and_missing_data() {
    let cards = vec![
        value_card("SIMPLE", "T", ""),
        value_card("BITPIX", "8", ""),
        value_card("NAXIS", "0", ""),
        value_card("LOGICAL", "F", ""),
        value_card("INTEGER", "-42", ""),
        value_card("FLOAT", "1.5", ""),
        value_card("FLOATD", "1.0D+03", ""),
        value_card("COMPLEX", "(1.5, -2.0)", ""),
        value_card("STRING", "'O''Brien'", ""),
        value_card("LONGSTR", "'part one &'", ""),
        continue_card("part two"),
        text_card("HISTORY", "created by unit test"),
    ];
    let bytes = hdu_file(&[(&cards, &[])]);
    let value = parse_fits(&bytes).expect("header-only FITS");
    let hdu = &value["hdus"][0];
    assert_eq!(hdu["hdu_type"], "primary");
    assert_eq!(hdu["data_class"], "none");
    assert_eq!(hdu["data_bytes"], 0);
    assert_eq!(hdu["axes"], json!([]));
    let map = &hdu["keyword_map"];
    assert_eq!(map["SIMPLE"], true);
    assert_eq!(map["LOGICAL"], false);
    assert_eq!(map["INTEGER"], -42);
    assert_eq!(map["FLOAT"], 1.5);
    assert_eq!(map["FLOATD"], 1000.0);
    assert_eq!(map["COMPLEX"], json!({"real": 1.5, "imag": -2.0}));
    assert_eq!(map["STRING"], "O'Brien");
    assert_eq!(map["LONGSTR"], "part one part two");
}

#[test]
fn parses_multiple_hdus_with_image_and_table_extensions() {
    let primary_cards = vec![
        value_card("SIMPLE", "T", ""),
        value_card("BITPIX", "8", ""),
        value_card("NAXIS", "2", ""),
        value_card("NAXIS1", "2", ""),
        value_card("NAXIS2", "2", ""),
        value_card("EXTEND", "T", ""),
    ];
    let image_cards = vec![
        value_card("XTENSION", "'IMAGE   '", ""),
        value_card("BITPIX", "-32", ""),
        value_card("NAXIS", "2", ""),
        value_card("NAXIS1", "2", ""),
        value_card("NAXIS2", "1", ""),
        value_card("PCOUNT", "0", ""),
        value_card("GCOUNT", "1", ""),
        value_card("EXTNAME", "'SCI'", ""),
        value_card("EXTVER", "2", ""),
    ];
    let bin_cards = vec![
        value_card("XTENSION", "'BINTABLE'", ""),
        value_card("BITPIX", "8", ""),
        value_card("NAXIS", "2", ""),
        value_card("NAXIS1", "4", ""),
        value_card("NAXIS2", "2", ""),
        value_card("PCOUNT", "2", ""),
        value_card("GCOUNT", "1", ""),
        value_card("EXTNAME", "'TAB'", ""),
    ];
    let ascii_cards = vec![
        value_card("XTENSION", "'TABLE'", ""),
        value_card("BITPIX", "8", ""),
        value_card("NAXIS", "2", ""),
        value_card("NAXIS1", "10", ""),
        value_card("NAXIS2", "1", ""),
    ];
    let primary_data = [1u8, 2, 3, 4];
    let mut image_data = Vec::new();
    for value in [1.5f32, -2.5f32] {
        image_data.extend_from_slice(&value.to_be_bytes());
    }
    let bin_data = [0u8; 10];
    let ascii_data = [b'x'; 10];
    let bytes = hdu_file(&[
        (&primary_cards, &primary_data),
        (&image_cards, &image_data),
        (&bin_cards, &bin_data),
        (&ascii_cards, &ascii_data),
    ]);
    let value = parse_fits(&bytes).expect("multi-HDU FITS");
    assert_eq!(value["hdu_count"], 4);
    assert_eq!(value["summary"]["hdu_count"], 4);
    assert_eq!(value["summary"]["image_hdus"], 2);
    assert_eq!(value["summary"]["table_hdus"], 2);
    assert_eq!(value["summary"]["total_data_bytes"], 32);
    let hdus = value["hdus"].as_array().expect("hdus");
    assert_eq!(hdus[0]["hdu_type"], "primary");
    assert_eq!(hdus[0]["data_bytes"], 4);
    assert_eq!(hdus[1]["hdu_type"], "image");
    assert_eq!(hdus[1]["data_class"], "image");
    assert_eq!(hdus[1]["extname"], "SCI");
    assert_eq!(hdus[1]["extver"], 2);
    assert_eq!(hdus[1]["data_bytes"], 8);
    assert_eq!(hdus[1]["scalar_type"], "F32");
    assert_eq!(hdus[1]["stats"]["min"], -2.5);
    assert_eq!(hdus[1]["stats"]["max"], 1.5);
    assert_eq!(hdus[2]["hdu_type"], "binary_table");
    assert_eq!(hdus[2]["data_class"], "binary_table");
    assert_eq!(hdus[2]["pcount"], 2);
    assert_eq!(hdus[2]["data_bytes"], 10);
    assert_eq!(hdus[2]["extname"], "TAB");
    assert_eq!(hdus[3]["hdu_type"], "ascii_table");
    assert_eq!(hdus[3]["data_class"], "ascii_table");
    assert_eq!(hdus[3]["data_bytes"], 10);
    assert_eq!(hdus[1]["data_offset"], 8640);
    assert_eq!(hdus[2]["data_offset"], 14400);
    assert_eq!(hdus[3]["data_offset"], 20160);
}

fn minimal_header_cards(
    bitpix: i32,
    naxis: usize,
    axes: &[(usize, usize)],
) -> Vec<[u8; CARD_SIZE]> {
    let mut cards = vec![
        value_card("SIMPLE", "T", ""),
        value_card("BITPIX", &bitpix.to_string(), ""),
        value_card("NAXIS", &naxis.to_string(), ""),
    ];
    for (index, value) in axes {
        cards.push(value_card(&format!("NAXIS{index}"), &value.to_string(), ""));
    }
    cards
}

#[test]
fn rejects_truncated_and_malformed_fits_inputs() {
    // Truncated data (declared 8 bytes, only 4 present, no padding).
    let cards = minimal_header_cards(16, 2, &[(1, 2), (2, 2)]);
    let mut bytes = pack_header(&cards);
    bytes.extend_from_slice(&[0u8; 4]);
    assert!(parse_fits(&bytes).is_err());

    // Missing END card: fill a full header block with blank cards.
    let mut no_end = vec![0u8; BLOCK_SIZE];
    for chunk in no_end.chunks_mut(CARD_SIZE) {
        chunk.copy_from_slice(&blank_card());
    }
    assert!(parse_fits(&no_end).is_err());

    // Missing primary SIMPLE = T.
    let wrong_simple = vec![
        value_card("SIMPLE", "F", ""),
        value_card("BITPIX", "8", ""),
        value_card("NAXIS", "0", ""),
    ];
    assert!(parse_fits(&hdu_file(&[(&wrong_simple, &[])])).is_err());
    let missing_simple = vec![value_card("BITPIX", "8", ""), value_card("NAXIS", "0", "")];
    assert!(parse_fits(&hdu_file(&[(&missing_simple, &[])])).is_err());

    // Invalid BITPIX.
    let bad_bitpix = minimal_header_cards(7, 0, &[]);
    assert!(parse_fits(&hdu_file(&[(&bad_bitpix, &[])])).is_err());

    // Integer overflow in axis product.
    let overflow = minimal_header_cards(8, 2, &[(1, 0xFFFF_FFFF), (2, 0xFFFF_FFFF)]);
    assert!(parse_fits(&hdu_file(&[(&overflow, &[])])).is_err());

    // Unterminated string card.
    let mut card = keyword_card("OBJECT");
    card[8] = b'=';
    card[9] = b' ';
    card[10] = b'\'';
    card[11] = b'o';
    let cards = vec![
        value_card("SIMPLE", "T", ""),
        value_card("BITPIX", "8", ""),
        value_card("NAXIS", "0", ""),
        card,
    ];
    assert!(parse_fits(&hdu_file(&[(&cards, &[])])).is_err());

    // Invalid numeric value.
    let mut invalid = keyword_card("BADNUM");
    invalid[8] = b'=';
    invalid[9] = b' ';
    invalid[10..16].copy_from_slice(b"abc   ");
    let cards = vec![
        value_card("SIMPLE", "T", ""),
        value_card("BITPIX", "8", ""),
        value_card("NAXIS", "0", ""),
        invalid,
    ];
    assert!(parse_fits(&hdu_file(&[(&cards, &[])])).is_err());

    // Truncated header block.
    assert!(parse_fits(&bytes[..100]).is_err());
    assert!(parse_fits(b"").is_err());
}

#[test]
fn detection_helpers_validate_primary_card_and_structure() {
    let cards = primary_cards();
    let header = pack_header(&cards);
    assert!(looks_like_fits(&header));
    assert!(looks_like_fits_structure(&header));
    assert!(!looks_like_fits(b"not a fits file"));
    assert!(!looks_like_fits_structure(b"not a fits file"));
    let mut truncated = header.clone();
    truncated.truncate(160);
    assert!(looks_like_fits(&truncated));
    assert!(!looks_like_fits_structure(&truncated));
}

#[test]
fn fits_survives_generic_malformed_corpus() {
    let data = [0u8, 1, 0, 2, 0, 3, 0, 4];
    let cards = primary_cards();
    let seed = hdu_file(&[(&cards, &data)]);
    malicious::audit_parser("fits", &seed, &[], parse_fits);
}
