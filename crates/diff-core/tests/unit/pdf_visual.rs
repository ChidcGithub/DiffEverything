//! Unit tests for this module, compiled as its child through `#[path]`.
use super::*;
use crate::model::BoundingBox;

fn pdf_bytes(objects: &[&str], root: u32) -> Vec<u8> {
    let mut pdf = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (index, object) in objects.iter().enumerate() {
        offsets.push(pdf.len());
        pdf.extend_from_slice(format!("{} 0 obj\n{object}\nendobj\n", index + 1).as_bytes());
    }
    let xref = pdf.len();
    pdf.extend_from_slice(
        format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
    );
    for offset in offsets {
        pdf.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root {root} 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    pdf
}

#[test]
fn existing_output_content_is_never_deleted() {
    let root = tempfile::tempdir().unwrap();
    let sentinel = root.path().join("keep.txt");
    std::fs::write(&sentinel, b"keep").unwrap();
    let selected = prepare_visual_output_dir(root.path()).unwrap();
    assert_ne!(selected, root.path());
    assert_eq!(std::fs::read(&sentinel).unwrap(), b"keep");
    assert!(selected.is_dir());

    let empty = tempfile::tempdir().unwrap();
    assert_eq!(
        prepare_visual_output_dir(empty.path()).unwrap(),
        empty.path()
    );
}

#[test]
fn existing_output_dir_uses_deterministic_children() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("keep.txt"), b"keep").unwrap();
    let first = prepare_visual_output_dir(root.path()).unwrap();
    let second = prepare_visual_output_dir(root.path()).unwrap();
    assert_eq!(first, root.path().join("run-1"));
    assert_eq!(second, root.path().join("run-2"));
    assert_eq!(
        std::fs::read(root.path().join("keep.txt")).unwrap(),
        b"keep"
    );
}

#[test]
fn output_path_that_is_a_file_is_rejected() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("not-a-dir");
    std::fs::write(&file, b"x").unwrap();
    let error = prepare_visual_output_dir(&file).unwrap_err();
    assert!(error.to_string().contains("not a directory"), "{error}");
}

#[test]
fn render_limits_reject_unsafe_values() {
    assert!(validate_render_limits(0, 1).is_err());
    assert!(validate_render_limits(MAX_PDF_RENDER_DPI + 1, 1).is_err());
    assert!(validate_render_limits(100, 0).is_err());
    assert!(validate_render_limits(1, 1).is_ok());
    assert!(validate_render_limits(MAX_PDF_RENDER_DPI, 10).is_ok());
}

#[test]
fn render_pdf_pages_validates_limits_before_running_tool() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("missing-pdftoppm");
    let error = render_pdf_pages(Path::new("missing.pdf"), dir.path(), &missing, 0, 1).unwrap_err();
    assert!(error.to_string().contains("DPI"), "{error}");
    let error =
        render_pdf_pages(Path::new("missing.pdf"), dir.path(), &missing, 100, 0).unwrap_err();
    assert!(error.to_string().contains("max pages"), "{error}");
}

#[test]
fn page_numbers_are_sorted() {
    assert_eq!(page_number(Path::new("page-1.png")), Some(1));
    assert_eq!(page_number(Path::new("page-12.png")), Some(12));
    assert_eq!(page_number(Path::new("page.png")), None);
    assert_eq!(rendered_page_number(Path::new("page-1.png")), Some(1));
    assert_eq!(rendered_page_number(Path::new("page-12.png")), Some(12));
    assert_eq!(rendered_page_number(Path::new("page.png")), None);
    assert_eq!(rendered_page_number(Path::new("other-2.png")), None);
    assert_eq!(rendered_page_number(Path::new("page-x.png")), None);
    assert_eq!(rendered_page_number(Path::new("page-2.jpg")), None);
}

