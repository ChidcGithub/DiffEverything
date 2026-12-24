use super::*;
use std::io::Read;

#[test]
fn generates_small_official_artifact_shapes() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_text_pair(root, "text", 200, 2, None).unwrap();
    assert!(
        fs::read_to_string(root.join("text/right.txt"))
            .unwrap()
            .contains("changed 000199")
    );
    write_text_pair(root, "insert", 10, 0, Some(5)).unwrap();
    assert_eq!(
        fs::read_to_string(root.join("insert/right.txt"))
            .unwrap()
            .lines()
            .nth(5),
        Some("inserted line")
    );
    write_json_pair(root, "json", 10).unwrap();
    assert!(
        fs::read_to_string(root.join("json/left.json"))
            .unwrap()
            .starts_with("[{\"id\":0,\"name\":\"record-0\"")
    );
    write_directory_pair(root, "dir", 6, 2, 2).unwrap();
    assert!(root.join("dir/right/renamed-00005.txt").is_file());
    assert!(root.join("dir/right/file-00003.txt").is_file());
    write_zip_pair(root, "zip", 3, 1).unwrap();
    let mut archive = zip::ZipArchive::new(File::open(root.join("zip/left.zip")).unwrap()).unwrap();
    assert_eq!(archive.len(), 3);
    let mut data = String::new();
    archive
        .by_name("dir/00000.txt")
        .unwrap()
        .read_to_string(&mut data)
        .unwrap();
    assert!(data.contains("entry 00000 content line"));
    write_tar_pair(root, "tar", 3, 1).unwrap();
    let mut archive = tar::Archive::new(File::open(root.join("tar/left.tar")).unwrap());
    assert_eq!(archive.entries().unwrap().count(), 3);
    write_pdf_pair(root, "pdf", 2).unwrap();
    let right_pdf = fs::read(root.join("pdf/right.pdf")).unwrap();
    assert!(right_pdf.starts_with(b"%PDF-1.4\n"));
    assert!(String::from_utf8_lossy(&right_pdf).contains("Changed benchmark page 2"));
    write_docx_pair(root, "docx", 4).unwrap();
    assert!(
        fs::read(root.join("docx/left.docx"))
            .unwrap()
            .starts_with(b"PK")
    );
    write_docx_multipart_pair(root, "docx-multi", 4, 2).unwrap();
    assert!(
        fs::read(root.join("docx-multi/right.docx"))
            .unwrap()
            .starts_with(b"PK")
    );
    write_odt_multipart_pair(root, "odt-multi", 4, 2).unwrap();
    assert!(
        fs::read(root.join("odt-multi/right.odt"))
            .unwrap()
            .starts_with(b"PK")
    );
    write_pptx_pair(root, "pptx", 3).unwrap();
    assert!(
        fs::read(root.join("pptx/left.pptx"))
            .unwrap()
            .starts_with(b"PK")
    );
    write_xlsx_pair(root, "xlsx", 2).unwrap();
    assert!(
        fs::read(root.join("xlsx/left.xlsx"))
            .unwrap()
            .starts_with(b"PK")
    );
}

#[test]
fn has_all_cases_requires_every_pair() {
    let dir = tempfile::tempdir().unwrap();
    assert!(!has_all_cases(dir.path()));
    for case in BENCH_CASES {
        let left = dir.path().join(case.left);
        let right = dir.path().join(case.right);
        if let Some(parent) = left.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        if case.name == "directory-10k" {
            fs::create_dir_all(left).unwrap();
            fs::create_dir_all(right).unwrap();
        } else {
            fs::write(left, b"left").unwrap();
            fs::write(right, b"right").unwrap();
        }
    }
    assert!(has_all_cases(dir.path()));
}
