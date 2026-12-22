//! Unit tests for X.509 certificate parsing, compiled through `#[path]`.
use super::*;

fn der(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    let length = content.len();
    if length < 0x80 {
        out.push(length as u8);
    } else if length <= 0xff {
        out.push(0x81);
        out.push(length as u8);
    } else if length <= 0xffff {
        out.push(0x82);
        out.extend_from_slice(&(length as u16).to_be_bytes());
    } else {
        out.push(0x83);
        out.push((length >> 16) as u8);
        out.push((length >> 8) as u8);
        out.push(length as u8);
    }
    out.extend_from_slice(content);
    out
}

fn seq(parts: &[Vec<u8>]) -> Vec<u8> {
    let mut content = Vec::new();
    for part in parts {
        content.extend_from_slice(part);
    }
    der(0x30, &content)
}

fn set(parts: &[Vec<u8>]) -> Vec<u8> {
    let mut content = Vec::new();
    for part in parts {
        content.extend_from_slice(part);
    }
    der(0x31, &content)
}

fn encode_base128(mut value: u64, out: &mut Vec<u8>) {
    let mut bytes = vec![(value & 0x7f) as u8];
    value >>= 7;
    while value > 0 {
        bytes.push(0x80 | (value & 0x7f) as u8);
        value >>= 7;
    }
    bytes.reverse();
    out.extend_from_slice(&bytes);
}

fn oid_content(arcs: &[u64]) -> Vec<u8> {
    assert!(arcs.len() >= 2);
    let mut encoded = Vec::new();
    encode_base128(arcs[0] * 40 + arcs[1], &mut encoded);
    for arc in &arcs[2..] {
        encode_base128(*arc, &mut encoded);
    }
    encoded
}

fn oid(arcs: &[u64]) -> Vec<u8> {
    der(0x06, &oid_content(arcs))
}

fn oid_str(dotted: &str) -> Vec<u8> {
    let arcs: Vec<u64> = dotted
        .split('.')
        .map(|part| part.parse::<u64>().unwrap())
        .collect();
    oid(&arcs)
}

fn integer(bytes: &[u8]) -> Vec<u8> {
    der(0x02, bytes)
}

fn null() -> Vec<u8> {
    der(0x05, &[])
}

fn boolean(value: bool) -> Vec<u8> {
    der(0x01, &[if value { 0xff } else { 0x00 }])
}

fn bit_string(unused: u8, data: &[u8]) -> Vec<u8> {
    let mut content = vec![unused];
    content.extend_from_slice(data);
    der(0x03, &content)
}

fn octet_string(data: &[u8]) -> Vec<u8> {
    der(0x04, data)
}

fn utf8(value: &str) -> Vec<u8> {
    der(0x0c, value.as_bytes())
}

fn printable(value: &str) -> Vec<u8> {
    der(0x13, value.as_bytes())
}

fn ia5(value: &str) -> Vec<u8> {
    der(0x16, value.as_bytes())
}

fn bmp(value: &str) -> Vec<u8> {
    let mut bytes = Vec::new();
    for unit in value.encode_utf16() {
        bytes.extend_from_slice(&unit.to_be_bytes());
    }
    der(0x1e, &bytes)
}

fn teletex(bytes: &[u8]) -> Vec<u8> {
    der(0x14, bytes)
}

fn utc_time(value: &str) -> Vec<u8> {
    der(0x17, value.as_bytes())
}

fn generalized_time(value: &str) -> Vec<u8> {
    der(0x18, value.as_bytes())
}

fn alg_id(dotted: &str) -> Vec<u8> {
    seq(&[oid_str(dotted), null()])
}

fn rdn(attributes: &[(&str, Vec<u8>)]) -> Vec<Vec<u8>> {
    attributes
        .iter()
        .map(|(dotted, value)| seq(&[oid_str(dotted), value.clone()]))
        .collect()
}

fn name(rdns: &[Vec<Vec<u8>>]) -> Vec<u8> {
    let sets: Vec<Vec<u8>> = rdns.iter().map(|attributes| set(attributes)).collect();
    seq(&sets)
}

fn extension(dotted: &str, critical: Option<bool>, value: Vec<u8>) -> Vec<u8> {
    let mut parts = vec![oid_str(dotted)];
    if let Some(critical) = critical {
        parts.push(boolean(critical));
    }
    parts.push(octet_string(&value));
    seq(&parts)
}

