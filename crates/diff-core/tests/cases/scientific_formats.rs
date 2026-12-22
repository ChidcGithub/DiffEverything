use diff_core::model::{DiffBody, DiffStatus};
use diff_core::{DiffEngine, DiffOptions};
use std::path::Path;

fn engine() -> DiffEngine {
    DiffEngine::new(DiffOptions::default())
}

fn lazy_engine() -> DiffEngine {
    let mut options = DiffOptions::default();
    options.lazy = true;
    options.jobs = 1;
    DiffEngine::new(options)
}

fn put_u16(out: &mut Vec<u8>, value: u16) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn put_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn dicom_element(group: u16, element: u16, vr: &str, value: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    put_u16(&mut out, group);
    put_u16(&mut out, element);
    out.extend_from_slice(vr.as_bytes());
    if matches!(
        vr,
        "OB" | "OD" | "OF" | "OL" | "OV" | "OW" | "SQ" | "SV" | "UC" | "UN" | "UR" | "UT" | "UV"
    ) {
        out.extend_from_slice(&[0, 0]);
        put_u32(&mut out, value.len() as u32);
    } else {
        put_u16(&mut out, value.len() as u16);
    }
    out.extend_from_slice(value);
    out
}

fn build_dicom(patient: &str, pixels: &[u8]) -> Vec<u8> {
    let mut bytes = vec![0u8; 128];
    bytes.extend_from_slice(b"DICM");
    let ts = b"1.2.840.10008.1.2.1\0";
    bytes.extend_from_slice(&dicom_element(0x0002, 0x0010, "UI", ts));
    bytes.extend_from_slice(&dicom_element(
        0x0008,
        0x0016,
        "UI",
        b"1.2.840.10008.5.1.4.1.1.2\0",
    ));
    bytes.extend_from_slice(&dicom_element(0x0008, 0x0060, "CS", b"CT"));
    bytes.extend_from_slice(&dicom_element(0x0010, 0x0010, "PN", patient.as_bytes()));
    bytes.extend_from_slice(&dicom_element(0x0028, 0x0010, "US", &2u16.to_le_bytes()));
    bytes.extend_from_slice(&dicom_element(0x0028, 0x0011, "US", &2u16.to_le_bytes()));
    bytes.extend_from_slice(&dicom_element(0x0028, 0x0100, "US", &8u16.to_le_bytes()));
    bytes.extend_from_slice(&dicom_element(0x0028, 0x0103, "US", &0u16.to_le_bytes()));
    bytes.extend_from_slice(&dicom_element(0x7FE0, 0x0010, "OW", pixels));
    bytes
}

fn fits_card(keyword: &str, value: &str) -> [u8; 80] {
    let mut card = [b' '; 80];
    let kw = keyword.as_bytes();
    let len = kw.len().min(8);
    card[..len].copy_from_slice(&kw[..len]);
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
    card
}

fn build_fits(object: &str, data: &[i16]) -> Vec<u8> {
    let mut header = Vec::new();
    let cards = [
        fits_card("SIMPLE", "T"),
        fits_card("BITPIX", "16"),
        fits_card("NAXIS", "2"),
        fits_card("NAXIS1", "2"),
        fits_card("NAXIS2", "2"),
        fits_card("EXTEND", "T"),
        fits_card("OBJECT", &format!("'{object}'")),
    ];
    for card in cards {
        header.extend_from_slice(&card);
    }
    let mut end = [b' '; 80];
    end[..3].copy_from_slice(b"END");
    header.extend_from_slice(&end);
    let remainder = header.len() % 2880;
    if remainder != 0 {
        header.resize(header.len() + (2880 - remainder), b' ');
    }
    let mut bytes = header;
    for value in data {
        bytes.extend_from_slice(&value.to_be_bytes());
    }
    let remainder = (bytes.len()) % 2880;
    if remainder != 0 {
        bytes.resize(bytes.len() + (2880 - remainder), 0);
    }
    bytes
}

fn mat_sub_element(mdtype: u32, data: &[u8]) -> Vec<u8> {
    if data.len() <= 4 {
        let mut out = Vec::new();
        put_u32(&mut out, ((data.len() as u32) << 16) | mdtype);
        let mut padded = [0u8; 4];
        padded[..data.len()].copy_from_slice(data);
        out.extend_from_slice(&padded);
        return out;
    }
    let mut out = Vec::new();
    put_u32(&mut out, mdtype);
    put_u32(&mut out, data.len() as u32);
    out.extend_from_slice(data);
    let remainder = data.len() % 8;
    if remainder != 0 {
        out.resize(out.len() + (8 - remainder), 0);
    }
    out
}