#[test]
fn rendered_page_collection_is_strict_and_stale_pages_are_cleaned() {
    let dir = tempfile::tempdir().unwrap();
    for name in [
        "page-10.png",
        "page-2.png",
        "page-1.png",
        "page.png",
        "page-x.png",
        "page-3.jpg",
        "other-4.png",
        "keep.txt",
    ] {
        std::fs::write(dir.path().join(name), b"x").unwrap();
    }
    let mut pages: Vec<(u32, PathBuf)> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter_map(|path| rendered_page_number(&path).map(|number| (number, path)))
        .collect();
    pages.sort_by_key(|(number, _)| *number);
    let names: Vec<String> = pages
        .into_iter()
        .map(|(_, path)| path.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, ["page-1.png", "page-2.png", "page-10.png"]);

    remove_stale_rendered_pages(dir.path()).unwrap();
    assert!(!dir.path().join("page-1.png").exists());
    assert!(!dir.path().join("page-2.png").exists());
    assert!(!dir.path().join("page-10.png").exists());
    for name in [
        "page.png",
        "page-x.png",
        "page-3.jpg",
        "other-4.png",
        "keep.txt",
    ] {
        assert!(dir.path().join(name).exists(), "{name} should be preserved");
    }
}

#[test]
fn vector_rectangles_scale_and_flip_vertical_axis() {
    let rectangles = [BoundingBox {
        x: 10,
        y: 20,
        width: 30,
        height: 40,
    }];
    let content = vector_rectangles(&rectangles, 200, 100, 200.0, 100.0);
    assert!(content.contains("10 40 30 40 re S"), "{content}");

    let content = vector_rectangles(&rectangles, 100, 200, 300.0, 600.0);
    assert!(content.contains("30 420 90 120 re S"), "{content}");
}

#[test]
fn vector_rectangles_follow_page_rotation_and_origin() {
    let rectangles = [BoundingBox {
        x: 10,
        y: 20,
        width: 30,
        height: 40,
    }];

    let geometry = PdfPageGeometry {
        x: 100.0,
        y: 50.0,
        width: 200.0,
        height: 100.0,
        rotation: 0,
    };
    let content = vector_rectangles_for_page(&rectangles, 200, 100, &geometry);
    assert!(content.contains("110 90 30 40 re S"), "{content}");

    let geometry = PdfPageGeometry {
        x: 0.0,
        y: 0.0,
        width: 200.0,
        height: 100.0,
        rotation: 90,
    };
    let content = vector_rectangles_for_page(&rectangles, 100, 200, &geometry);
    assert!(content.contains("20 10 40 30 re S"), "{content}");

    let geometry = PdfPageGeometry {
        x: 0.0,
        y: 0.0,
        width: 200.0,
        height: 100.0,
        rotation: 180,
    };
    let content = vector_rectangles_for_page(&rectangles, 200, 100, &geometry);
    assert!(content.contains("160 20 30 40 re S"), "{content}");

    let geometry = PdfPageGeometry {
        x: 0.0,
        y: 0.0,
        width: 200.0,
        height: 100.0,
        rotation: 270,
    };
    let content = vector_rectangles_for_page(&rectangles, 100, 200, &geometry);
    assert!(content.contains("140 60 40 30 re S"), "{content}");
}

#[test]
fn vector_rectangles_clamp_to_image_bounds() {
    let rectangles = [BoundingBox {
        x: 190,
        y: 90,
        width: 50,
        height: 50,
    }];
    let geometry = PdfPageGeometry {
        x: 0.0,
        y: 0.0,
        width: 200.0,
        height: 100.0,
        rotation: 0,
    };
    let content = vector_rectangles_for_page(&rectangles, 200, 100, &geometry);
    assert!(content.contains("190 0 10 10 re S"), "{content}");

    let outside = [BoundingBox {
        x: 300,
        y: 0,
        width: 10,
        height: 10,
    }];
    let content = vector_rectangles_for_page(&outside, 200, 100, &geometry);
    assert!(!content.contains(" re S"), "{content}");
}

