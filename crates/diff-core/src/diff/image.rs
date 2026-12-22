use crate::model::{BoundingBox, ImageDiff};
use image::{DynamicImage, Rgba, RgbaImage};

pub fn compare_images(left: &DynamicImage, right: &DynamicImage, threshold: f64) -> ImageDiff {
    // Round-tripping 16-bit images through `to_rgba8` drops the low byte, which
    // hides real edits (and 16-bit PNG/TIFF files are common in exports).
    if is_sixteen_bit(left) || is_sixteen_bit(right) {
        let left = left.to_rgba16();
        let right = right.to_rgba16();
        return compare_buffers(
            left.width(),
            left.height(),
            |x, y| *left.get_pixel(x, y),
            right.width(),
            right.height(),
            |x, y| *right.get_pixel(x, y),
            threshold,
        );
    }
    compare_rgba_with_threshold(&left.to_rgba8(), &right.to_rgba8(), threshold)
}

fn is_sixteen_bit(image: &DynamicImage) -> bool {
    matches!(
        image,
        DynamicImage::ImageLuma16(_)
            | DynamicImage::ImageLumaA16(_)
            | DynamicImage::ImageRgb16(_)
            | DynamicImage::ImageRgba16(_)
    )
}

/// Compare two RGBA buffers. Missing pixels (when dimensions differ) count as
/// changed, which makes the ratio meaningful for resized exports.
pub fn compare_rgba(left: &RgbaImage, right: &RgbaImage) -> ImageDiff {
    compare_rgba_with_threshold(left, right, 0.0)
}

/// Compare two RGBA buffers using a perceptual (YIQ) color distance.
/// `threshold` is in 0..=1, matching pixelmatch's tolerance: 0 counts every
/// visible color change, while larger values ignore subtle differences.
/// Semi-transparent pixels are composited over white before comparison, so
/// invisible RGB values under fully transparent pixels do not count, and an
/// alpha change contributes in proportion to its visible effect.
pub fn compare_rgba_with_threshold(
    left: &RgbaImage,
    right: &RgbaImage,
    threshold: f64,
) -> ImageDiff {
    compare_buffers(
        left.width(),
        left.height(),
        |x, y| *left.get_pixel(x, y),
        right.width(),
        right.height(),
        |x, y| *right.get_pixel(x, y),
        threshold,
    )
}

fn compare_buffers<P, LF, RF>(
    left_width: u32,
    left_height: u32,
    left_pixel: LF,
    right_width: u32,
    right_height: u32,
    right_pixel: RF,
    threshold: f64,
) -> ImageDiff
where
    P: ComparePixel,
    LF: Fn(u32, u32) -> P,
    RF: Fn(u32, u32) -> P,
{
    let width = left_width.max(right_width);
    let height = left_height.max(right_height);
    let total_pixels = u64::from(width) * u64::from(height);
    let normalized_threshold = normalize_threshold(threshold);
    let max_delta = 35_215.0 * normalized_threshold * normalized_threshold;
    let cell = if width.max(height) > 256 { 16 } else { 1 };
    let grid_width = width.div_ceil(cell) as usize;
    let grid_height = height.div_ceil(cell) as usize;
    let mut changed_cells = vec![false; grid_width * grid_height];

    let mut differing_pixels = 0u64;
    let mut max_channel_delta = 0u8;
    let mut min_x = u32::MAX;
    let mut min_y = u32::MAX;
    let mut max_x = 0u32;
    let mut max_y = 0u32;

    for y in 0..height {
        for x in 0..width {
            let left = (x < left_width && y < left_height).then(|| left_pixel(x, y));
            let right = (x < right_width && y < right_height).then(|| right_pixel(x, y));

            let (differing, channel_delta) = match (left, right) {
                (Some(a), Some(b)) => (a.yiq_delta(b) > max_delta, a.channel_delta(b)),
                _ => (true, 255),
            };

            if differing {
                differing_pixels += 1;
                changed_cells[(y / cell) as usize * grid_width + (x / cell) as usize] = true;
                max_channel_delta = max_channel_delta.max(channel_delta);
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
            }
        }
    }

    let bounding_box = (differing_pixels > 0).then(|| BoundingBox {
        x: min_x,
        y: min_y,
        width: max_x - min_x + 1,
        height: max_y - min_y + 1,
    });

    let (regions, regions_truncated) = merge_changed_regions(
        &mut changed_cells,
        grid_width,
        grid_height,
        cell,
        width,
        height,
    );

    ImageDiff {
        left_width,
        left_height,
        right_width,
        right_height,
        differing_pixels,
        total_pixels,
        diff_ratio: if total_pixels == 0 {
            0.0
        } else {
            differing_pixels as f64 / total_pixels as f64
        },
        max_channel_delta,
        bounding_box,
        regions,
        regions_truncated,
        metadata: Vec::new(),
        metadata_only: false,
        animation: None,
    }
}