fn build_mat_v5(values: &[f64]) -> Vec<u8> {
    let mut header = vec![0u8; 128];
    let description = b"MATLAB 5.0 MAT-file, Platform: integration test";
    header[..description.len()].copy_from_slice(description);
    header[124..126].copy_from_slice(&0x0100u16.to_le_bytes());
    header[126..128].copy_from_slice(b"IM");
    let mut content = Vec::new();
    let mut flags = Vec::new();
    put_u32(&mut flags, 6);
    put_u32(&mut flags, 0);
    content.extend_from_slice(&mat_sub_element(6, &flags));
    let mut dims = Vec::new();
    put_u32(&mut dims, 1);
    put_u32(&mut dims, values.len() as u32);
    content.extend_from_slice(&mat_sub_element(5, &dims));
    content.extend_from_slice(&mat_sub_element(1, b"a"));
    let mut data = Vec::new();
    for value in values {
        data.extend_from_slice(&value.to_le_bytes());
    }
    content.extend_from_slice(&mat_sub_element(9, &data));
    header.push(14);
    header.push(0);
    header.push(0);
    header.push(0);
    let len = content.len() as u32;
    put_u32(&mut header, len);
    header.extend_from_slice(&content);
    header
}

fn write(dir: &Path, name: &str, bytes: &[u8]) -> std::path::PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, bytes).expect("write fixture");
    path
}

struct SemanticCase {
    stem: &'static str,
    old: Vec<u8>,
    new: Vec<u8>,
    format: &'static str,
    paths: Vec<&'static str>,
}

#[test]
fn compares_dicom_fits_and_matlab_semantically() {
    let dir = tempfile::tempdir().expect("tempdir");
    let cases = vec![
        SemanticCase {
            stem: "dicom",
            old: build_dicom("Old^Patient", &[0, 1, 2, 3]),
            new: build_dicom("New^Patient", &[0, 1, 2, 4]),
            format: "dicom",
            paths: vec!["$.metadata.patient_name", "$.pixel_data.sha256"],
        },
        SemanticCase {
            stem: "fits",
            old: build_fits("Old Object", &[1, 2, 3, 4]),
            new: build_fits("New Object", &[1, 2, 3, 5]),
            format: "fits",
            paths: vec!["$.hdus[0].keyword_map.OBJECT", "$.hdus[0].data_sha256"],
        },
        SemanticCase {
            stem: "matlab",
            old: build_mat_v5(&[1.0, 2.0, 3.0]),
            new: build_mat_v5(&[1.0, 2.5, 3.0]),
            format: "matlab",
            paths: vec!["$.variables.a.values[1]"],
        },
    ];
    for case in cases {
        let stem = case.stem;
        let expected_format = case.format;
        let extension = match expected_format {
            "dicom" => "dcm",
            "fits" => "fits",
            _ => "mat",
        };
        let old = write(dir.path(), &format!("{stem}-old.{extension}"), &case.old);
        let new = write(dir.path(), &format!("{stem}-new.{extension}"), &case.new);
        let report = engine().compare(&old, &new).expect("compare");
        assert_eq!(report.status, DiffStatus::Different, "{stem}");
        assert!(
            report.warnings.is_empty(),
            "{stem} warnings: {:?}",
            report.warnings
        );
        match &report.root.body {
            DiffBody::Structured(diff) => {
                assert_eq!(diff.format, expected_format, "{stem}");
                for path in &case.paths {
                    assert!(
                        diff.changes.iter().any(|change| change.path == *path),
                        "{stem} missing {path}: {:?}",
                        diff.changes.iter().map(|c| &c.path).collect::<Vec<_>>()
                    );
                }
            }
            other => panic!("{stem}: expected structured diff, got {other:?}"),
        }
        let equal = engine().compare(&old, &old).expect("equal compare");
        assert_eq!(equal.status, DiffStatus::Equal, "{stem} self compare");
    }
}