fn default_subject() -> Vec<Vec<Vec<u8>>> {
    vec![
        rdn(&[("2.5.4.6", printable("US"))]),
        rdn(&[("2.5.4.10", printable("Example"))]),
        rdn(&[("2.5.4.3", utf8("example.com"))]),
    ]
}

fn build_cert_with_version(
    serial: &[u8],
    subject_rdns: &[Vec<Vec<u8>>],
    extensions: Option<Vec<Vec<u8>>>,
    version: Option<u8>,
) -> Vec<u8> {
    let signature_algorithm = alg_id("1.2.840.113549.1.1.11");
    let issuer = name(&[
        rdn(&[("2.5.4.6", printable("US"))]),
        rdn(&[("2.5.4.10", printable("Example"))]),
        rdn(&[("2.5.4.3", printable("Example CA"))]),
    ]);
    let validity = seq(&[
        utc_time("240101000000Z"),
        generalized_time("20301231235959Z"),
    ]);
    let subject = name(subject_rdns);
    let spki = seq(&[
        seq(&[oid_str("1.2.840.113549.1.1.1"), null()]),
        bit_string(0, &[0x30, 0x03, 0x02, 0x01, 0x03]),
    ]);

    let mut tbs_parts = Vec::new();
    if let Some(version) = version {
        tbs_parts.push(der(0xa0, &integer(&[version])));
    }
    tbs_parts.push(integer(serial));
    tbs_parts.push(signature_algorithm.clone());
    tbs_parts.push(issuer);
    tbs_parts.push(validity);
    tbs_parts.push(subject);
    tbs_parts.push(spki);
    if let Some(extensions) = extensions {
        tbs_parts.push(der(0xa3, &seq(&extensions)));
    }
    let tbs = seq(&tbs_parts);
    seq(&[
        tbs,
        signature_algorithm,
        bit_string(0, &[0xde, 0xad, 0xbe, 0xef]),
    ])
}

fn build_cert(
    serial: &[u8],
    subject_rdns: &[Vec<Vec<u8>>],
    extensions: Option<Vec<Vec<u8>>>,
) -> Vec<u8> {
    build_cert_with_version(serial, subject_rdns, extensions, Some(2))
}

fn pem_block(der_bytes: &[u8]) -> String {
    let encoded = BASE64.encode(der_bytes);
    let mut out = String::from("-----BEGIN CERTIFICATE-----\n");
    for chunk in encoded.as_bytes().chunks(64) {
        out.push_str(std::str::from_utf8(chunk).unwrap());
        out.push('\n');
    }
    out.push_str("-----END CERTIFICATE-----\n");
    out
}