/// Pixel comparison summary used for animated frame comparison. Unlike
/// [`compare_rgba_with_threshold`] it does not allocate changed-region grids.
pub(crate) struct FramePixelStats {
    pub differing_pixels: u64,
    pub total_pixels: u64,
    pub max_channel_delta: u8,
}

pub(crate) fn compare_frame_buffers(
    left: &RgbaImage,
    right: &RgbaImage,
    threshold: f64,
) -> FramePixelStats {
    let width = left.width().max(right.width());
    let height = left.height().max(right.height());
    let total_pixels = u64::from(width).saturating_mul(u64::from(height));
    let normalized_threshold = normalize_threshold(threshold);
    let max_delta = 35_215.0 * normalized_threshold * normalized_threshold;
    let mut differing_pixels = 0u64;
    let mut max_channel_delta = 0u8;
    for y in 0..height {
        for x in 0..width {
            let left_pixel = (x < left.width() && y < left.height()).then(|| *left.get_pixel(x, y));
            let right_pixel =
                (x < right.width() && y < right.height()).then(|| *right.get_pixel(x, y));
            let (differing, channel_delta) = match (left_pixel, right_pixel) {
                (Some(a), Some(b)) => (a.yiq_delta(b) > max_delta, a.channel_delta(b)),
                _ => (true, 255),
            };
            if differing {
                differing_pixels += 1;
                max_channel_delta = max_channel_delta.max(channel_delta);
            }
        }
    }
    FramePixelStats {
        differing_pixels,
        total_pixels,
        max_channel_delta,
    }
}

fn normalize_threshold(threshold: f64) -> f64 {
    if threshold.is_nan() {
        0.0
    } else {
        threshold.clamp(0.0, 1.0)
    }
}

trait ComparePixel: Copy {
    fn channel_delta(self, other: Self) -> u8;
    fn yiq_delta(self, other: Self) -> f64;
}

impl ComparePixel for Rgba<u8> {
    fn channel_delta(self, other: Self) -> u8 {
        self.0
            .iter()
            .zip(other.0.iter())
            .map(|(a, b)| a.abs_diff(*b))
            .max()
            .unwrap_or(0)
    }

    fn yiq_delta(self, other: Self) -> f64 {
        if self.0 == other.0 {
            return 0.0;
        }
        yiq_distance(composite_u8(self), composite_u8(other))
    }
}

impl ComparePixel for Rgba<u16> {
    fn channel_delta(self, other: Self) -> u8 {
        let delta = self
            .0
            .iter()
            .zip(other.0.iter())
            .map(|(a, b)| a.abs_diff(*b))
            .max()
            .unwrap_or(0);
        // Scale to 0..=255 rounding up so any nonzero 16-bit change is visible.
        (u64::from(delta) * 255).div_ceil(65_535) as u8
    }

    fn yiq_delta(self, other: Self) -> f64 {
        if self.0 == other.0 {
            return 0.0;
        }
        yiq_distance(composite_u16(self), composite_u16(other))
    }
}

const WHITE_BACKGROUND: f64 = 255.0;
const SIXTEEN_TO_EIGHT: f64 = 257.0;

fn composite_channel(channel: f64, alpha: f64) -> f64 {
    if alpha >= 1.0 {
        channel
    } else {
        WHITE_BACKGROUND + (channel - WHITE_BACKGROUND) * alpha
    }
}

fn composite_u8(pixel: Rgba<u8>) -> [f64; 3] {
    let alpha = f64::from(pixel[3]) / 255.0;
    [
        composite_channel(f64::from(pixel[0]), alpha),
        composite_channel(f64::from(pixel[1]), alpha),
        composite_channel(f64::from(pixel[2]), alpha),
    ]
}

fn composite_u16(pixel: Rgba<u16>) -> [f64; 3] {
    let alpha = f64::from(pixel[3]) / 65_535.0;
    [
        composite_channel(f64::from(pixel[0]) / SIXTEEN_TO_EIGHT, alpha),
        composite_channel(f64::from(pixel[1]) / SIXTEEN_TO_EIGHT, alpha),
        composite_channel(f64::from(pixel[2]) / SIXTEEN_TO_EIGHT, alpha),
    ]
}

/// Maximum per-channel difference after compositing both RGBA pixels over
/// white. Zero means the pixels look identical even if their hidden RGB or
/// alpha bytes differ.
pub(crate) fn visible_channel_delta(left: &Rgba<u8>, right: &Rgba<u8>) -> f64 {
    if left.0 == right.0 {
        return 0.0;
    }
    let left = composite_u8(*left);
    let right = composite_u8(*right);
    left.iter()
        .zip(right.iter())
        .map(|(a, b)| (a - b).abs())
        .fold(0.0, f64::max)
}

fn yiq_distance(left: [f64; 3], right: [f64; 3]) -> f64 {
    let dr = left[0] - right[0];
    let dg = left[1] - right[1];
    let db = left[2] - right[2];
    let y = 0.298_895_31 * dr + 0.586_622_47 * dg + 0.114_482_23 * db;
    let i = 0.595_977_99 * dr - 0.274_176_10 * dg - 0.321_801_89 * db;
    let q = 0.211_470_17 * dr - 0.522_617_11 * dg + 0.311_146_94 * db;
    0.5053 * y * y + 0.299 * i * i + 0.1957 * q * q
}

