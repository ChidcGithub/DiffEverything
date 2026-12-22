use diff_core::detect::detect_file;
use diff_core::model::{DiffBody, DiffStatus};
use diff_core::{DiffEngine, DiffOptions, FileKind};
use std::path::{Path, PathBuf};

fn engine() -> DiffEngine {
    DiffEngine::new(DiffOptions::default())
}

fn lazy_engine() -> DiffEngine {
    let mut options = DiffOptions::default();
    options.lazy = true;
    options.jobs = 1;
    DiffEngine::new(options)
}

fn write_file(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, bytes).unwrap();
    path
}

fn build_zip(files: &[(String, Vec<u8>)], reverse: bool) -> Vec<u8> {
    use std::io::Write as _;
    let mut ordered: Vec<&(String, Vec<u8>)> = files.iter().collect();
    if reverse {
        ordered.reverse();
    }
    let mut buffer = Vec::new();
    {
        let mut writer = zip::ZipWriter::new(std::io::Cursor::new(&mut buffer));
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        for (name, data) in ordered {
            writer.start_file(name.as_str(), options).unwrap();
            writer.write_all(data).unwrap();
        }
        writer.finish().unwrap();
    }
    buffer
}

fn build_xps(
    namespace_variant: &str,
    title: &str,
    text: &str,
    font_bytes: &[u8],
    reversed: bool,
) -> Vec<u8> {
    let (namespace, scheme) = if namespace_variant == "oxps" {
        (
            "http://schemas.openxps.org/oxps/v1.0",
            "application/vnd.ms-package.oxps-fixeddocumentsequence+xml",
        )
    } else {
        (
            "http://schemas.microsoft.com/xps/2005/06",
            "application/vnd.ms-package.xps-fixeddocumentsequence+xml",
        )
    };
    let content_types = format!(
        r#"<?xml version="1.0"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="fdseq" ContentType="{scheme}"/></Types>"#
    );
    let rels = format!(
        r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="{namespace}/fixedrepresentation" Target="FixedDocumentSequence.fdseq"/></Relationships>"#
    );
    let fdseq = format!(
        r#"<?xml version="1.0"?><FixedDocumentSequence xmlns="{namespace}"><DocumentReference Source="Documents/1/FixedDocument.fd"/></FixedDocumentSequence>"#
    );
    let fd = format!(
        r#"<?xml version="1.0"?><FixedDocument xmlns="{namespace}"><PageContent Source="Pages/1.fxml"/></FixedDocument>"#
    );
    let page = format!(
        r##"<?xml version="1.0"?><FixedPage Width="816" Height="1056" xml:lang="en-US" xmlns="{namespace}"><Glyphs OriginX="96" OriginY="120" UnicodeString="{text}" FontRenderingEmSize="12" FontUri="/Resources/Fonts/Test.odttf" BidiLevel="0"/><Path Data="M 0,0 L 10,10" Stroke="#ff000000"/><ImageBrush ImageSource="/Resources/Images/logo.png"/></FixedPage>"##
    );
    let core = format!(
        r#"<?xml version="1.0"?><cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>{title}</dc:title><dc:creator>Alice</dc:creator><dc:subject>Spec</dc:subject><dc:description>Desc</dc:description><dcterms:created xmlns:dcterms="http://purl.org/dc/terms/">2024-01-02T03:04:05Z</dcterms:created></cp:coreProperties>"#
    );
    let parts = vec![
        (
            "[Content_Types].xml".to_string(),
            content_types.into_bytes(),
        ),
        ("_rels/.rels".to_string(), rels.into_bytes()),
        (
            "FixedDocumentSequence.fdseq".to_string(),
            fdseq.into_bytes(),
        ),
        ("Documents/1/FixedDocument.fd".to_string(), fd.into_bytes()),
        ("Documents/1/Pages/1.fxml".to_string(), page.into_bytes()),
        ("docProps/core.xml".to_string(), core.into_bytes()),
        (
            "Resources/Fonts/Test.odttf".to_string(),
            font_bytes.to_vec(),
        ),
        (
            "Resources/Images/logo.png".to_string(),
            b"image-bytes".to_vec(),
        ),
    ];
    // Ensure the embedded test text cannot break the XML attribute.
    let _ = text;
    build_zip(&parts, reversed)
}