#[test]
fn parses_der_certificate_with_extensions() {
    let basic_constraints = seq(&[boolean(true), integer(&[0])]);
    let basic_constraints_len = basic_constraints.len();
    let basic_constraints_sha = hex(&Sha256::digest(&basic_constraints));
    let key_usage = bit_string(0, &[0x84]);
    let key_usage_len = key_usage.len();
    let key_usage_sha = hex(&Sha256::digest(&key_usage));
    let subject_alt_name = seq(&[
        der(0x82, b"example.com"),
        der(0x82, b"www.example.com"),
        der(0x87, &[127, 0, 0, 1]),
    ]);
    let subject_alt_name_len = subject_alt_name.len();
    let subject_alt_name_sha = hex(&Sha256::digest(&subject_alt_name));
    let key_identifier = octet_string(&[0xaa, 0xbb]);

    let extensions = vec![
        extension("2.5.29.19", Some(true), basic_constraints),
        extension("2.5.29.15", Some(true), key_usage),
        extension("2.5.29.17", None, subject_alt_name),
        extension("2.5.29.14", None, key_identifier),
    ];
    let cert = build_cert(&[0x01, 0x23], &default_subject(), Some(extensions));

    let parsed = parse_certificate(&cert).unwrap();
    let certificates = parsed["certificates"].as_array().unwrap();
    assert_eq!(certificates.len(), 1);
    let parsed_cert = &certificates[0];

    assert_eq!(parsed_cert["version"], 2);
    assert_eq!(parsed_cert["serial_number"], "0123");
    assert_eq!(parsed_cert["issuer"], "C=US, O=Example, CN=Example CA");
    assert_eq!(parsed_cert["subject"], "C=US, O=Example, CN=example.com");
    assert_eq!(
        parsed_cert["validity"]["not_before"],
        "2024-01-01T00:00:00Z"
    );
    assert_eq!(parsed_cert["validity"]["not_after"], "2030-12-31T23:59:59Z");

    assert_eq!(
        parsed_cert["signature_algorithm"]["oid"],
        "1.2.840.113549.1.1.11"
    );
    assert_eq!(
        parsed_cert["signature_algorithm"]["name"],
        "sha256WithRSAEncryption"
    );
    assert!(parsed_cert["signature_algorithm"]["parameters"].is_null());

    assert_eq!(
        parsed_cert["public_key_algorithm"]["oid"],
        "1.2.840.113549.1.1.1"
    );
    assert_eq!(parsed_cert["public_key_algorithm"]["name"], "rsaEncryption");
    assert_eq!(parsed_cert["public_key_bits"], 40);
    assert_eq!(parsed_cert["subject_public_key_bits"], 40);
    let spki_key = [0x30, 0x03, 0x02, 0x01, 0x03];
    assert_eq!(
        parsed_cert["subject_public_key_sha256"],
        hex(&Sha256::digest(spki_key))
    );
    assert_eq!(parsed_cert["sha256"], hex(&Sha256::digest(&cert)));

    let parsed_extensions = parsed_cert["extensions"].as_array().unwrap();
    assert_eq!(parsed_extensions.len(), 4);

    let basic = &parsed_extensions[0];
    assert_eq!(basic["oid"], "2.5.29.19");
    assert_eq!(basic["name"], "basicConstraints");
    assert_eq!(basic["critical"], true);
    assert_eq!(basic["value_len"], basic_constraints_len);
    assert_eq!(basic["value_sha256"], basic_constraints_sha);
    assert_eq!(basic["parsed"]["ca"], true);
    assert_eq!(basic["parsed"]["path_len"], 0);

    let usage = &parsed_extensions[1];
    assert_eq!(usage["name"], "keyUsage");
    assert_eq!(usage["critical"], true);
    assert_eq!(usage["value_len"], key_usage_len);
    assert_eq!(usage["value_sha256"], key_usage_sha);
    assert_eq!(
        usage["parsed"],
        serde_json::json!(["digitalSignature", "keyCertSign"])
    );

    let san = &parsed_extensions[2];
    assert_eq!(san["name"], "subjectAltName");
    assert_eq!(san["critical"], false);
    assert_eq!(san["value_len"], subject_alt_name_len);
    assert_eq!(san["value_sha256"], subject_alt_name_sha);
    assert_eq!(
        san["parsed"],
        serde_json::json!(["DNS:example.com", "DNS:www.example.com", "IP:127.0.0.1"])
    );

    let ski = &parsed_extensions[3];
    assert_eq!(ski["oid"], "2.5.29.14");
    assert_eq!(ski["name"], "subjectKeyIdentifier");
    assert_eq!(ski["critical"], false);
    assert!(ski.get("parsed").is_none());
}

#[test]
fn parses_v1_and_normalizes_serial_numbers() {
    let v1 = build_cert_with_version(&[0x00, 0x80], &default_subject(), None, None);
    let parsed = parse_certificate(&v1).unwrap();
    let cert = &parsed["certificates"][0];
    assert_eq!(cert["version"], 0);
    assert_eq!(cert["serial_number"], "80");
    assert_eq!(cert["extensions"].as_array().unwrap().len(), 0);

    let zero = build_cert(&[0x00], &default_subject(), None);
    assert_eq!(
        parse_certificate(&zero).unwrap()["certificates"][0]["serial_number"],
        "00"
    );
    let negative = build_cert(&[0xff], &default_subject(), None);
    assert_eq!(
        parse_certificate(&negative).unwrap()["certificates"][0]["serial_number"],
        "-01"
    );
    let negative_high = build_cert(&[0x80], &default_subject(), None);
    assert_eq!(
        parse_certificate(&negative_high).unwrap()["certificates"][0]["serial_number"],
        "-80"
    );
}