const MAX_REGIONS: usize = 200;

/// Merge adjacent changed grid cells into one bounding box per 4-connected
/// component. Components are emitted in deterministic row-major order of their
/// first changed cell.
fn merge_changed_regions(
    grid: &mut [bool],
    grid_width: usize,
    grid_height: usize,
    cell: u32,
    width: u32,
    height: u32,
) -> (Vec<BoundingBox>, bool) {
    let mut regions: Vec<BoundingBox> = Vec::new();
    let mut truncated = false;
    let mut stack: Vec<(usize, usize)> = Vec::new();

    'scan: for start_y in 0..grid_height {
        for start_x in 0..grid_width {
            let index = start_y * grid_width + start_x;
            if !grid[index] {
                continue;
            }
            if regions.len() >= MAX_REGIONS {
                truncated = true;
                break 'scan;
            }

            grid[index] = false;
            stack.clear();
            stack.push((start_x, start_y));
            let mut min_x = start_x;
            let mut max_x = start_x;
            let mut min_y = start_y;
            let mut max_y = start_y;

            while let Some((grid_x, grid_y)) = stack.pop() {
                min_x = min_x.min(grid_x);
                max_x = max_x.max(grid_x);
                min_y = min_y.min(grid_y);
                max_y = max_y.max(grid_y);
                let neighbors = [
                    grid_x.checked_sub(1).map(|x| (x, grid_y)),
                    (grid_x + 1 < grid_width).then_some((grid_x + 1, grid_y)),
                    grid_y.checked_sub(1).map(|y| (grid_x, y)),
                    (grid_y + 1 < grid_height).then_some((grid_x, grid_y + 1)),
                ];
                for (neighbor_x, neighbor_y) in neighbors.into_iter().flatten() {
                    let neighbor = neighbor_y * grid_width + neighbor_x;
                    if grid[neighbor] {
                        grid[neighbor] = false;
                        stack.push((neighbor_x, neighbor_y));
                    }
                }
            }

            let cell_size = u64::from(cell);
            let x0 = (min_x as u64 * cell_size).min(u64::from(width)) as u32;
            let y0 = (min_y as u64 * cell_size).min(u64::from(height)) as u32;
            let x1 = ((max_x as u64 + 1) * cell_size).min(u64::from(width)) as u32;
            let y1 = ((max_y as u64 + 1) * cell_size).min(u64::from(height)) as u32;
            if x1 > x0 && y1 > y0 {
                regions.push(BoundingBox {
                    x: x0,
                    y: y0,
                    width: x1 - x0,
                    height: y1 - y0,
                });
            }
        }
    }

    (regions, truncated)
}

/// Coarse changed regions in pixel coordinates, suitable for drawing vector
/// rectangles on a PDF page. Adjacent cells with visible differences are
/// merged into connected components in deterministic row-major order.
pub fn diff_rectangles(left: &RgbaImage, right: &RgbaImage, cell: u32) -> Vec<BoundingBox> {
    if cell == 0 {
        return Vec::new();
    }
    let width = left.width().max(right.width());
    let height = left.height().max(right.height());
    if width == 0 || height == 0 {
        return Vec::new();
    }
    let grid_width = width.div_ceil(cell) as usize;
    let grid_height = height.div_ceil(cell) as usize;
    let mut grid = vec![false; grid_width * grid_height];

    for grid_y in 0..grid_height {
        let y_start = (grid_y as u64 * u64::from(cell)).min(u64::from(height)) as u32;
        let y_end = ((grid_y as u64 + 1) * u64::from(cell))
            .min(u64::from(height))
            .max(u64::from(y_start)) as u32;
        for grid_x in 0..grid_width {
            let x_start = (grid_x as u64 * u64::from(cell)).min(u64::from(width)) as u32;
            let x_end = ((grid_x as u64 + 1) * u64::from(cell))
                .min(u64::from(width))
                .max(u64::from(x_start)) as u32;
            let mut changed = false;
            'pixels: for py in y_start..y_end {
                for px in x_start..x_end {
                    let left_pixel =
                        (px < left.width() && py < left.height()).then(|| left.get_pixel(px, py));
                    let right_pixel = (px < right.width() && py < right.height())
                        .then(|| right.get_pixel(px, py));
                    let differs = match (left_pixel, right_pixel) {
                        (Some(a), Some(b)) => visible_channel_delta(a, b) > 0.0,
                        _ => true,
                    };
                    if differs {
                        changed = true;
                        break 'pixels;
                    }
                }
            }
            if changed {
                grid[grid_y * grid_width + grid_x] = true;
            }
        }
    }

    merge_changed_regions(&mut grid, grid_width, grid_height, cell, width, height).0
}

#[cfg(test)]
#[path = "../../tests/unit/diff/image.rs"]
mod tests;
