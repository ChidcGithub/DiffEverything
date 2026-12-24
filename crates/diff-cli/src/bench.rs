use anyhow::{Context, Result, bail};
use std::fs::{self, File};
use std::io::{BufWriter, Cursor, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;
use tempfile::TempDir;

const BENCH_CASES: &[BenchCase] = &[
    BenchCase {
        name: "text-prefix",
        left: "text-prefix/left.txt",
        right: "text-prefix/right.txt",
    },
    BenchCase {
        name: "text-prefix-large",
        left: "text-prefix-large/left.txt",
        right: "text-prefix-large/right.txt",
    },
    BenchCase {
        name: "text-insert",
        left: "text-insert/left.txt",
        right: "text-insert/right.txt",
    },
    BenchCase {
        name: "json-large",
        left: "json-large/left.json",
        right: "json-large/right.json",
    },
    BenchCase {
        name: "directory-10k",
        left: "directory-10k/left",
        right: "directory-10k/right",
    },
    BenchCase {
        name: "zip-10k",
        left: "zip-10k/left.zip",
        right: "zip-10k/right.zip",
    },
    BenchCase {
        name: "tar-10k",
        left: "tar-10k/left.tar",
        right: "tar-10k/right.tar",
    },
    BenchCase {
        name: "pdf-1000",
        left: "pdf-1000/left.pdf",
        right: "pdf-1000/right.pdf",
    },
    BenchCase {
        name: "docx-1000",
        left: "docx-1000/left.docx",
        right: "docx-1000/right.docx",
    },
    BenchCase {
        name: "docx-multipart",
        left: "docx-multipart/left.docx",
        right: "docx-multipart/right.docx",
    },
    BenchCase {
        name: "odt-multipart",
        left: "odt-multipart/left.odt",
        right: "odt-multipart/right.odt",
    },
    BenchCase {
        name: "pptx-500",
        left: "pptx-500/left.pptx",
        right: "pptx-500/right.pptx",
    },
    BenchCase {
        name: "xlsx-100",
        left: "xlsx-100/left.xlsx",
        right: "xlsx-100/right.xlsx",
    },
];

struct BenchCase {
    name: &'static str,
    left: &'static str,
    right: &'static str,
}

struct BenchRow {
    name: &'static str,
    ms: f64,
    expanded_mb: f64,
}

pub fn run() -> Result<String> {
    let (corpus, _temp) = resolve_corpus()?;
    let exe = std::env::current_exe().context("could not resolve the current executable")?;
    let report_dir = tempfile::Builder::new()
        .prefix("diff-everything-bench-reports-")
        .tempdir()
        .context("could not create benchmark report directory")?;
    let mut rows = Vec::with_capacity(BENCH_CASES.len());
    for case in BENCH_CASES {
        let left = corpus.join(case.left);
        let right = corpus.join(case.right);
        let report = report_dir.path().join(format!("{}.json", case.name));
        let row = measure_case(&exe, case, &left, &right, &report)?;
        rows.push(row);
    }
    Ok(render(&corpus, &rows))
}

fn resolve_corpus() -> Result<(PathBuf, Option<TempDir>)> {
    if let Some(path) =
        std::env::var_os("DIFF_EVERYTHING_BENCH_CORPUS").filter(|value| !value.is_empty())
    {
        let path = PathBuf::from(path);
        if !has_all_cases(&path) {
            bail!(
                "benchmark corpus at {} is missing one or more official cases",
                path.display()
            );
        }
        return Ok((path, None));
    }
    let local = PathBuf::from(".private/bench/corpus");
    if has_all_cases(&local) {
        return Ok((local, None));
    }
    let temp = tempfile::Builder::new()
        .prefix("diff-everything-bench-corpus-")
        .tempdir()
        .context("could not create temporary benchmark corpus directory")?;
    generate_corpus(temp.path())?;
    Ok((temp.path().to_path_buf(), Some(temp)))
}

fn has_all_cases(root: &Path) -> bool {
    BENCH_CASES
        .iter()
        .all(|case| root.join(case.left).exists() && root.join(case.right).exists())
}

fn measure_case(
    exe: &Path,
    case: &BenchCase,
    left: &Path,
    right: &Path,
    report: &Path,
) -> Result<BenchRow> {
    run_compare(exe, left, right).with_context(|| format!("warmup failed for {}", case.name))?;
    let mut best = f64::INFINITY;
    for _ in 0..5 {
        let started = Instant::now();
        run_compare(exe, left, right)
            .with_context(|| format!("benchmark run failed for {}", case.name))?;
        let elapsed = started.elapsed().as_secs_f64() * 1000.0;
        best = best.min(elapsed);
    }
    let expanded_mb = expanded_bytes(exe, left, right, report)
        .with_context(|| format!("could not read expanded_bytes for {}", case.name))?;
    Ok(BenchRow {
        name: case.name,
        ms: best,
        expanded_mb,
    })
}

fn run_compare(exe: &Path, left: &Path, right: &Path) -> Result<()> {
    let status = Command::new(exe)
        .args(["--quiet", "--jobs", "4", "--max-entries", "20000"])
        .arg(left)
        .arg(right)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .with_context(|| format!("failed to launch {}", exe.display()))?;
    if !matches!(status.code(), Some(0 | 1 | 3)) {
        bail!(
            "benchmark comparison exited with {}",
            status
                .code()
                .map_or_else(|| "unknown status".to_string(), |code| code.to_string())
        );
    }
    Ok(())
}

fn expanded_bytes(exe: &Path, left: &Path, right: &Path, report: &Path) -> Result<f64> {
    let output = Command::new(exe)
        .args(["--format", "json", "--max-entries", "20000", "--output"])
        .arg(report)
        .arg(left)
        .arg(right)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .with_context(|| format!("failed to launch {}", exe.display()))?;
    if !matches!(output.status.code(), Some(0 | 1 | 3)) {
        bail!(
            "benchmark report generation exited with {:?}: {}",
            output.status.code(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let text = fs::read_to_string(report)
        .with_context(|| format!("failed to read benchmark report {}", report.display()))?;
    let value: serde_json::Value =
        serde_json::from_str(&text).context("benchmark report is not valid JSON")?;
    let bytes = value
        .get("expanded_bytes")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    let _ = fs::remove_file(report);
    Ok(bytes as f64 / (1024.0 * 1024.0))
}

fn render(corpus: &Path, rows: &[BenchRow]) -> String {
    let mut out = String::new();
    out.push_str("DiffEverything official benchmark\n");
    out.push_str(&format!("Corpus: {}\n", corpus.display()));
    out.push_str("Flags: --quiet --jobs 4 --max-entries 20000\n");
    out.push_str("Method: best of 5 runs after one warmup per case\n\n");
    out.push_str(&format!(
        "{:<22} {:>10} {:>12}\n",
        "case", "ms", "expanded_mb"
    ));
    for row in rows {
        out.push_str(&format!(
            "{:<22} {:>10.1} {:>12.2}\n",
            row.name, row.ms, row.expanded_mb
        ));
    }
    out
}

fn generate_corpus(root: &Path) -> Result<()> {
    write_text_pair(root, "text-prefix", 200_000, 10, None)?;
    write_text_pair(root, "text-prefix-large", 2_000_000, 10, None)?;
    write_text_pair(root, "text-insert", 100_000, 0, Some(50_000))?;
    write_json_pair(root, "json-large", 50_000)?;
    write_directory_pair(root, "directory-10k", 10_000, 100, 10)?;
    write_zip_pair(root, "zip-10k", 10_000, 10)?;
    write_tar_pair(root, "tar-10k", 10_000, 10)?;
    write_pdf_pair(root, "pdf-1000", 1_000)?;
    write_docx_pair(root, "docx-1000", 1_000)?;
    write_docx_multipart_pair(root, "docx-multipart", 2_000, 80)?;
    write_odt_multipart_pair(root, "odt-multipart", 2_000, 200)?;
    write_pptx_pair(root, "pptx-500", 500)?;
    write_xlsx_pair(root, "xlsx-100", 100)?;
    Ok(())
}

fn reset_dir(root: &Path, name: &str) -> Result<PathBuf> {
    let path = root.join(name);
    if path.exists() {
        fs::remove_dir_all(&path).with_context(|| format!("failed to reset {}", path.display()))?;
    }
    fs::create_dir_all(&path).with_context(|| format!("failed to create {}", path.display()))?;
    Ok(path)
}

fn write_text_pair(
    root: &Path,
    name: &str,
    line_count: usize,
    changed: usize,
    insert_at: Option<usize>,
) -> Result<()> {
    let dir = reset_dir(root, name)?;
    let left = BufWriter::new(File::create(dir.join("left.txt"))?);
    let mut left = left;
    for index in 0..line_count {
        writeln!(left, "line {index:06} payload={}", index % 97)?;
    }
    left.flush()?;
    let mut right = BufWriter::new(File::create(dir.join("right.txt"))?);
    if let Some(insert_at) = insert_at {
        for index in 0..line_count {
            if index == insert_at {
                writeln!(right, "inserted line")?;
            }
            writeln!(right, "line {index:06} payload={}", index % 97)?;
        }
    } else {
        let cutoff = line_count.saturating_sub(changed);
        for index in 0..line_count {
            if index >= cutoff {
                writeln!(right, "changed {index:06} payload={}", index % 97)?;
            } else {
                writeln!(right, "line {index:06} payload={}", index % 97)?;
            }
        }
    }
    right.flush()?;
    Ok(())
}

fn write_json_pair(root: &Path, name: &str, records: usize) -> Result<()> {
    let dir = reset_dir(root, name)?;
    for (file_name, right_side) in [("left.json", false), ("right.json", true)] {
        let mut writer = BufWriter::new(File::create(dir.join(file_name))?);
        write!(writer, "[")?;
        for index in 0..records {
            if index > 0 {
                write!(writer, ",")?;
            }
            let value = if right_side && index == records / 2 {
                -1
            } else {
                (index * 3) as i64
            };
            write!(
                writer,
                "{{\"id\":{index},\"name\":\"record-{index}\",\"value\":{value},\"tags\":[\"a\",\"b\""
            )?;
            if right_side && index + 1 == records {
                write!(writer, ",\"changed\"")?;
            }
            write!(writer, "]}}")?;
        }
        write!(writer, "]")?;
        writer.flush()?;
    }
    Ok(())
}

fn write_directory_pair(
    root: &Path,
    name: &str,
    count: usize,
    renamed: usize,
    changed: usize,
) -> Result<()> {
    let dir = reset_dir(root, name)?;
    let left = dir.join("left");
    let right = dir.join("right");
    fs::create_dir_all(&left)?;
    fs::create_dir_all(&right)?;
    let rename_from = count.saturating_sub(renamed);
    for index in 0..count {
        let data = format!("file {index:05} content\n");
        fs::write(left.join(format!("file-{index:05}.txt")), data.as_bytes())?;
        if index >= rename_from {
            fs::write(
                right.join(format!("renamed-{index:05}.txt")),
                data.as_bytes(),
            )?;
        } else if index >= count.saturating_sub(changed) {
            let mut changed_data = data.into_bytes();
            changed_data.extend_from_slice(b"changed\n");
            fs::write(right.join(format!("file-{index:05}.txt")), changed_data)?;
        } else {
            fs::write(right.join(format!("file-{index:05}.txt")), data.as_bytes())?;
        }
    }
    Ok(())
}

fn write_zip_pair(root: &Path, name: &str, count: usize, changed: usize) -> Result<()> {
    let dir = reset_dir(root, name)?;
    for (side, right_side) in [("left", false), ("right", true)] {
        let file = File::create(dir.join(format!("{side}.zip")))?;
        let mut writer = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        for index in 0..count {
            let line = format!("entry {index:05} content line with some payload\n");
            let data = if right_side && index >= count.saturating_sub(changed) {
                format!("{line}changed\n").repeat(50).into_bytes()
            } else {
                line.repeat(100).into_bytes()
            };
            writer
                .start_file(format!("dir/{index:05}.txt"), options)
                .with_context(|| format!("failed to start {name} zip entry"))?;
            writer.write_all(&data)?;
        }
        writer.finish()?;
    }
    Ok(())
}

fn write_tar_pair(root: &Path, name: &str, count: usize, changed: usize) -> Result<()> {
    let dir = reset_dir(root, name)?;
    for (side, right_side) in [("left", false), ("right", true)] {
        let file = File::create(dir.join(format!("{side}.tar")))?;
        let mut builder = tar::Builder::new(file);
        for index in 0..count {
            let line = format!("tar entry {index:05} content line with payload\n");
            let data = if right_side && index >= count.saturating_sub(changed) {
                format!("{line}changed\n").repeat(50).into_bytes()
            } else {
                line.repeat(100).into_bytes()
            };
            let mut header = tar::Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder
                .append_data(&mut header, format!("dir/{index:05}.txt"), data.as_slice())
                .with_context(|| format!("failed to append {name} tar entry"))?;
        }
        builder.finish()?;
    }
    Ok(())
}

fn write_pdf_pair(root: &Path, name: &str, pages: usize) -> Result<()> {
    let dir = reset_dir(root, name)?;
    fs::write(dir.join("left.pdf"), pdf_bytes(pages, None))?;
    fs::write(dir.join("right.pdf"), pdf_bytes(pages, Some(pages / 2)))?;
    Ok(())
}

fn pdf_bytes(pages: usize, changed_page: Option<usize>) -> Vec<u8> {
    let mut objects: Vec<Vec<u8>> = Vec::new();
    let mut page_ids = Vec::with_capacity(pages);
    let font_id = 3 + pages * 2;
    for page in 0..pages {
        let page_id = 3 + page * 2;
        let content_id = page_id + 1;
        page_ids.push(page_id);
        let text = if changed_page == Some(page) {
            format!("Changed benchmark page {}", page + 1)
        } else {
            format!("Benchmark page {}", page + 1)
        };
        let stream = format!("BT /F1 12 Tf 72 720 Td ({text}) Tj ET").into_bytes();
        objects.push(
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 {font_id} 0 R >> >> /Contents {content_id} 0 R >>"
            )
            .into_bytes(),
        );
        let mut content = format!("<< /Length {} >>\nstream\n", stream.len()).into_bytes();
        content.extend_from_slice(&stream);
        content.extend_from_slice(b"\nendstream");
        objects.push(content);
    }
    objects.insert(0, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec());
    let kids = page_ids
        .iter()
        .map(|page_id| format!("{page_id} 0 R"))
        .collect::<Vec<_>>()
        .join(" ");
    objects.insert(
        1,
        format!("<< /Type /Pages /Count {pages} /Kids [{kids}] >>").into_bytes(),
    );
    objects.push(b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec());
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = vec![0usize];
    for (index, object) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", index + 1).as_bytes());
        out.extend_from_slice(object);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref = out.len();
    out.extend_from_slice(
        format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
    );
    for offset in &offsets[1..] {
        out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    out
}

fn zip_owned(entries: Vec<(&str, Vec<u8>)>) -> Result<Vec<u8>> {
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    for (name, data) in entries {
        writer.start_file(name, options)?;
        writer.write_all(&data)?;
    }
    let cursor = writer.finish()?;
    Ok(cursor.into_inner())
}

fn write_docx_pair(root: &Path, name: &str, paragraphs: usize) -> Result<()> {
    let dir = reset_dir(root, name)?;
    fs::write(dir.join("left.docx"), docx_bytes(paragraphs, None)?)?;
    fs::write(
        dir.join("right.docx"),
        docx_bytes(paragraphs, Some(paragraphs / 2))?,
    )?;
    Ok(())
}

fn docx_bytes(paragraphs: usize, changed: Option<usize>) -> Result<Vec<u8>> {
    let mut body = String::new();
    for index in 0..paragraphs {
        let text = if changed == Some(index) {
            format!("Changed paragraph {index:05}")
        } else {
            format!("Paragraph {index:05} with benchmark text")
        };
        body.push_str(&format!("<w:p><w:r><w:t>{text}</w:t></w:r></w:p>"));
    }
    let xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><w:document xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\"><w:body>{body}</w:body></w:document>"
    );
    zip_owned(vec![
        (
            "[Content_Types].xml",
            b"<?xml version=\"1.0\"?><Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\"><Default Extension=\"xml\" ContentType=\"application/xml\"/><Override PartName=\"/word/document.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml\"/></Types>".to_vec(),
        ),
        ("word/document.xml", xml.into_bytes()),
    ])
}

fn write_pptx_pair(root: &Path, name: &str, slides: usize) -> Result<()> {
    let dir = reset_dir(root, name)?;
    fs::write(dir.join("left.pptx"), pptx_bytes(slides, None)?)?;
    fs::write(
        dir.join("right.pptx"),
        pptx_bytes(slides, Some(slides / 2))?,
    )?;
    Ok(())
}

fn pptx_bytes(slides: usize, changed: Option<usize>) -> Result<Vec<u8>> {
    let mut entries = Vec::with_capacity(slides);
    for index in 0..slides {
        let text = if changed == Some(index) {
            format!("Changed slide {}", index + 1)
        } else {
            format!("Slide {} benchmark body", index + 1)
        };
        let xml = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><p:sld xmlns:a=\"http://schemas.openxmlformats.org/drawingml/2006/main\" xmlns:p=\"http://schemas.openxmlformats.org/presentationml/2006/main\"><p:cSld><p:spTree><p:sp><p:txBody><a:p><a:r><a:t>{text}</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld></p:sld>"
        );
        entries.push((
            format!("ppt/slides/slide{}.xml", index + 1),
            xml.into_bytes(),
        ));
    }
    zip_owned_owned(entries)
}

fn write_xlsx_pair(root: &Path, name: &str, sheets: usize) -> Result<()> {
    let dir = reset_dir(root, name)?;
    fs::write(dir.join("left.xlsx"), xlsx_bytes(sheets, None)?)?;
    fs::write(
        dir.join("right.xlsx"),
        xlsx_bytes(sheets, Some(sheets / 2))?,
    )?;
    Ok(())
}

fn xlsx_bytes(sheets: usize, changed_sheet: Option<usize>) -> Result<Vec<u8>> {
    let mut entries: Vec<(String, Vec<u8>)> = Vec::new();
    let mut content_types = String::from(
        "<?xml version=\"1.0\"?><Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\"><Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/><Default Extension=\"xml\" ContentType=\"application/xml\"/><Override PartName=\"/xl/workbook.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml\"/>",
    );
    for index in 0..sheets {
        content_types.push_str(&format!(
            "<Override PartName=\"/xl/worksheets/sheet{}.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml\"/>",
            index + 1
        ));
    }
    content_types.push_str("</Types>");
    entries.push((
        "[Content_Types].xml".to_string(),
        content_types.into_bytes(),
    ));
    entries.push((
        "_rels/.rels".to_string(),
        b"<?xml version=\"1.0\"?><Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\"><Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"xl/workbook.xml\"/></Relationships>".to_vec(),
    ));
    let mut sheet_entries = String::new();
    for index in 0..sheets {
        sheet_entries.push_str(&format!(
            "<sheet name=\"Sheet{}\" sheetId=\"{}\" r:id=\"rId{}\"/>",
            index + 1,
            index + 1,
            index + 1
        ));
    }
    entries.push((
        "xl/workbook.xml".to_string(),
        format!(
            "<?xml version=\"1.0\"?><workbook xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\" xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\"><sheets>{sheet_entries}</sheets></workbook>"
        )
        .into_bytes(),
    ));
    let mut rels = String::new();
    for index in 0..sheets {
        rels.push_str(&format!(
            "<Relationship Id=\"rId{}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet\" Target=\"worksheets/sheet{}.xml\"/>",
            index + 1,
            index + 1
        ));
    }
    entries.push((
        "xl/_rels/workbook.xml.rels".to_string(),
        format!(
            "<?xml version=\"1.0\"?><Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">{rels}</Relationships>"
        )
        .into_bytes(),
    ));
    for sheet in 0..sheets {
        let mut rows = String::new();
        for row in 1..=30 {
            let mut cells = String::new();
            for column in 1..=10 {
                let value = if changed_sheet == Some(sheet) && row == 15 && column == 5 {
                    "changed".to_string()
                } else {
                    format!("S{}R{}C{}", sheet + 1, row, column)
                };
                let column_letter = char::from(b'A' + (column as u8 - 1));
                cells.push_str(&format!(
                    "<c r=\"{column_letter}{row}\" t=\"inlineStr\"><is><t>{value}</t></is></c>"
                ));
            }
            rows.push_str(&format!("<row r=\"{row}\">{cells}</row>"));
        }
        entries.push((
            format!("xl/worksheets/sheet{}.xml", sheet + 1),
            format!(
                "<?xml version=\"1.0\"?><worksheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\"><sheetData>{rows}</sheetData></worksheet>"
            )
            .into_bytes(),
        ));
    }
    zip_owned_owned(entries)
}

fn zip_owned_owned(entries: Vec<(String, Vec<u8>)>) -> Result<Vec<u8>> {
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    for (name, data) in entries {
        writer.start_file(name, options)?;
        writer.write_all(&data)?;
    }
    let cursor = writer.finish()?;
    Ok(cursor.into_inner())
}

fn write_docx_multipart_pair(
    root: &Path,
    name: &str,
    paragraphs: usize,
    parts: usize,
) -> Result<()> {
    let dir = reset_dir(root, name)?;
    fs::write(
        dir.join("left.docx"),
        docx_multipart_bytes(paragraphs, None, parts)?,
    )?;
    fs::write(
        dir.join("right.docx"),
        docx_multipart_bytes(paragraphs, Some(paragraphs / 2), parts)?,
    )?;
    Ok(())
}

fn docx_multipart_bytes(
    paragraphs: usize,
    changed: Option<usize>,
    parts: usize,
) -> Result<Vec<u8>> {
    let mut entries: Vec<(String, Vec<u8>)> = Vec::new();
    let mut body = String::new();
    for index in 0..paragraphs {
        let text = if changed == Some(index) {
            format!("Changed paragraph {index:05}")
        } else {
            format!("Paragraph {index:05} with benchmark text")
        };
        body.push_str(&format!("<w:p><w:r><w:t>{text}</w:t></w:r></w:p>"));
    }
    let document = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><w:document xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\"><w:body>{body}</w:body></w:document>"
    );
    entries.push(("word/document.xml".to_string(), document.into_bytes()));
    for part in 0..parts {
        let mut chunk = String::new();
        for index in 0..20 {
            let text = if part == parts / 2 && index == 10 {
                format!("Changed header {part} line {index}")
            } else {
                format!("Header {part} line {index}")
            };
            chunk.push_str(&format!("<w:p><w:r><w:t>{text}</w:t></w:r></w:p>"));
        }
        let xml = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><w:hdr xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\">{chunk}</w:hdr>"
        );
        entries.push((
            format!("word/header{}.xml", part + 1),
            xml.clone().into_bytes(),
        ));
        let footer = xml
            .replace("Header ", "Footer ")
            .replace("<w:hdr", "<w:ftr")
            .replace("</w:hdr>", "</w:ftr>");
        entries.push((format!("word/footer{}.xml", part + 1), footer.into_bytes()));
    }
    entries.push((
        "word/footnotes.xml".to_string(),
        b"<w:footnotes xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\"><w:footnote><w:p><w:r><w:t>footnote</w:t></w:r></w:p></w:footnote></w:footnotes>".to_vec(),
    ));
    entries.push((
        "word/comments.xml".to_string(),
        b"<w:comments xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\"><w:comment><w:p><w:r><w:t>comment</w:t></w:r></w:p></w:comment></w:comments>".to_vec(),
    ));
    for index in 0..parts * 2 {
        let mut payload = format!("media-{index:04}-").repeat(256).into_bytes();
        if index == parts {
            payload.extend_from_slice(b"changed");
        }
        entries.push((format!("word/media/image{index:04}.bin"), payload));
    }
    zip_owned_owned(entries)
}