#[test]
fn pem_single_matches_der_and_multiple_blocks_parse() {
    let cert1 = build_cert(&[0x01], &default_subject(), Some(Vec::new()));
    let cert2 = build_cert(&[0x02], &default_subject(), None);
    let der_json = parse_certificate(&cert1).unwrap();

    let pem = format!(
        "Bag Attributes\n    friendlyName: test\n{}",
        pem_block(&cert1)
    );
    let pem_json = parse_certificate(pem.as_bytes()).unwrap();
    assert_eq!(der_json, pem_json);

    let encoded = BASE64.encode(&cert1);
    let mut spaced_body = String::new();
    for (index, ch) in encoded.chars().enumerate() {
        if index > 0 && index % 17 == 0 {
            spaced_body.push_str(" \t");
        }
        spaced_body.push(ch);
    }
    let spaced_pem =
        format!("-----BEGIN CERTIFICATE-----\r\n {spaced_body} \r\n-----END CERTIFICATE-----\r\n");
    assert_eq!(parse_certificate(spaced_pem.as_bytes()).unwrap(), der_json);

    let mut combined = String::new();
    combined.push_str("-----BEGIN PRIVATE KEY-----\nAAAA\n-----END PRIVATE KEY-----\n");
    combined.push_str(&pem_block(&cert1).replace('\n', "\r\n"));
    combined.push_str("leading text ignored\n");
    combined.push_str(&pem_block(&cert2));
    let parsed = parse_certificate(combined.as_bytes()).unwrap();
    let certificates = parsed["certificates"].as_array().unwrap();
    assert_eq!(certificates.len(), 2);
    assert_eq!(certificates[0]["serial_number"], "01");
    assert_eq!(certificates[1]["serial_number"], "02");
}

#[test]
fn rejects_malformed_der_and_pem() {
    assert!(parse_certificate(b"").is_err());

    let cert = build_cert(&[0x09], &default_subject(), None);
    let truncated = &cert[..cert.len() - 1];
    assert!(
        parse_certificate(truncated)
            .unwrap_err()
            .contains("truncated")
    );

    let mut trailing = cert.clone();
    trailing.push(0x00);
    assert!(
        parse_certificate(&trailing)
            .unwrap_err()
            .contains("trailing")
    );

    let indefinite = parse_certificate(&[0x30, 0x80, 0x00, 0x00]).unwrap_err();
    assert!(indefinite.contains("indefinite"), "{indefinite}");

    let non_minimal = parse_certificate(&[0x30, 0x81, 0x01, 0x00]).unwrap_err();
    assert!(non_minimal.contains("non-minimal"), "{non_minimal}");

    let truncated_length = parse_certificate(&[0x30, 0x82, 0x01]).unwrap_err();
    assert!(truncated_length.contains("truncated"), "{truncated_length}");

    let not_ascii_high_tag = parse_certificate(&[0x1f, 0x80, 0x01, 0x00]).unwrap_err();
    assert!(!not_ascii_high_tag.is_empty());

    assert!(validate_bit_string_content(&[8, 0x00], "test").is_err());
    assert!(validate_bit_string_content(&[1, 0x01], "test").is_err());
    assert!(validate_bit_string_content(&[], "test").is_err());
    assert!(validate_bit_string_content(&[1], "test").is_err());
    assert!(validate_bit_string_content(&[1, 0x02], "test").is_ok());

    let mut reader = DerReader::new(&[0x05, 0x00]);
    let depth_error = reader.read_tlv(MAX_DEPTH + 1).unwrap_err();
    assert!(depth_error.contains("depth"), "{depth_error}");
    let mut reader = DerReader::new(&[0x05, 0x00]);
    assert!(reader.read_tlv(MAX_DEPTH).is_ok());

    let unterminated = parse_certificate(b"-----BEGIN CERTIFICATE-----\nAAAA\n").unwrap_err();
    assert!(unterminated.contains("unterminated"), "{unterminated}");

    let bad_base64 =
        parse_certificate(b"-----BEGIN CERTIFICATE-----\n!!!!\n-----END CERTIFICATE-----\n")
            .unwrap_err();
    assert!(bad_base64.contains("base64"), "{bad_base64}");

    let stray_end = parse_certificate(b"-----END CERTIFICATE-----\n").unwrap_err();
    assert!(stray_end.contains("without matching"), "{stray_end}");

    let empty_block =
        parse_certificate(b"-----BEGIN CERTIFICATE-----\n\n-----END CERTIFICATE-----\n")
            .unwrap_err();
    assert!(empty_block.contains("empty"), "{empty_block}");

    let oversized = vec![0u8; MAX_CERT_BYTES + 1];
    let oversized_error = parse_certificate(&oversized).unwrap_err();
    assert!(oversized_error.contains("exceeds"), "{oversized_error}");
}

