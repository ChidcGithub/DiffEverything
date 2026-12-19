use crate::error::{DiffError, Result};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OcrOptions {
    pub tesseract: PathBuf,
    pub tessdata: Option<PathBuf>,
    pub language: String,
    /// Optional poppler renderer for scanned PDFs.
    pub pdftoppm: Option<PathBuf>,
    pub dpi: u32,
    pub max_pages: usize,
}

impl OcrOptions {
    pub fn image(tesseract: PathBuf, tessdata: Option<PathBuf>, language: String) -> Self {
        Self {
            tesseract,
            tessdata,
            language,
            pdftoppm: None,
            dpi: 100,
            max_pages: 50,
        }
    }
}

fn validate_ocr_options(options: &OcrOptions) -> Result<String> {
    if !options.tesseract.is_file() {
        return Err(DiffError::Invalid(format!(
            "tesseract not found at {}",
            options.tesseract.display()
        )));
    }
    let language = options.language.trim();
    if language.is_empty() {
        return Err(DiffError::Invalid(
            "OCR language must not be empty".to_string(),
        ));
    }
    if language.contains('\0') {
        return Err(DiffError::Invalid(
            "OCR language must not contain NUL".to_string(),
        ));
    }
    if let Some(tessdata) = &options.tessdata
        && !tessdata.is_dir()
    {
        return Err(DiffError::Invalid(format!(
            "OCR tessdata directory not found: {}",
            tessdata.display()
        )));
    }
    Ok(language.to_string())
}

pub fn ocr_image_bytes(bytes: &[u8], options: &OcrOptions) -> Result<String> {
    let language = validate_ocr_options(options)?;

    let mut command = Command::new(&options.tesseract);
    command
        .arg("stdin")
        .arg("stdout")
        .arg("-l")
        .arg(&language)
        .arg("--psm")
        .arg("6")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    if let Some(tessdata) = &options.tessdata {
        command.env("TESSDATA_PREFIX", tessdata);
    } else if let Some(parent) = options.tesseract.parent()
        && !parent.as_os_str().is_empty()
    {
        command.current_dir(parent);
    }

    let mut child = command
        .spawn()
        .map_err(|error| DiffError::Invalid(format!("cannot run tesseract: {error}")))?;

    // Feed stdin on a separate thread while `wait_with_output` drains stdout
    // and stderr. This prevents a pipe deadlock on large page images and
    // still reaps the child when tesseract closes stdin early.
    let (write_result, output) = std::thread::scope(|scope| {
        let writer = child.stdin.take().map(|mut stdin| {
            scope.spawn(move || {
                let result = stdin.write_all(bytes).and_then(|()| stdin.flush());
                drop(stdin);
                result
            })
        });
        let output = child.wait_with_output();
        let write_result = writer.map(|handle| {
            handle
                .join()
                .unwrap_or_else(|_| Err(std::io::Error::other("tesseract stdin writer panicked")))
        });
        (write_result, output)
    });
    let output =
        output.map_err(|error| DiffError::Invalid(format!("tesseract failed: {error}")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let detail = if stderr.is_empty() {
            format!("exit status {}", output.status)
        } else {
            stderr
        };
        return Err(DiffError::Invalid(format!("tesseract failed: {detail}")));
    }
    if let Some(Err(error)) = write_result {
        return Err(DiffError::Invalid(format!(
            "cannot write image to tesseract: {error}"
        )));
    }
    Ok(normalize_ocr_text(&String::from_utf8_lossy(&output.stdout)))
}

fn normalize_ocr_text(text: &str) -> String {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let joined = normalized
        .lines()
        .map(str::trim_end)
        .collect::<Vec<_>>()
        .join("\n");
    joined.trim().to_string()
}

/// Render a PDF with poppler and OCR every page. This is the fallback for
/// scanned PDFs that have no text layer. The boolean reports whether later
/// pages were skipped by `options.max_pages`, so callers can mark the
/// comparison incomplete instead of treating the visible pages as the whole
/// document.
pub fn ocr_pdf_text(pdf: &Path, options: &OcrOptions) -> Result<(String, bool)> {
    let pdftoppm = options.pdftoppm.as_ref().ok_or_else(|| {
        DiffError::Invalid(
            "PDF OCR requires pdftoppm; install poppler or pass --pdftoppm".to_string(),
        )
    })?;
    crate::pdf_visual::validate_render_limits(options.dpi, options.max_pages)?;
    // Fail fast on missing OCR tools/options before invoking poppler.
    validate_ocr_options(options)?;

    let temp_dir = tempfile::Builder::new()
        .prefix("diff-everything-ocr-")
        .tempdir()
        .map_err(|error| {
            DiffError::Invalid(format!("cannot create OCR temp directory: {error}"))
        })?;
    let total_pages = crate::pdf_visual::pdf_page_count(pdf).unwrap_or(0);
    let pages = crate::pdf_visual::render_pdf_pages(
        pdf,
        temp_dir.path(),
        pdftoppm,
        options.dpi,
        options.max_pages,
    )?;
    if pages.is_empty() {
        return Err(DiffError::Invalid(format!(
            "no pages rendered from {}",
            pdf.display()
        )));
    }
    let truncated = ocr_pdf_truncated(total_pages, pages.len(), options.max_pages);
    let mut out = String::new();
    for (index, page) in pages.iter().enumerate() {
        let bytes = std::fs::read(page)?;
        let text = ocr_image_bytes(&bytes, options)?;
        if !text.trim().is_empty() {
            out.push_str(&format!("# Page {}\n{}\n\n", index + 1, text.trim()));
        }
    }
    Ok((out.trim_end().to_string(), truncated))
}

fn ocr_pdf_truncated(total_pages: usize, rendered_pages: usize, max_pages: usize) -> bool {
    if total_pages > 0 {
        total_pages > rendered_pages
    } else {
        // If lopdf cannot report a page count, hitting the cap still means
        // later pages may have been skipped.
        rendered_pages >= max_pages
    }
}

#[cfg(test)]
#[path = "../tests/unit/ocr.rs"]
mod tests;
