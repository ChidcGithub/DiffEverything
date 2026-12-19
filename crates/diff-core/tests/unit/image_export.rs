//! Unit tests for this module, compiled as its child through `#[path]`.
use super::*;
use image::RgbaImage;

#[test]
fn writes_side_by_side_file() {
    let dir = tempfile::tempdir().unwrap();
    let left = dir.path().join("left.png");
    let right = dir.path().join("right.png");
    let output = dir.path().join("side-by-side.png");
    RgbaImage::from_pixel(3, 2, Rgba([255, 0, 0, 255]))
        .save(&left)
        .unwrap();
    RgbaImage::from_pixel(4, 3, Rgba([0, 0, 255, 255]))
        .save(&right)
        .unwrap();
    write_side_by_side(&left, &right, &output).unwrap();
    let result = image::open(&output).unwrap().to_rgba8();
    assert_eq!(result.dimensions(), (3 + 16 + 4, 3));
}

#[test]
fn writes_overlay_file() {
    let dir = tempfile::tempdir().unwrap();
    let left = dir.path().join("left.png");
    let right = dir.path().join("right.png");
    let overlay = dir.path().join("overlay.png");
    RgbaImage::from_pixel(2, 2, Rgba([0, 0, 0, 255]))
        .save(&left)
        .unwrap();
    let mut changed = RgbaImage::from_pixel(2, 2, Rgba([0, 0, 0, 255]));
    changed.put_pixel(1, 1, Rgba([255, 255, 255, 255]));
    changed.save(&right).unwrap();
    write_overlay(&left, &right, &overlay).unwrap();
    let image = image::open(&overlay).unwrap().to_rgba8();
    assert_eq!(image.get_pixel(1, 1).0[0], 255);
    assert_eq!(image.get_pixel(0, 0).0, [0, 0, 0, 255]);
}

#[test]
fn writes_heatmap_file() {
    let dir = tempfile::tempdir().unwrap();
    let left = dir.path().join("left.png");
    let right = dir.path().join("right.png");
    let heatmap = dir.path().join("heatmap.png");

    RgbaImage::from_pixel(4, 4, Rgba([0, 0, 0, 255]))
        .save(&left)
        .unwrap();
    let mut changed = RgbaImage::from_pixel(4, 4, Rgba([0, 0, 0, 255]));
    changed.put_pixel(2, 2, Rgba([255, 255, 255, 255]));
    changed.save(&right).unwrap();

    write_heatmap(&left, &right, &heatmap).unwrap();
    let output = image::open(&heatmap).unwrap().to_rgba8();
    assert_eq!(output.dimensions(), (4, 4));
    assert_eq!(output.get_pixel(2, 2).0[0], 255);
}

#[test]
fn exports_ignore_hidden_rgb_and_white_alpha_changes() {
    let dir = tempfile::tempdir().unwrap();
    let left = dir.path().join("left.png");
    let right = dir.path().join("right.png");
    let heatmap = dir.path().join("heatmap.png");
    let overlay = dir.path().join("overlay.png");

    RgbaImage::from_pixel(4, 4, Rgba([255, 0, 0, 0]))
        .save(&left)
        .unwrap();
    RgbaImage::from_pixel(4, 4, Rgba([0, 255, 0, 0]))
        .save(&right)
        .unwrap();
    write_heatmap(&left, &right, &heatmap).unwrap();
    let result = image::open(&heatmap).unwrap().to_rgba8();
    for pixel in result.pixels() {
        assert_eq!(pixel.0, [235, 235, 230, 255]);
    }
    write_overlay(&left, &right, &overlay).unwrap();
    let result = image::open(&overlay).unwrap().to_rgba8();
    for pixel in result.pixels() {
        assert_eq!(pixel.0, [255, 0, 0, 0]);
    }

    let left_white = dir.path().join("left-white.png");
    let right_white = dir.path().join("right-white.png");
    RgbaImage::from_pixel(2, 2, Rgba([255, 255, 255, 255]))
        .save(&left_white)
        .unwrap();
    RgbaImage::from_pixel(2, 2, Rgba([255, 255, 255, 0]))
        .save(&right_white)
        .unwrap();
    write_heatmap(&left_white, &right_white, &heatmap).unwrap();
    let result = image::open(&heatmap).unwrap().to_rgba8();
    for pixel in result.pixels() {
        assert_eq!(pixel.0, [235, 235, 230, 255]);
    }
}

#[test]
fn heatmap_intensity_tracks_visible_alpha_difference() {
    let dir = tempfile::tempdir().unwrap();
    let left = dir.path().join("left.png");
    let right = dir.path().join("right.png");
    let heatmap = dir.path().join("heatmap.png");

    RgbaImage::from_pixel(2, 2, Rgba([0, 0, 0, 255]))
        .save(&left)
        .unwrap();
    RgbaImage::from_pixel(2, 2, Rgba([0, 0, 0, 128]))
        .save(&right)
        .unwrap();
    write_heatmap(&left, &right, &heatmap).unwrap();
    let result = image::open(&heatmap).unwrap().to_rgba8();
    assert_eq!(result.get_pixel(0, 0).0, [255, 128, 128, 255]);
}

#[test]
fn heatmap_marks_pixels_missing_on_one_side() {
    let dir = tempfile::tempdir().unwrap();
    let left = dir.path().join("left.png");
    let right = dir.path().join("right.png");
    let heatmap = dir.path().join("heatmap.png");

    RgbaImage::from_pixel(2, 2, Rgba([0, 0, 0, 255]))
        .save(&left)
        .unwrap();
    RgbaImage::from_pixel(3, 2, Rgba([0, 0, 0, 255]))
        .save(&right)
        .unwrap();
    write_heatmap(&left, &right, &heatmap).unwrap();
    let result = image::open(&heatmap).unwrap().to_rgba8();
    assert_eq!(result.dimensions(), (3, 2));
    assert_eq!(result.get_pixel(0, 0).0, [235, 235, 230, 255]);
    assert_eq!(result.get_pixel(2, 0).0, [255, 0, 0, 255]);
}

#[test]
fn image_exports_are_deterministic() {
    let dir = tempfile::tempdir().unwrap();
    let left = dir.path().join("left.png");
    let right = dir.path().join("right.png");
    RgbaImage::from_pixel(5, 4, Rgba([10, 20, 30, 255]))
        .save(&left)
        .unwrap();
    let mut changed = RgbaImage::from_pixel(5, 4, Rgba([10, 20, 30, 255]));
    changed.put_pixel(3, 2, Rgba([250, 10, 10, 255]));
    changed.save(&right).unwrap();

    let heat_a = dir.path().join("heat-a.png");
    let heat_b = dir.path().join("heat-b.png");
    write_heatmap(&left, &right, &heat_a).unwrap();
    write_heatmap(&left, &right, &heat_b).unwrap();
    assert_eq!(
        std::fs::read(&heat_a).unwrap(),
        std::fs::read(&heat_b).unwrap()
    );

    let side_a = dir.path().join("side-a.png");
    let side_b = dir.path().join("side-b.png");
    write_side_by_side(&left, &right, &side_a).unwrap();
    write_side_by_side(&left, &right, &side_b).unwrap();
    assert_eq!(
        std::fs::read(&side_a).unwrap(),
        std::fs::read(&side_b).unwrap()
    );
}