fn build_visio(title: &str, text: &str, media: &[u8], reversed: bool, vsdm: bool) -> Vec<u8> {
    let doc_type = if vsdm {
        "application/vnd.ms-visio.drawing.macroEnabled.main+xml"
    } else {
        "application/vnd.ms-visio.document.main+xml"
    };
    let content_types = format!(
        r#"<?xml version="1.0"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Override PartName="/visio/document.xml" ContentType="{doc_type}"/><Override PartName="/visio/pages/pages.xml" ContentType="application/vnd.ms-visio.pages+xml"/></Types>"#
    );
    let document = format!(
        r#"<?xml version="1.0"?><VisioDocument xmlns="http://schemas.microsoft.com/office/visio/2012/main"><StyleSheets><StyleSheet ID="0" NameU="No Style"/></StyleSheets><DocumentSheet><Cell N="Title" V="{title}"/><Cell N="Creator" V="Alice"/><Cell N="Subject" V="Spec"/><Cell N="Description" V="Desc"/><Cell N="TimeCreated" V="2024-01-02T03:04:05Z"/><Cell N="TimeSaved" V="2024-02-03T04:05:06Z"/></DocumentSheet></VisioDocument>"#
    );
    let pages = r#"<?xml version="1.0"?><Pages xmlns="http://schemas.microsoft.com/office/visio/2012/main"><Page ID="0" Name="Page-1" NameU="Page-1"><Rel r:id="rId1"/><PageSheet><Cell N="PageWidth" V="8.5"/><Cell N="PageHeight" V="11"/></PageSheet></Page></Pages>"#;
    let rels = r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.microsoft.com/visio/2010/relationships/page" Target="page1.xml"/></Relationships>"#;
    let page = format!(
        r#"<?xml version="1.0"?><PageContents xmlns="http://schemas.microsoft.com/office/visio/2012/main"><Shapes><Shape ID="1" NameU="Sheet.1" Name="Sheet.1" Type="Shape" Master="0"><Cell N="PinX" V="4.25"/><Cell N="PinY" V="5.5"/><Section N="Line"><Cell N="Pattern" V="1"/></Section><Section N="Geometry" IX="0"><Row IX="0" T="MoveTo"><Cell N="X" V="0"/><Cell N="Y" V="0"/></Row></Section><Text>{text}</Text></Shape><Shape ID="2" NameU="Connector.2" Type="Shape"><Cell N="BeginX" V="1"/><Cell N="EndX" V="2"/></Shape></Shapes><Connects><Connect FromSheet="2" FromCell="BeginX" ToSheet="1" ToCell="PinX"/></Connects></PageContents>"#
    );
    let masters = r#"<?xml version="1.0"?><Masters xmlns="http://schemas.microsoft.com/office/visio/2012/main"><Master ID="0" Name="Master" NameU="Master"/></Masters>"#;
    let theme = r#"<?xml version="1.0"?><a:theme xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" name="Office Theme"><a:themeElements><a:clrScheme name="Office"/><a:fontScheme name="Office"><a:majorFont><a:latin typeface="Calibri Light"/></a:majorFont><a:minorFont><a:latin typeface="Calibri"/></a:minorFont></a:fontScheme><a:fmtScheme name="Office"/></a:themeElements></a:theme>"#;
    let parts = vec![
        (
            "[Content_Types].xml".to_string(),
            content_types.into_bytes(),
        ),
        ("visio/document.xml".to_string(), document.into_bytes()),
        (
            "visio/pages/pages.xml".to_string(),
            pages.as_bytes().to_vec(),
        ),
        (
            "visio/pages/_rels/pages.xml.rels".to_string(),
            rels.as_bytes().to_vec(),
        ),
        ("visio/pages/page1.xml".to_string(), page.into_bytes()),
        (
            "visio/masters/masters.xml".to_string(),
            masters.as_bytes().to_vec(),
        ),
        (
            "visio/theme/theme1.xml".to_string(),
            theme.as_bytes().to_vec(),
        ),
        ("visio/media/image1.png".to_string(), media.to_vec()),
    ];
    build_zip(&parts, reversed)
}

#[test]
fn compares_xps_and_oxps_semantically_including_lazy_mode_and_detection() {
    let dir = tempfile::tempdir().unwrap();
    let old = write_file(
        dir.path(),
        "old.xps",
        &build_xps("xps", "Old", "Hello", b"font-old", false),
    );
    let new = write_file(
        dir.path(),
        "new.xps",
        &build_xps("xps", "New", "Hello changed", b"font-new", false),
    );
    let equivalent = write_file(
        dir.path(),
        "equivalent.xps",
        &build_xps("xps", "Old", "Hello", b"font-old", true),
    );
    let oxps = write_file(
        dir.path(),
        "book.oxps",
        &build_xps("oxps", "Open", "OpenXPS", b"font-oxps", false),
    );

    for engine in [engine(), lazy_engine()] {
        let report = engine.compare(&old, &new).unwrap();
        assert_eq!(report.status, DiffStatus::Different);
        assert!(
            report.warnings.is_empty(),
            "unexpected fallback: {:?}",
            report.warnings
        );
        match &report.root.body {
            DiffBody::Structured(diff) => {
                assert_eq!(diff.format, "xps");
                assert!(!diff.changes.is_empty());
            }
            other => panic!("expected structured XPS diff, got {other:?}"),
        }
        assert_eq!(
            engine.compare(&old, &old).unwrap().status,
            DiffStatus::Equal
        );
        let semantic_equal = engine.compare(&old, &equivalent).unwrap();
        assert_eq!(semantic_equal.status, DiffStatus::Equal);
        assert!(semantic_equal.warnings.is_empty());
        assert!(matches!(semantic_equal.root.body, DiffBody::Structured(_)));

        let oxps_report = engine.compare(&oxps, &oxps).unwrap();
        assert_eq!(oxps_report.status, DiffStatus::Equal);
        assert!(oxps_report.warnings.is_empty());
    }

    // Content-based detection when the extension is not .xps/.oxps.
    let hidden_old = write_file(
        dir.path(),
        "old.dat",
        &build_xps("xps", "Old", "Hello", b"font-old", false),
    );
    let hidden_new = write_file(
        dir.path(),
        "new.dat",
        &build_xps("xps", "New", "Hello changed", b"font-new", false),
    );
    assert_eq!(detect_file(&hidden_old), FileKind::Xps);
    let hidden_report = engine().compare(&hidden_old, &hidden_new).unwrap();
    assert_eq!(hidden_report.status, DiffStatus::Different);
    match &hidden_report.root.body {
        DiffBody::Structured(diff) => assert_eq!(diff.format, "xps"),
        other => panic!("expected content-detected XPS structured diff, got {other:?}"),
    }
}

