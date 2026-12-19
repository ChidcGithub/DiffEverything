//! Unit tests for this module, compiled as its child through `#[path]`.
use super::*;

fn fake_tesseract(dir: &tempfile::TempDir) -> PathBuf {
    let path = dir.path().join("tesseract");
    std::fs::write(&path, b"not a real executable").unwrap();
    path
}

#[test]
fn missing_binary_is_a_clear_error() {
    let options = OcrOptions::image(
        PathBuf::from("definitely-not-tesseract"),
        None,
        "eng".to_string(),
    );
    let error = ocr_image_bytes(b"not an image", &options).unwrap_err();
    assert!(error.to_string().contains("tesseract not found"));
}

#[test]
fn missing_tessdata_directory_is_a_clear_error() {
    let dir = tempfile::tempdir().unwrap();
    let tesseract = fake_tesseract(&dir);
    let options = OcrOptions::image(
        tesseract,
        Some(dir.path().join("missing-tessdata")),
        "eng".to_string(),
    );
    let error = ocr_image_bytes(b"not an image", &options).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("OCR tessdata directory not found"),
        "{error}"
    );
}

#[test]
fn empty_or_nul_language_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let tesseract = fake_tesseract(&dir);
    for language in ["", "   ", "eng\0"] {
        let options = OcrOptions::image(tesseract.clone(), None, language.to_string());
        let error = ocr_image_bytes(b"not an image", &options).unwrap_err();
        assert!(error.to_string().contains("OCR language"), "{error}");
    }
}

#[test]
fn language_is_trimmed_and_valid_options_are_accepted() {
    let dir = tempfile::tempdir().unwrap();
    let tesseract = fake_tesseract(&dir);
    let tessdata = dir.path().join("tessdata");
    std::fs::create_dir_all(&tessdata).unwrap();
    let options = OcrOptions::image(tesseract, Some(tessdata), " eng ".to_string());
    assert_eq!(validate_ocr_options(&options).unwrap(), "eng");
}

#[test]
fn ocr_output_normalization_is_deterministic() {
    assert_eq!(
        normalize_ocr_text("  Hello world  \r\n\r\nHello OCR\r\n"),
        "Hello world\n\nHello OCR"
    );
    assert_eq!(normalize_ocr_text("a\t \r b\r\n"), "a\n b");
    assert_eq!(normalize_ocr_text(" \r\n\t\r\n"), "");
}

#[test]
fn pdf_ocr_truncation_handles_known_and_unknown_page_counts() {
    assert!(ocr_pdf_truncated(5, 1, 1));
    assert!(!ocr_pdf_truncated(1, 1, 1));
    assert!(!ocr_pdf_truncated(2, 2, 50));
    assert!(ocr_pdf_truncated(0, 5, 5));
    assert!(!ocr_pdf_truncated(0, 4, 50));
}

#[test]
fn pdf_ocr_requires_pdftoppm() {
    let dir = tempfile::tempdir().unwrap();
    let tesseract = fake_tesseract(&dir);
    let options = OcrOptions::image(tesseract, None, "eng".to_string());
    let error = ocr_pdf_text(Path::new("missing.pdf"), &options).unwrap_err();
    assert!(error.to_string().contains("requires pdftoppm"), "{error}");
}

#[test]
fn pdf_ocr_validates_render_limits_before_spawning_tools() {
    let dir = tempfile::tempdir().unwrap();
    let tesseract = fake_tesseract(&dir);
    let pdftoppm = dir.path().join("pdftoppm");
    std::fs::write(&pdftoppm, b"not a real executable").unwrap();

    let mut options = OcrOptions::image(tesseract, None, "eng".to_string());
    options.pdftoppm = Some(pdftoppm);
    options.dpi = 0;
    let error = ocr_pdf_text(Path::new("missing.pdf"), &options).unwrap_err();
    assert!(error.to_string().contains("DPI"), "{error}");

    options.dpi = 100;
    options.max_pages = 0;
    let error = ocr_pdf_text(Path::new("missing.pdf"), &options).unwrap_err();
    assert!(error.to_string().contains("max pages"), "{error}");
}