fn write_odt_multipart_pair(
    root: &Path,
    name: &str,
    paragraphs: usize,
    media: usize,
) -> Result<()> {
    let dir = reset_dir(root, name)?;
    fs::write(dir.join("left.odt"), odt_bytes(paragraphs, None, media)?)?;
    fs::write(
        dir.join("right.odt"),
        odt_bytes(paragraphs, Some(paragraphs / 2), media)?,
    )?;
    Ok(())
}

fn odt_bytes(paragraphs: usize, changed: Option<usize>, media: usize) -> Result<Vec<u8>> {
    let mut body = String::new();
    for index in 0..paragraphs {
        let text = if changed == Some(index) {
            format!("Changed ODT paragraph {index:05}")
        } else {
            format!("ODT paragraph {index:05}")
        };
        body.push_str(&format!("<text:p>{text}</text:p>"));
    }
    let content = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><office:document-content xmlns:office=\"urn:oasis:names:tc:opendocument:xmlns:office:1.0\" xmlns:text=\"urn:oasis:names:tc:opendocument:xmlns:text:1.0\" office:version=\"1.2\"><office:body><office:text>{body}</office:text></office:body></office:document-content>"
    );
    let mut entries: Vec<(String, Vec<u8>)> = vec![
        (
            "mimetype".to_string(),
            b"application/vnd.oasis.opendocument.text".to_vec(),
        ),
        ("content.xml".to_string(), content.into_bytes()),
        (
            "meta.xml".to_string(),
            b"<?xml version=\"1.0\"?><office:document-meta xmlns:office=\"urn:oasis:names:tc:opendocument:xmlns:office:1.0\"><office:meta><dc:title xmlns:dc=\"http://purl.org/dc/elements/1.1/\">Benchmark</dc:title></office:meta></office:document-meta>".to_vec(),
        ),
    ];
    for index in 0..media {
        let mut payload = format!("picture-{index:04}-").repeat(256).into_bytes();
        if index == media / 2 {
            payload.extend_from_slice(b"changed");
        }
        entries.push((format!("Pictures/image{index:04}.bin"), payload));
    }
    zip_owned_owned(entries)
}

#[cfg(test)]
#[path = "../tests/unit/bench.rs"]
mod tests;
