//! Unit tests for this module, compiled as its child through `#[path]`.
use super::*;
use image::{DynamicImage, Rgba};

#[test]
fn identical_images_match() {
    let image = RgbaImage::from_pixel(2, 2, Rgba([1, 2, 3, 255]));
    let diff = compare_rgba(&image, &image);
    assert_eq!(diff.differing_pixels, 0);
    assert_eq!(diff.diff_ratio, 0.0);
    assert!(diff.bounding_box.is_none());
}

#[test]
fn detects_changed_pixel_and_box() {
    let left = RgbaImage::from_pixel(2, 2, Rgba([0, 0, 0, 255]));
    let mut right = left.clone();
    right.put_pixel(1, 1, Rgba([255, 0, 0, 255]));
    let diff = compare_rgba(&left, &right);
    assert_eq!(diff.differing_pixels, 1);
    assert_eq!(diff.max_channel_delta, 255);
    let bbox = diff.bounding_box.unwrap();
    assert_eq!((bbox.x, bbox.y, bbox.width, bbox.height), (1, 1, 1, 1));
}

#[test]
fn finds_changed_rectangles() {
    let left = RgbaImage::from_pixel(8, 8, Rgba([0, 0, 0, 255]));
    let mut right = left.clone();
    right.put_pixel(4, 4, Rgba([255, 255, 255, 255]));
    let rectangles = diff_rectangles(&left, &right, 4);
    assert!(!rectangles.is_empty());
    assert!(rectangles.iter().any(|rectangle| {
        rectangle.x <= 4
            && rectangle.y <= 4
            && rectangle.x + rectangle.width > 4
            && rectangle.y + rectangle.height > 4
    }));
}

#[test]
fn threshold_ignores_subtle_color_differences() {
    let left = RgbaImage::from_pixel(1, 1, Rgba([100, 100, 100, 255]));
    let mut right = left.clone();
    right.put_pixel(0, 0, Rgba([103, 100, 100, 255]));
    assert_eq!(compare_rgba(&left, &right).differing_pixels, 1);
    assert_eq!(
        compare_rgba_with_threshold(&left, &right, 0.1).differing_pixels,
        0
    );

    right.put_pixel(0, 0, Rgba([255, 0, 0, 255]));
    assert_eq!(
        compare_rgba_with_threshold(&left, &right, 0.4).differing_pixels,
        1
    );
}

#[test]
fn reports_multiple_changed_regions() {
    let left = RgbaImage::from_pixel(4, 1, Rgba([0, 0, 0, 255]));
    let mut right = left.clone();
    right.put_pixel(0, 0, Rgba([255, 0, 0, 255]));
    right.put_pixel(3, 0, Rgba([0, 255, 0, 255]));
    let diff = compare_rgba(&left, &right);
    assert_eq!(diff.regions.len(), 2, "{:?}", diff.regions);
    assert_eq!((diff.regions[0].x, diff.regions[0].width), (0, 1));
    assert_eq!((diff.regions[1].x, diff.regions[1].width), (3, 1));
    assert!(!diff.regions_truncated);
}

#[test]
fn merges_nearby_changes_into_coarse_regions() {
    let left = RgbaImage::from_pixel(300, 16, Rgba([0, 0, 0, 255]));
    let mut right = left.clone();
    right.put_pixel(1, 1, Rgba([255, 0, 0, 255]));
    right.put_pixel(2, 2, Rgba([255, 0, 0, 255]));
    right.put_pixel(290, 10, Rgba([0, 255, 0, 255]));
    let diff = compare_rgba(&left, &right);
    assert_eq!(diff.regions.len(), 2, "{:?}", diff.regions);
    assert_eq!(diff.regions[0].width, 16);
    assert_eq!(diff.regions[0].height, 16);
}

#[test]
fn threshold_removes_subtle_regions() {
    let left = RgbaImage::from_pixel(2, 2, Rgba([100, 100, 100, 255]));
    let mut right = left.clone();
    right.put_pixel(1, 1, Rgba([103, 100, 100, 255]));
    let diff = compare_rgba_with_threshold(&left, &right, 0.1);
    assert_eq!(diff.differing_pixels, 0);
    assert!(diff.regions.is_empty());
}

