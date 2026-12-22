//! Unit tests for the Outlook `.msg` parser.
use super::*;
use crate::diff::cfb::tests::build_cfb;
use sha2::{Digest, Sha256};

fn utf16(value: &str) -> Vec<u8> {
    value
        .encode_utf16()
        .flat_map(|unit| unit.to_le_bytes())
        .collect()
}

fn sha256_hex(data: &[u8]) -> String {
    Sha256::digest(data)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn sample_msg() -> Vec<u8> {
    let body = utf16("Hello body\nSecond line");
    let html = utf16("<p>Hello html</p>");
    let attachment = b"attachment bytes".to_vec();
    build_cfb(&[
        ("__properties_version1.0", &[0u8; 32]),
        ("__substg1.0_001A001F", &utf16("IPM.Note")),
        ("__substg1.0_0037001F", &utf16("Test Subject")),
        ("__substg1.0_0C1A001F", &utf16("Alice Sender")),
        ("__substg1.0_0C1F001E", b"alice@example.com"),
        ("__substg1.0_0070001E", b"caf\xE9 topic"),
        (
            "__substg1.0_007D001E",
            b"From: alice@example.com\r\nSubject: Test",
        ),
        ("__substg1.0_0E04001F", &utf16("Bob Recipient")),
        ("__substg1.0_0E03001F", &utf16("Carol Copy")),
        ("__substg1.0_1035001F", &utf16("<id@example.com>")),
        (
            "__substg1.0_00390040",
            &116_444_736_000_000_000u64.to_le_bytes(),
        ),
        ("__substg1.0_1000001F", &body),
        ("__substg1.0_1013001F", &html),
        (
            "__recip_version1.0_#00000000/__substg1.0_5D01001F",
            &utf16("Bob"),
        ),
        (
            "__recip_version1.0_#00000000/__substg1.0_5D02001E",
            b"bob@example.com",
        ),
        (
            "__recip_version1.0_#00000000/__substg1.0_0C150003",
            &1i32.to_le_bytes(),
        ),
        (
            "__recip_version1.0_#00000001/__substg1.0_5D01001F",
            &utf16("Carol"),
        ),
        (
            "__recip_version1.0_#00000001/__substg1.0_5D02001E",
            b"carol@example.com",
        ),
        (
            "__recip_version1.0_#00000001/__substg1.0_0C150003",
            &2i32.to_le_bytes(),
        ),
        (
            "__attach_version1.0_#00000000/__substg1.0_3704001F",
            &utf16("report.txt"),
        ),
        (
            "__attach_version1.0_#00000000/__substg1.0_3707001E",
            b"REPORT~1.TXT",
        ),
        (
            "__attach_version1.0_#00000000/__substg1.0_37010003",
            &1i32.to_le_bytes(),
        ),
        (
            "__attach_version1.0_#00000000/__substg1.0_37050102",
            &attachment,
        ),
    ])
}

#[test]
fn parses_message_metadata_recipients_and_attachments() {
    let bytes = sample_msg();
    let value = parse_msg(&bytes).expect("msg should parse");
    assert_eq!(value["format"], "msg");
    let message = &value["message"];
    assert_eq!(message["message_class"], "IPM.Note");
    assert_eq!(message["subject"], "Test Subject");
    assert_eq!(message["sender_name"], "Alice Sender");
    assert_eq!(message["sender_email"], "alice@example.com");
    assert_eq!(message["conversation_topic"], "café topic");
    assert_eq!(message["display_to"], "Bob Recipient");
    assert_eq!(message["display_cc"], "Carol Copy");
    assert_eq!(message["internet_message_id"], "<id@example.com>");
    assert_eq!(message["client_submit_time"], "1970-01-01T00:00:00Z");
    assert_eq!(message["body"], "Hello body\nSecond line");
    assert_eq!(message["body_chars"], 22);
    let body_raw = utf16("Hello body\nSecond line");
    assert_eq!(message["body_size"], body_raw.len());
    assert_eq!(message["body_sha256"], sha256_hex(&body_raw));
    assert_eq!(message["body_truncated"], false);
    assert_eq!(message["html"], "<p>Hello html</p>");
    assert_eq!(message["html_size"], utf16("<p>Hello html</p>").len());
    assert_eq!(message["html_truncated"], false);

    let recipients = value["recipients"].as_array().expect("recipients");
    assert_eq!(recipients.len(), 2);
    assert_eq!(recipients[0]["index"], 0);
    assert_eq!(recipients[0]["display_name"], "Bob");
    assert_eq!(recipients[0]["email"], "bob@example.com");
    assert_eq!(recipients[0]["recipient_type"], "to");
    assert_eq!(recipients[0]["recipient_type_raw"], 1);
    assert_eq!(recipients[1]["recipient_type"], "cc");

    let attachments = value["attachments"].as_array().expect("attachments");
    assert_eq!(attachments.len(), 1);
    assert_eq!(attachments[0]["filename"], "report.txt");
    assert_eq!(attachments[0]["long_filename"], "report.txt");
    assert_eq!(attachments[0]["short_filename"], "REPORT~1.TXT");
    assert_eq!(attachments[0]["attach_method"], 1);
    assert_eq!(attachments[0]["attach_method_name"], "by_value");
    assert_eq!(attachments[0]["data_size"], 16);
    assert_eq!(
        attachments[0]["data_sha256"],
        sha256_hex(b"attachment bytes")
    );
}

#[test]
fn previews_long_bodies_and_accepts_untyped_property_streams() {
    let long_body: String = "x".repeat(3000);
    let body_stream = utf16(&long_body);
    let bytes = build_cfb(&[
        ("__properties_version1.0", &[0u8; 32]),
        ("__substg1.0_1000001F", &body_stream),
        ("__substg1.0_0037", &utf16("Untyped subject")),
        ("__substg1.0_0C1F001E", b"caf\xE9@example.com"),
    ]);
    let value = parse_msg(&bytes).expect("msg should parse");
    let message = &value["message"];
    assert_eq!(message["subject"], "Untyped subject");
    assert_eq!(message["sender_email"], "café@example.com");
    assert_eq!(message["body_chars"], 3000);
    assert_eq!(message["body_truncated"], true);
    assert_eq!(
        message["body"].as_str().map(|text| text.chars().count()),
        Some(2048)
    );
    assert_eq!(message["body_sha256"], sha256_hex(&body_stream));
}

#[test]
fn malformed_msg_inputs_return_errors() {
    assert!(parse_msg(b"not a CFB").is_err());
    let empty_cfb = build_cfb(&[("Other", b"value")]);
    assert!(parse_msg(&empty_cfb).is_err());
    let truncated = build_cfb(&[("__properties_version1.0", &[0u8; 32])]);
    assert!(parse_msg(&truncated[..520]).is_err());
}
