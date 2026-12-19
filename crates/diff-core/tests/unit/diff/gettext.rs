//! Unit tests for this module, compiled as its child through `#[path]`.
use super::*;
use std::path::PathBuf;

fn fixture(relative: &str) -> PathBuf {
    let mut path = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    path.pop();
    path.pop();
    path.join("fixtures").join(relative)
}

#[test]
fn parses_headers_and_messages() {
    let bytes = std::fs::read(fixture("gettext/test1.mo")).unwrap();
    let value = parse_mo(&bytes).unwrap();
    assert_eq!(value["format"], "gettext");
    assert_eq!(value["charset"], "utf-8");
    assert_eq!(value["headers"]["Project-Id-Version"], "debbindiff");
    assert_eq!(value["messages"][0]["msgid"], "String");
    assert_eq!(value["messages"][0]["msgstr"][0], "String");
}

#[test]
fn decodes_declared_charset() {
    let bytes = std::fs::read(fixture("gettext/test_iso8859-1.mo")).unwrap();
    let value = parse_mo(&bytes).unwrap();
    assert_eq!(value["charset"], "iso8859-1");
    assert!(
        value["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|message| message["msgstr"][0] == "Chaine, là"),
        "{value:?}"
    );
}

#[test]
fn parses_plural_forms_and_context() {
    let bytes = std::fs::read(fixture("gettext/plural-old.mo")).unwrap();
    let value = parse_mo(&bytes).unwrap();
    let messages = value["messages"].as_array().unwrap();
    let plural = messages
        .iter()
        .find(|message| message["msgid"] == "file")
        .expect("plural message");
    assert_eq!(plural["msgid_plural"], "files");
    assert_eq!(plural["msgstr"][0], "fichier");
    assert_eq!(plural["msgstr"][1], "fichiers");
    let context = messages
        .iter()
        .find(|message| message["msgid"] == "Open")
        .expect("context message");
    assert_eq!(context["context"], "menu");
}

#[test]
fn rejects_truncated_catalog() {
    let bytes = std::fs::read(fixture("gettext/test1.mo")).unwrap();
    assert!(parse_mo(&bytes[..12]).is_err());
}

fn build_mo_raw(entries: &[(&[u8], &[u8])], little: bool, revision: u32) -> Vec<u8> {
    let count = entries.len();
    let originals_offset = 28;
    let translations_offset = originals_offset + count * 8;
    let strings_offset = translations_offset + count * 8;
    let mut strings = Vec::new();
    let mut originals = Vec::with_capacity(count);
    let mut translations = Vec::with_capacity(count);
    for (original, translation) in entries {
        let offset = strings_offset + strings.len();
        originals.push((original.len(), offset));
        strings.extend_from_slice(original);
        strings.push(0);
        let offset = strings_offset + strings.len();
        translations.push((translation.len(), offset));
        strings.extend_from_slice(translation);
        strings.push(0);
    }

    let mut bytes = Vec::with_capacity(strings_offset + strings.len());
    let write_u32 = |bytes: &mut Vec<u8>, value: u32| {
        let encoded = if little {
            value.to_le_bytes()
        } else {
            value.to_be_bytes()
        };
        bytes.extend_from_slice(&encoded);
    };
    write_u32(&mut bytes, MAGIC);
    write_u32(&mut bytes, revision);
    write_u32(&mut bytes, count as u32);
    write_u32(&mut bytes, originals_offset as u32);
    write_u32(&mut bytes, translations_offset as u32);
    write_u32(&mut bytes, 0);
    write_u32(&mut bytes, 0);
    for (length, offset) in originals {
        write_u32(&mut bytes, length as u32);
        write_u32(&mut bytes, offset as u32);
    }
    for (length, offset) in translations {
        write_u32(&mut bytes, length as u32);
        write_u32(&mut bytes, offset as u32);
    }
    bytes.extend_from_slice(&strings);
    bytes
}

fn build_mo_with(entries: &[(&str, &str)], little: bool, revision: u32) -> Vec<u8> {
    let raw_entries: Vec<(&[u8], &[u8])> = entries
        .iter()
        .map(|(original, translation)| (original.as_bytes(), translation.as_bytes()))
        .collect();
    build_mo_raw(&raw_entries, little, revision)
}

fn build_mo(entries: &[(&str, &str)]) -> Vec<u8> {
    build_mo_with(entries, true, 0)
}

fn write_u32_le(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

#[test]
fn parses_big_endian_catalog_identically() {
    let entries = [
        (
            "",
            "Content-Type: text/plain; charset=UTF-8\nPlural-Forms: nplurals=2; plural=(n > 1);\n",
        ),
        ("file\0files", "fichier\0fichiers"),
        ("menu\x04Open", "Ouvrir"),
    ];
    let little = parse_mo(&build_mo_with(&entries, true, 0)).unwrap();
    let big = parse_mo(&build_mo_with(&entries, false, 0)).unwrap();
    assert_eq!(little, big);
    let messages = big["messages"].as_array().unwrap();
    let plural = messages
        .iter()
        .find(|message| message["msgid"] == "file")
        .expect("plural message");
    assert_eq!(plural["msgid_plural"], "files");
    assert_eq!(plural["msgstr"][1], "fichiers");
    let context = messages
        .iter()
        .find(|message| message["msgid"] == "Open")
        .expect("context message");
    assert_eq!(context["context"], "menu");
}

#[test]
fn validates_header_magic_and_revision() {
    let mut bad_magic = build_mo(&[("", "")]);
    bad_magic[0] ^= 0xff;
    assert!(parse_mo(&bad_magic).is_err());

    let valid = build_mo(&[("", "Content-Type: text/plain; charset=UTF-8\n")]);
    assert!(parse_mo(&valid[..19]).is_err());

    for revision in [2, 0x0001_0000, u32::MAX] {
        let bytes = build_mo_with(&[("", "")], true, revision);
        assert!(
            parse_mo(&bytes).is_err(),
            "revision {revision} should be rejected"
        );
    }

    let revision_one = build_mo_with(
        &[("", "Content-Type: text/plain; charset=UTF-8\n")],
        true,
        1,
    );
    let value = parse_mo(&revision_one).unwrap();
    assert_eq!(value["revision"], 1);
}

#[test]
fn rejects_out_of_bounds_tables_and_strings() {
    let valid = build_mo(&[
        ("", "Content-Type: text/plain; charset=UTF-8\n"),
        ("hello", "bonjour"),
    ]);

    let mut huge_count = valid.clone();
    write_u32_le(&mut huge_count, 8, u32::MAX);
    assert!(parse_mo(&huge_count).is_err());

    let mut huge_originals_offset = valid.clone();
    write_u32_le(&mut huge_originals_offset, 12, u32::MAX);
    assert!(parse_mo(&huge_originals_offset).is_err());

    let mut bad_translations_table = valid.clone();
    write_u32_le(
        &mut bad_translations_table,
        16,
        (valid.len() as u32).saturating_sub(4),
    );
    assert!(parse_mo(&bad_translations_table).is_err());

    let mut string_offset_overflow = valid.clone();
    write_u32_le(&mut string_offset_overflow, 28, 8);
    write_u32_le(&mut string_offset_overflow, 32, u32::MAX - 2);
    assert!(parse_mo(&string_offset_overflow).is_err());

    let mut string_length_overflow = valid.clone();
    write_u32_le(&mut string_length_overflow, 28, u32::MAX);
    write_u32_le(&mut string_length_overflow, 32, 20);
    assert!(parse_mo(&string_length_overflow).is_err());
}

#[test]
fn parses_folded_headers_and_robust_charset_parameters() {
    let header = "\u{feff}Project-Id-Version: test\r\ncontent-type: text/plain;\r\n charset = \"ISO-8859-1\"\r\n";
    let raw_entries: [(&[u8], &[u8]); 2] = [(b"", header.as_bytes()), (b"String", b"Caf\xe9")];
    let value = parse_mo(&build_mo_raw(&raw_entries, true, 0)).unwrap();
    assert_eq!(value["charset"], "iso-8859-1");
    assert_eq!(value["headers"]["Project-Id-Version"], "test");
    assert_eq!(value["messages"][0]["msgstr"][0], "Café");

    let unknown = build_mo(&[
        ("", "Content-Type: text/plain; charset=CHARSET\n"),
        ("String", "Café"),
    ]);
    let value = parse_mo(&unknown).unwrap();
    assert_eq!(value["charset"], "utf-8");
    assert_eq!(value["messages"][0]["msgstr"][0], "Café");

    let no_charset = std::fs::read(fixture("gettext/test_no_charset.mo")).unwrap();
    let value = parse_mo(&no_charset).unwrap();
    assert_eq!(value["charset"], "utf-8");
    assert_eq!(value["messages"][0]["msgid"], "Another string");
}

#[test]
fn orders_duplicate_messages_deterministically() {
    let first = parse_mo(&build_mo(&[("a", "one"), ("a", "two"), ("b", "x")])).unwrap();
    let second = parse_mo(&build_mo(&[("a", "two"), ("b", "x"), ("a", "one")])).unwrap();
    assert_eq!(first, second);
    let messages = first["messages"].as_array().unwrap();
    assert_eq!(messages[0]["msgstr"][0], "one");
    assert_eq!(messages[1]["msgstr"][0], "two");
    assert_eq!(messages[2]["msgid"], "b");
}

#[test]
fn parses_contextual_plural_messages() {
    let value = parse_mo(&build_mo(&[
        (
            "",
            "Content-Type: text/plain; charset=UTF-8\nPlural-Forms: nplurals=2; plural=(n != 1);\n",
        ),
        ("menu\x04file\0files", "fichier\0fichiers"),
    ]))
    .unwrap();
    let message = &value["messages"][0];
    assert_eq!(message["context"], "menu");
    assert_eq!(message["msgid"], "file");
    assert_eq!(message["msgid_plural"], "files");
    assert_eq!(message["msgstr"][0], "fichier");
    assert_eq!(message["msgstr"][1], "fichiers");
    assert_eq!(
        value["headers"]["Plural-Forms"],
        "nplurals=2; plural=(n != 1);"
    );
}