#[test]
fn dimension_change_counts_missing_pixels() {
    let left = RgbaImage::from_pixel(2, 2, Rgba([0, 0, 0, 255]));
    let right = RgbaImage::from_pixel(3, 2, Rgba([0, 0, 0, 255]));
    let diff = compare_rgba(&left, &right);
    assert_eq!(diff.differing_pixels, 2);
    assert_eq!(diff.total_pixels, 6);
}

#[test]
fn transparent_pixels_ignore_hidden_rgb() {
    let left = RgbaImage::from_pixel(1, 1, Rgba([255, 0, 0, 0]));
    let right = RgbaImage::from_pixel(1, 1, Rgba([0, 255, 0, 0]));
    let diff = compare_rgba(&left, &right);
    assert_eq!(diff.differing_pixels, 0);
    assert_eq!(diff.max_channel_delta, 0);
    assert!(diff.bounding_box.is_none());
    assert!(diff.regions.is_empty());

    let opaque_white = RgbaImage::from_pixel(1, 1, Rgba([255, 255, 255, 255]));
    let transparent_white = RgbaImage::from_pixel(1, 1, Rgba([255, 255, 255, 0]));
    assert_eq!(
        compare_rgba(&opaque_white, &transparent_white).differing_pixels,
        0
    );
}

#[test]
fn alpha_changes_are_proportional_after_compositing() {
    let opaque_black = RgbaImage::from_pixel(1, 1, Rgba([0, 0, 0, 255]));
    let near_black = RgbaImage::from_pixel(1, 1, Rgba([0, 0, 0, 254]));
    let diff = compare_rgba(&opaque_black, &near_black);
    assert_eq!(diff.differing_pixels, 1);
    assert_eq!(diff.max_channel_delta, 1);
    assert_eq!(
        compare_rgba_with_threshold(&opaque_black, &near_black, 0.01).differing_pixels,
        0
    );

    let half_black = RgbaImage::from_pixel(1, 1, Rgba([0, 0, 0, 128]));
    assert_eq!(
        compare_rgba_with_threshold(&opaque_black, &half_black, 0.1).differing_pixels,
        1
    );
    assert_eq!(
        compare_rgba_with_threshold(&opaque_black, &half_black, 0.5).differing_pixels,
        0
    );
}

#[test]
fn threshold_handles_non_finite_values() {
    let left = RgbaImage::from_pixel(1, 1, Rgba([0, 0, 0, 255]));
    let right = RgbaImage::from_pixel(1, 1, Rgba([255, 255, 255, 255]));
    assert_eq!(
        compare_rgba_with_threshold(&left, &right, f64::NAN).differing_pixels,
        1
    );
    assert_eq!(
        compare_rgba_with_threshold(&left, &right, f64::NEG_INFINITY).differing_pixels,
        1
    );
    assert_eq!(
        compare_rgba_with_threshold(&left, &right, f64::INFINITY).differing_pixels,
        0
    );
    assert_eq!(
        compare_rgba_with_threshold(&left, &right, 2.0).differing_pixels,
        0
    );
}