#[test]
fn pdf_page_geometry_uses_inherited_box_and_rotation() {
    let bytes = pdf_bytes(
        &[
            "<< /Type /Catalog /Pages 2 0 R >>",
            "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 /MediaBox 5 0 R /Rotate 90 >>",
            "<< /Type /Page /Parent 2 0 R /CropBox [0 0 10 10] >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 792 612 0] /Rotate -90 >>",
            "[10 20 410 220]",
        ],
        1,
    );
    let document = lopdf::Document::load_mem(&bytes).unwrap();
    let page_ids: Vec<lopdf::ObjectId> = document.get_pages().values().copied().collect();
    assert_eq!(page_ids.len(), 2);
    let sizes = pdf_page_sizes(&document, &page_ids);
    assert_eq!(sizes, vec![(400.0, 200.0), (612.0, 792.0)]);
    let geometries = pdf_page_geometries(&document, &page_ids);
    assert_eq!(
        geometries[0],
        PdfPageGeometry {
            x: 10.0,
            y: 20.0,
            width: 400.0,
            height: 200.0,
            rotation: 90,
        }
    );
    assert_eq!(
        geometries[1],
        PdfPageGeometry {
            x: 0.0,
            y: 0.0,
            width: 612.0,
            height: 792.0,
            rotation: 270,
        }
    );
}

#[test]
fn vector_report_applies_rotated_inherited_media_box_geometry() {
    let dir = tempfile::tempdir().unwrap();
    let left_pdf_path = dir.path().join("left.pdf");
    let bytes = pdf_bytes(
        &[
            "<< /Type /Catalog /Pages 2 0 R >>",
            "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [10 20 410 220] /Rotate 90 >>",
            "<< /Type /Page /Parent 2 0 R >>",
        ],
        1,
    );
    std::fs::write(&left_pdf_path, bytes).unwrap();

    let left_image = dir.path().join("left.png");
    let right_image = dir.path().join("right.png");
    let left = image::RgbaImage::from_pixel(100, 200, image::Rgba([255, 255, 255, 255]));
    let mut right = left.clone();
    right.put_pixel(10, 20, image::Rgba([0, 0, 0, 255]));
    left.save(&left_image).unwrap();
    right.save(&right_image).unwrap();

    let page = PdfPageDiff {
        page: 1,
        left_image,
        right_image,
        heatmap: dir.path().join("heat.png"),
        side_by_side: dir.path().join("side.png"),
        overlay: dir.path().join("overlay.png"),
        differing_pixels: 1,
        total_pixels: 20_000,
        diff_ratio: 0.00005,
    };
    let report_path = dir.path().join("report-vector.pdf");
    write_vector_report(&left_pdf_path, &[page], &report_path).unwrap();

    let report = lopdf::Document::load(&report_path).unwrap();
    let page_id = report.get_pages().values().next().copied().unwrap();
    let content = String::from_utf8_lossy(&report.get_page_content(page_id)).into_owned();
    assert!(content.contains("34 20 24 24 re S"), "{content}");
}

#[test]
fn vector_report_skips_unchanged_pages() {
    let dir = tempfile::tempdir().unwrap();
    let left_pdf_path = dir.path().join("left.pdf");
    let bytes = pdf_bytes(
        &[
            "<< /Type /Catalog /Pages 2 0 R >>",
            "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 100] >>",
            "<< /Type /Page /Parent 2 0 R >>",
        ],
        1,
    );
    std::fs::write(&left_pdf_path, bytes).unwrap();

    let image_path = dir.path().join("same.png");
    image::RgbaImage::from_pixel(20, 10, image::Rgba([255, 255, 255, 255]))
        .save(&image_path)
        .unwrap();
    let page = PdfPageDiff {
        page: 1,
        left_image: image_path.clone(),
        right_image: image_path,
        heatmap: dir.path().join("heat.png"),
        side_by_side: dir.path().join("side.png"),
        overlay: dir.path().join("overlay.png"),
        differing_pixels: 0,
        total_pixels: 200,
        diff_ratio: 0.0,
    };
    let report_path = dir.path().join("report-vector.pdf");
    write_vector_report(&left_pdf_path, &[page], &report_path).unwrap();

    let report = lopdf::Document::load(&report_path).unwrap();
    let page_id = report.get_pages().values().next().copied().unwrap();
    let content = String::from_utf8_lossy(&report.get_page_content(page_id)).into_owned();
    assert!(!content.contains(" re S"), "{content}");
}