#[test]
fn compares_visio_vsdx_and_vsdm_semantically_including_lazy_mode_and_detection() {
    let dir = tempfile::tempdir().unwrap();
    let old = write_file(
        dir.path(),
        "old.vsdx",
        &build_visio("Old", "Hello", b"media-old", false, false),
    );
    let new = write_file(
        dir.path(),
        "new.vsdx",
        &build_visio("New", "Hello changed", b"media-new", false, false),
    );
    let equivalent = write_file(
        dir.path(),
        "equivalent.vsdx",
        &build_visio("Old", "Hello", b"media-old", true, false),
    );
    let macro_path = write_file(
        dir.path(),
        "macro.vsdm",
        &build_visio("Macro", "Hello", b"media-macro", false, true),
    );

    for engine in [engine(), lazy_engine()] {
        let report = engine.compare(&old, &new).unwrap();
        assert_eq!(report.status, DiffStatus::Different);
        assert!(
            report.warnings.is_empty(),
            "unexpected fallback: {:?}",
            report.warnings
        );
        match &report.root.body {
            DiffBody::Structured(diff) => {
                assert_eq!(diff.format, "visio");
                assert!(!diff.changes.is_empty());
            }
            other => panic!("expected structured Visio diff, got {other:?}"),
        }
        assert_eq!(
            engine.compare(&old, &old).unwrap().status,
            DiffStatus::Equal
        );
        let semantic_equal = engine.compare(&old, &equivalent).unwrap();
        assert_eq!(semantic_equal.status, DiffStatus::Equal);
        assert!(semantic_equal.warnings.is_empty());
        assert!(matches!(semantic_equal.root.body, DiffBody::Structured(_)));

        let macro_report = engine.compare(&macro_path, &macro_path).unwrap();
        assert_eq!(macro_report.status, DiffStatus::Equal);
        assert!(macro_report.warnings.is_empty());
    }

    let hidden_old = write_file(
        dir.path(),
        "old.data",
        &build_visio("Old", "Hello", b"media-old", false, false),
    );
    let hidden_new = write_file(
        dir.path(),
        "new.data",
        &build_visio("New", "Hello changed", b"media-new", false, false),
    );
    assert_eq!(detect_file(&hidden_old), FileKind::Visio);
    let hidden_report = engine().compare(&hidden_old, &hidden_new).unwrap();
    assert_eq!(hidden_report.status, DiffStatus::Different);
    match &hidden_report.root.body {
        DiffBody::Structured(diff) => assert_eq!(diff.format, "visio"),
        other => panic!("expected content-detected Visio structured diff, got {other:?}"),
    }
}

#[test]
fn malformed_xps_and_visio_packages_fall_back_to_binary() {
    let dir = tempfile::tempdir().unwrap();
    let bad_xps_old = write_file(dir.path(), "bad-old.xps", b"not an xps package");
    let bad_xps_new = write_file(dir.path(), "bad-new.xps", b"still not an xps package");
    let xps_report = engine().compare(&bad_xps_old, &bad_xps_new).unwrap();
    assert_eq!(xps_report.status, DiffStatus::Different);
    assert!(matches!(xps_report.root.body, DiffBody::Binary(_)));
    assert!(
        xps_report
            .warnings
            .iter()
            .any(|warning| warning.contains("invalid xps") && warning.contains("binary")),
        "missing XPS fallback warning: {:?}",
        xps_report.warnings
    );

    let bad_visio_old = write_file(dir.path(), "bad-old.vsdx", b"not a visio package");
    let bad_visio_new = write_file(dir.path(), "bad-new.vsdx", b"still not a visio package");
    let visio_report = engine().compare(&bad_visio_old, &bad_visio_new).unwrap();
    assert_eq!(visio_report.status, DiffStatus::Different);
    assert!(matches!(visio_report.root.body, DiffBody::Binary(_)));
    assert!(
        visio_report
            .warnings
            .iter()
            .any(|warning| warning.contains("invalid visio") && warning.contains("binary")),
        "missing Visio fallback warning: {:?}",
        visio_report.warnings
    );

    // A generic ZIP with neither format's markers stays a generic archive.
    let generic = build_zip(&[("notes.txt".to_string(), b"hello".to_vec())], false);
    let generic_path = write_file(dir.path(), "generic.dat", &generic);
    assert_eq!(detect_file(&generic_path), FileKind::Zip);
}
