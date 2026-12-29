//! Local, two-scale normalized cross-correlation on the original window captures.
use image::{DynamicImage, GrayImage, imageops};

fn gray(image: &DynamicImage, x: u32, y: u32, width: u32, height: u32) -> GrayImage {
    let region = image.crop_imm(x, y, width, height);
    #[cfg(windows)]
    let mut region = region;
    // Window captures on Windows store BGRA in an RGBA buffer.
    #[cfg(windows)]
    if let Some(pixels) = region.as_mut_rgba8() {
        for pixel in pixels.pixels_mut() {
            pixel.0.swap(0, 2);
        }
    }
    region.into_luma8()
}

fn locate(search: &GrayImage, patch: &GrayImage, center: (u32, u32), radius: u32) -> Option<(u32, u32)> {
    let (w, h) = patch.dimensions();
    let (cx, cy) = center;
    let stride = search.width() as usize;
    let n = f64::from(w * h);
    let sum = patch.iter().map(|&v| u32::from(v)).sum::<u32>() as f64;
    let mut best = None;
    let mut score = f64::NEG_INFINITY;
    let mut distance = u32::MAX;
    for y in cy.saturating_sub(radius)..=(cy + radius).min(search.height() - h) {
        for x in cx.saturating_sub(radius)..=(cx + radius).min(search.width() - w) {
            // A patch contains at most 96 * 48 bytes. All three sums fit in u32.
            let (mut total, mut square, mut dot) = (0u32, 0u32, 0u32);
            let mut offset = y as usize * stride + x as usize;
            for row in patch.chunks_exact(w as usize) {
                let pixels = &search.as_raw()[offset..offset + w as usize];
                for (&a, &b) in row.iter().zip(pixels) {
                    let b = u32::from(b);
                    total += b;
                    square += b * b;
                    dot += u32::from(a) * b;
                }
                offset += stride;
            }
            // The template norm is constant across all candidate positions.
            let total = f64::from(total);
            let norm = (n * f64::from(square) - total * total).sqrt();
            if norm == 0.0 {
                continue;
            }
            let candidate = (n * f64::from(dot) - sum * total) / norm;
            let d = cx.abs_diff(x).pow(2) + cy.abs_diff(y).pow(2);
            if candidate > score || (candidate == score && d < distance) {
                (best, score, distance) = (Some((x, y)), candidate, d);
            }
        }
    }
    best
}

/// Preserve the point's offset within the patch, including at clipped window edges.
pub fn track_point(before: &DynamicImage, after: &DynamicImage, (x, y): (u32, u32)) -> (u32, u32) {
    const RADIUS: u32 = 160;
    let (left, top) = (x.saturating_sub(48), y.saturating_sub(24));
    let (right, bottom) = ((x + 48).min(before.width()), (y + 24).min(before.height()));
    let patch = gray(before, left, top, right - left, bottom - top);
    let (sx, sy) = (left.saturating_sub(RADIUS), top.saturating_sub(RADIUS));
    let search = gray(
        after,
        sx,
        sy,
        (right + RADIUS).min(after.width()) - sx,
        (bottom + RADIUS).min(after.height()) - sy,
    );
    let origin = (left - sx, top - sy);
    if !patch.iter().any(|v| *v != patch.as_raw()[0]) {
        return (x, y);
    }
    let half = |img: &GrayImage| imageops::thumbnail(img, img.width().div_ceil(2), img.height().div_ceil(2));
    let Some((u, v)) = locate(&half(&search), &half(&patch), (origin.0 / 2, origin.1 / 2), RADIUS / 2) else {
        return (x, y);
    };
    let (i, j) = locate(&search, &patch, (2 * u, 2 * v), 8).unwrap_or(origin);
    (x - left + sx + i, y - top + sy + j)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Luma;

    #[test]
    fn follows_translation_and_clipped_patch() {
        let screen = |cx: i32, cy: i32| {
            DynamicImage::ImageLuma8(GrayImage::from_fn(550, 300, |x, y| {
                let (dx, dy) = (x as i32 - cx, y as i32 - cy);
                Luma([if dx.abs() < 16 && dy.abs() < 9 {
                    (170 + dx + dy) as u8
                } else {
                    30
                }])
            }))
        };
        assert_eq!(
            track_point(&screen(260, 142), &screen(397, 104), (260, 142)),
            (397, 104)
        );
        assert_eq!(track_point(&screen(18, 20), &screen(65, 98), (18, 20)), (65, 98));
        assert_eq!(
            track_point(&screen(530, 275), &screen(420, 147), (530, 275)),
            (420, 147)
        );
        let blank = DynamicImage::new_luma8(550, 300);
        assert_eq!(track_point(&blank, &screen(134, 40), (140, 53)), (140, 53));
    }
}