#[test]
fn decodes_names_times_and_oids() {
    let subject = vec![
        rdn(&[("2.5.4.6", printable("US"))]),
        rdn(&[("2.5.4.10", printable("Example"))]),
        rdn(&[
            ("2.5.4.3", utf8("example.com")),
            ("2.5.4.11", printable("Ops")),
        ]),
        rdn(&[("1.2.840.113549.1.9.1", ia5("admin@example.com"))]),
        rdn(&[("2.5.4.7", bmp("Zürich"))]),
        rdn(&[("2.5.4.8", teletex(&[b'C', 0xe9]))]),
        rdn(&[("2.5.4.5", der(0x04, &[0xde, 0xad]))]),
        rdn(&[("2.5.4.4", utf8("Doe, John"))]),
    ];
    let cert = build_cert(&[0x7f], &subject, None);
    let parsed = parse_certificate(&cert).unwrap();
    assert_eq!(
        parsed["certificates"][0]["subject"],
        "C=US, O=Example, CN=example.com+OU=Ops, emailAddress=admin@example.com, L=Zürich, ST=Cé, serialNumber=dead, surname=Doe\\, John"
    );

    assert_eq!(escape_dn_value("a,b+c"), "a\\,b\\+c");
    assert_eq!(escape_dn_value(" leading"), "\\ leading");
    assert_eq!(escape_dn_value("trailing "), "trailing\\ ");

    assert_eq!(
        decode_oid_content(&oid_content(&[1, 2, 840, 113549, 1, 1, 11])).unwrap(),
        "1.2.840.113549.1.1.11"
    );
    assert_eq!(
        decode_oid_content(&oid_content(&[2, 999, 3])).unwrap(),
        "2.999.3"
    );
    assert_eq!(decode_oid_content(&[0x2a]).unwrap(), "1.2");
    assert!(decode_oid_content(&[]).is_err());
    assert!(decode_oid_content(&[0x2a, 0x81]).is_err());
    assert!(decode_oid_content(&[0x80, 0x2a]).is_err());
    let mut overflow_oid = vec![0xff; 11];
    overflow_oid.push(0x7f);
    assert!(decode_oid_content(&overflow_oid).is_err());

    assert_eq!(
        parse_utc_time(b"490101000000Z").unwrap(),
        "2049-01-01T00:00:00Z"
    );
    assert_eq!(
        parse_utc_time(b"500101000000Z").unwrap(),
        "1950-01-01T00:00:00Z"
    );
    assert_eq!(
        parse_generalized_time(b"20500101000000.123Z").unwrap(),
        "2050-01-01T00:00:00.123Z"
    );
    assert_eq!(
        parse_generalized_time(b"20240229235959Z").unwrap(),
        "2024-02-29T23:59:59Z"
    );
    assert!(parse_utc_time(b"241301000000Z").is_err());
    assert!(parse_utc_time(b"230229000000Z").is_err());
    assert!(parse_utc_time(b"2401010000Z").is_err());
    assert!(parse_utc_time(b"240101000000+").is_err());
    assert!(parse_generalized_time(b"20500101000000.Z").is_err());
    assert_eq!(
        parse_generalized_time(b"20500101000000Z").unwrap(),
        "2050-01-01T00:00:00Z"
    );
    assert!(parse_generalized_time(b"20501301000000Z").is_err());
    assert!(parse_generalized_time(b"2050010100000Z").is_err());

    let ec_alg = seq(&[oid_str("1.2.840.10045.2.1"), oid_str("1.2.840.10045.3.1.7")]);
    let mut reader = DerReader::new(&ec_alg);
    let parsed_alg = parse_algorithm_identifier(reader.read_tlv(0).unwrap(), 0).unwrap();
    assert_eq!(parsed_alg["oid"], "1.2.840.10045.2.1");
    assert_eq!(parsed_alg["name"], "ecPublicKey");
    assert_eq!(parsed_alg["parameters"]["oid"], "1.2.840.10045.3.1.7");
    assert_eq!(parsed_alg["parameters"]["name"], "prime256v1");

    let unknown_alg = seq(&[oid_str("1.3.6.1.4.1.99999.1"), integer(&[0x2a])]);
    let mut reader = DerReader::new(&unknown_alg);
    let parsed_unknown = parse_algorithm_identifier(reader.read_tlv(0).unwrap(), 0).unwrap();
    assert_eq!(parsed_unknown["oid"], "1.3.6.1.4.1.99999.1");
    assert!(parsed_unknown.get("name").is_none());
    assert_eq!(parsed_unknown["parameters"]["integer"], "2a");

    let unknown_param = seq(&[oid_str("1.3.6.1.4.1.99999.2"), der(0x30, &[])]);
    let mut reader = DerReader::new(&unknown_param);
    let parsed_param = parse_algorithm_identifier(reader.read_tlv(0).unwrap(), 0).unwrap();
    assert_eq!(parsed_param["parameters"]["len"], 0);
    assert_eq!(
        parsed_param["parameters"]["sha256"],
        hex(&Sha256::digest([0x30u8, 0x00]))
    );
}