#[test]
fn merges_changed_cells_into_connected_components() {
    let left = RgbaImage::from_pixel(300, 64, Rgba([0, 0, 0, 255]));
    let mut right = left.clone();
    let rows: &[(u32, &[u32])] = &[(0, &[0, 1, 2]), (1, &[0, 1, 2, 3, 4]), (2, &[1, 2, 3, 4])];
    for &(grid_y, cells) in rows {
        for &grid_x in cells {
            right.put_pixel(grid_x * 16 + 8, grid_y * 16 + 8, Rgba([255, 255, 255, 255]));
        }
    }

    let diff = compare_rgba(&left, &right);
    assert_eq!(diff.differing_pixels, 12);
    assert_eq!(diff.regions.len(), 1, "{:?}", diff.regions);
    let region = diff.regions[0];
    assert_eq!(
        (region.x, region.y, region.width, region.height),
        (0, 0, 80, 48)
    );
    assert!(!diff.regions_truncated);

    let small_left = RgbaImage::from_pixel(8, 8, Rgba([0, 0, 0, 255]));
    let mut small_right = small_left.clone();
    for (x, y) in [(1, 1), (2, 1), (1, 2), (2, 2), (3, 2)] {
        small_right.put_pixel(x, y, Rgba([255, 0, 0, 255]));
    }
    let small = compare_rgba(&small_left, &small_right);
    assert_eq!(small.regions.len(), 1, "{:?}", small.regions);
    assert_eq!(
        (
            small.regions[0].x,
            small.regions[0].y,
            small.regions[0].width,
            small.regions[0].height
        ),
        (1, 1, 3, 2)
    );
}

#[test]
fn truncates_changed_regions_deterministically() {
    let left = RgbaImage::from_pixel(256, 2, Rgba([0, 0, 0, 255]));
    let mut right = left.clone();
    for x in (0..256).step_by(2) {
        right.put_pixel(x, 0, Rgba([255, 255, 255, 255]));
    }
    for x in (1..256).step_by(2) {
        right.put_pixel(x, 1, Rgba([255, 255, 255, 255]));
    }

    let diff = compare_rgba(&left, &right);
    assert_eq!(diff.differing_pixels, 256);
    assert_eq!(diff.regions.len(), MAX_REGIONS);
    assert!(diff.regions_truncated);
    assert_eq!((diff.regions[0].x, diff.regions[0].y), (0, 0));
    assert_eq!((diff.regions[127].x, diff.regions[127].y), (254, 0));
    assert_eq!((diff.regions[199].x, diff.regions[199].y), (143, 1));
}

#[test]
fn diff_rectangles_uses_visible_deltas_and_merges_components() {
    let left = RgbaImage::from_pixel(4, 4, Rgba([255, 0, 0, 0]));
    let right = RgbaImage::from_pixel(4, 4, Rgba([0, 255, 0, 0]));
    assert!(diff_rectangles(&left, &right, 2).is_empty());

    let left = RgbaImage::from_pixel(8, 8, Rgba([0, 0, 0, 255]));
    let mut right = left.clone();
    for (x, y) in [(0, 0), (0, 2), (2, 2)] {
        right.put_pixel(x, y, Rgba([255, 255, 255, 255]));
    }
    let rectangles = diff_rectangles(&left, &right, 2);
    assert_eq!(rectangles.len(), 1, "{:?}", rectangles);
    let rectangle = rectangles[0];
    assert_eq!(
        (rectangle.x, rectangle.y, rectangle.width, rectangle.height),
        (0, 0, 4, 4)
    );
}

#[test]
fn preserves_sixteen_bit_precision() {
    let lower = DynamicImage::ImageRgba16(image::ImageBuffer::from_pixel(
        1,
        1,
        Rgba([0u16, 0, 0, 65535]),
    ));
    let higher = DynamicImage::ImageRgba16(image::ImageBuffer::from_pixel(
        1,
        1,
        Rgba([1u16, 0, 0, 65535]),
    ));
    let strict = compare_images(&lower, &higher, 0.0);
    assert_eq!(strict.differing_pixels, 1);
    assert_eq!(strict.max_channel_delta, 1);
    let tolerant = compare_images(&lower, &higher, 0.1);
    assert_eq!(tolerant.differing_pixels, 0);
    assert!(tolerant.bounding_box.is_none());

    let eight_bit = DynamicImage::ImageRgba8(RgbaImage::from_pixel(1, 1, Rgba([1, 2, 3, 255])));
    let same_sixteen_bit = DynamicImage::ImageRgba16(image::ImageBuffer::from_pixel(
        1,
        1,
        Rgba([257u16, 2 * 257, 3 * 257, 65535]),
    ));
    assert_eq!(
        compare_images(&eight_bit, &same_sixteen_bit, 0.0).differing_pixels,
        0
    );
}