#[test]
fn scientific_formats_work_in_lazy_mode() {
    let dir = tempfile::tempdir().expect("tempdir");
    let cases = [
        (
            "dicom",
            build_dicom("Old^Patient", &[0, 1, 2, 3]),
            build_dicom("New^Patient", &[0, 1, 2, 4]),
            "dicom",
        ),
        (
            "fits",
            build_fits("Old Object", &[1, 2, 3, 4]),
            build_fits("New Object", &[1, 2, 3, 5]),
            "fits",
        ),
        (
            "matlab",
            build_mat_v5(&[1.0, 2.0, 3.0]),
            build_mat_v5(&[1.0, 2.5, 3.0]),
            "matlab",
        ),
    ];
    for (stem, old_bytes, new_bytes, expected_format) in cases {
        let extension = match expected_format {
            "dicom" => "dcm",
            "fits" => "fits",
            _ => "mat",
        };
        let old = write(
            dir.path(),
            &format!("lazy-{stem}-old.{extension}"),
            &old_bytes,
        );
        let new = write(
            dir.path(),
            &format!("lazy-{stem}-new.{extension}"),
            &new_bytes,
        );
        let report = lazy_engine().compare(&old, &new).expect("lazy compare");
        assert_eq!(report.status, DiffStatus::Different, "{stem}");
        assert!(
            report.warnings.is_empty(),
            "{stem} lazy warnings: {:?}",
            report.warnings
        );
        match &report.root.body {
            DiffBody::Structured(diff) => assert_eq!(diff.format, expected_format, "{stem}"),
            other => panic!("{stem}: expected structured lazy diff, got {other:?}"),
        }
        let equal = lazy_engine().compare(&old, &old).expect("lazy equal");
        assert_eq!(equal.status, DiffStatus::Equal, "{stem} lazy equal");
    }
}

#[test]
fn malformed_scientific_formats_fall_back_to_binary() {
    let dir = tempfile::tempdir().expect("tempdir");

    // DICOM with Part 10 magic but a truncated pixel-data element.
    let mut dicom_old = vec![0u8; 128];
    dicom_old.extend_from_slice(b"DICM");
    let mut element = Vec::new();
    put_u16(&mut element, 0x7FE0);
    put_u16(&mut element, 0x0010);
    element.extend_from_slice(b"OW");
    element.extend_from_slice(&[0, 0]);
    put_u32(&mut element, 100);
    element.extend_from_slice(&[1, 2, 3, 4]);
    dicom_old.extend_from_slice(&element);
    let mut dicom_new = dicom_old.clone();
    let last = dicom_new.len() - 1;
    dicom_new[last] = 9;

    // FITS with a valid primary header but truncated data.
    let mut fits_old = Vec::new();
    for card in [
        fits_card("SIMPLE", "T"),
        fits_card("BITPIX", "16"),
        fits_card("NAXIS", "2"),
        fits_card("NAXIS1", "2"),
        fits_card("NAXIS2", "2"),
    ] {
        fits_old.extend_from_slice(&card);
    }
    let mut end = [b' '; 80];
    end[..3].copy_from_slice(b"END");
    fits_old.extend_from_slice(&end);
    fits_old.resize(2880, b' ');
    fits_old.extend_from_slice(&[0, 1, 0]);
    let mut fits_new = fits_old.clone();
    let last = fits_new.len() - 1;
    fits_new[last] = 9;

    // MATLAB v5 header followed by a truncated miMATRIX element.
    let mut mat_old = vec![0u8; 128];
    mat_old[..19].copy_from_slice(b"MATLAB 5.0 MAT-file");
    mat_old[124..126].copy_from_slice(&0x0100u16.to_le_bytes());
    mat_old[126..128].copy_from_slice(b"IM");
    mat_old.extend_from_slice(&[14, 0, 0, 0, 80, 0, 0, 0, 1, 2, 3, 4]);
    let mut mat_new = mat_old.clone();
    let last = mat_new.len() - 1;
    mat_new[last] = 9;

    for (name, extension, old_bytes, new_bytes) in [
        ("dicom", "dcm", dicom_old, dicom_new),
        ("fits", "fits", fits_old, fits_new),
        ("matlab", "mat", mat_old, mat_new),
    ] {
        let old = write(
            dir.path(),
            &format!("bad-{name}-old.{extension}"),
            &old_bytes,
        );
        let new = write(
            dir.path(),
            &format!("bad-{name}-new.{extension}"),
            &new_bytes,
        );
        let report = engine().compare(&old, &new).expect("malformed compare");
        assert_eq!(report.status, DiffStatus::Different, "{name}");
        assert!(
            report
                .warnings
                .iter()
                .any(|warning| warning.contains("falling back to binary diff")),
            "{name} warnings: {:?}",
            report.warnings
        );
        assert!(
            matches!(report.root.body, DiffBody::Binary(_)),
            "{name}: expected binary fallback, got {:?}",
            report.root.body
        );
    }
}
