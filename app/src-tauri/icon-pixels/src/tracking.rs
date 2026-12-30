//! Local two-scale registration using the changes at both ends of a displacement.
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

// Compare moving the old patch here against leaving the point alone.
// A good match explains changes at BOTH locations. An identical copy that
// was already present has no change at the destination to explain.
fn candidates(
    before: &GrayImage,
    after: &GrayImage,
    origin: (u32, u32),
    size: (u32, u32),
    center: (u32, u32),
    radius: u32,
) -> impl Iterator<Item = ((u32, u32), i32, i32)> {
    let (w, h) = size;
    let stride = before.width() as usize;
    let offset = move |(x, y): (u32, u32)| y as usize * stride + x as usize;
    let (old, new) = (before.as_raw(), after.as_raw());
    let xs = center.0.saturating_sub(radius)..=(center.0 + radius).min(before.width() - w);
    let ys = center.1.saturating_sub(radius)..=(center.1 + radius).min(before.height() - h);
    ys.flat_map(move |y| {
        xs.clone().map(move |x| {
            let (mut src, mut dst) = (offset(origin), offset((x, y)));
            let (mut source_change, mut target_change, mut cost) = (0, 0, 0);
            for _ in 0..h {
                let a = &old[src..src + w as usize];
                let b = &new[src..src + w as usize];
                let c = &old[dst..dst + w as usize];
                let d = &new[dst..dst + w as usize];
                for i in 0..w as usize {
                    let s = i32::from(a[i].abs_diff(b[i]));
                    let t = i32::from(c[i].abs_diff(d[i]));
                    let e = i32::from(a[i].abs_diff(d[i]));
                    // Weight by how much changed, but also charge the full
                    // squared alignment error, including unchanged edges.
                    source_change += s * (s + t);
                    target_change += t * (s + t);
                    cost += e * (s + t + e);
                }
                src += stride;
                dst += stride;
            }
            let change = source_change.min(target_change);
            ((x, y), change - cost, change)
        })
    })
}

const RADIUS: u32 = 160;
const HALF: (u32, u32) = (48, 24);

/// Search within the same visual distance on different displays. The
/// template, fine search and returned displacement stay in physical pixels.
pub struct TrackingPatch {
    pub rect: (u32, u32, u32, u32),
    point: (u32, u32),
    scale: f64,
}

impl TrackingPatch {
    pub fn new((w, h): (u32, u32), (x, y): (u32, u32), preview_edge: u32) -> Self {
        let scale = f64::from(w.max(h)) / f64::from(preview_edge);
        let extent = |half| (f64::from(half + RADIUS) * scale).round() as u32;
        let (dx, dy) = (extent(HALF.0), extent(HALF.1));
        let (sx, sy) = (x.saturating_sub(dx), y.saturating_sub(dy));
        Self {
            rect: (sx, sy, (x + dx).min(w) - sx, (y + dy).min(h) - sy),
            point: (x - sx, y - sy),
            scale,
        }
    }

    pub fn displacement(
        &self,
        before: &DynamicImage,
        current: &DynamicImage,
    ) -> Result<(f64, f64), String> {
        let (x, y, w, h) = self.rect;
        if (current.width(), current.height()) != (w, h) {
            return Err("截图尺寸已变化，点击未发送".into());
        }
        let old = gray(before, x, y, w, h);
        let new = gray(current, 0, 0, w, h);
        let (px, py) = self.point;
        if self.scale == 1. {
            let (u, v) = locate(&old, &new, self.point);
            return Ok((f64::from(u) - f64::from(px), f64::from(v) - f64::from(py)));
        }
        let shrink = |n| (f64::from(n) / self.scale).round() as u32;
        let (sw, sh) = (shrink(w).max(1), shrink(h).max(1));
        let small = |img: &GrayImage| imageops::resize(img, sw, sh, imageops::FilterType::Triangle);
        let p = (shrink(px).min(sw - 1), shrink(py).min(sh - 1));
        let (u, v) = locate(&small(&old), &small(&new), p);
        if (u, v) == p {
            return Ok((0., 0.));
        }

        // Resolve rounding in the original pixels, preserving the chosen offset.
        let origin = (px.saturating_sub(HALF.0), py.saturating_sub(HALF.1));
        let size = (
            (px + HALF.0).min(w) - origin.0,
            (py + HALF.1).min(h) - origin.1,
        );
        let project =
            |x, a, b| (f64::from(x) + (f64::from(b) - f64::from(a)) * self.scale).round() as u32;
        let expected = (
            project(origin.0, p.0, u).min(w - size.0),
            project(origin.1, p.1, v).min(h - size.1),
        );
        let (best, _, _) = candidates(
            &old,
            &new,
            origin,
            size,
            expected,
            (self.scale / 2.).ceil() as u32,
        )
        .min_by_key(|&((x, y), gain, change)| {
            (
                change - gain,
                x.abs_diff(expected.0) + y.abs_diff(expected.1),
            )
        })
        .unwrap();
        Ok((
            f64::from(best.0) - f64::from(origin.0),
            f64::from(best.1) - f64::from(origin.1),
        ))
    }
}

pub fn track_point(before: &DynamicImage, after: &DynamicImage, point: (u32, u32)) -> (u32, u32) {
    let (w, h) = (before.width(), before.height());
    let patch = TrackingPatch::new((w, h), point, w.max(h));
    let (x, y, cw, ch) = patch.rect;
    let (u, v) = locate(
        &gray(before, x, y, cw, ch),
        &gray(after, x, y, cw, ch),
        patch.point,
    );
    (x + u, y + v)
}

/// Preserve the point's offset within the patch, including at clipped window edges.
fn locate(old: &GrayImage, new: &GrayImage, (x, y): (u32, u32)) -> (u32, u32) {
    const SCALE: u32 = 4;
    let (left, top) = (x.saturating_sub(HALF.0), y.saturating_sub(HALF.1));
    let (right, bottom) = (
        (x + HALF.0).min(old.width()),
        (y + HALF.1).min(old.height()),
    );
    let (w, h) = (right - left, bottom - top);
    let origin = (left, top);
    let patch = |im: &GrayImage| imageops::crop_imm(im, origin.0, origin.1, w, h).to_image();
    let source = patch(old);
    // An unchanged source makes the maximum possible gain zero.
    if source.iter().all(|v| *v == source.as_raw()[0]) || source == patch(new) {
        return (x, y);
    }
    let small = |im: &GrayImage| {
        imageops::resize(
            im,
            im.width().div_ceil(SCALE),
            im.height().div_ceil(SCALE),
            imageops::FilterType::Triangle,
        )
    };
    let start = (origin.0 / SCALE, origin.1 / SCALE);
    // Keep a second peak outside the first refinement window. Two
    // similar controls may move together but alias at the coarse scale.
    let distance = |(x, y): (u32, u32), (u, v)| x.abs_diff(u).pow(2) + y.abs_diff(v).pow(2);
    let (a, b) = (small(old), small(new));
    let (sw, sh) = (w.div_ceil(SCALE), h.div_ceil(SCALE));
    let search = |pad: u32| {
        let offset = (start.0 - pad, start.1);
        candidates(&a, &b, offset, (sw + 2 * pad, sh), offset, RADIUS / SCALE).map(
            move |((x, y), gain, _)| {
                let p = (x + pad, y);
                (gain, std::cmp::Reverse(distance(p, start)), p)
            },
        )
    };
    let peaks: Vec<_> = search(0).collect();
    let first = peaks.iter().max().unwrap().2;
    let second = peaks
        .iter()
        .filter(|&&(_, _, (u, v))| u.abs_diff(first.0) > 1 || v.abs_diff(first.1) > 1)
        .max()
        .map(|p| p.2);

    // A point beside text can see the same suffix in multiple rows. Use
    // more of the line to propose a displacement, keeping the original
    // point and patch for the final comparison.
    let pad = (sw / 2).min(start.0).min(a.width() - sw - start.0);
    let wide = (pad > 0)
        .then(|| search(pad).max().unwrap().2)
        .filter(|p| *p != first && Some(*p) != second);

    // Compare the fraction of change explained at native resolution, so
    // the larger change doesn't automatically win. Staying put gains zero.
    let (mut best, mut score) = (origin, 0.0);
    for (u, v) in std::iter::once(first).chain(second).chain(wide) {
        let center = (u * SCALE, v * SCALE);
        for (p, gain, change) in candidates(old, new, origin, (w, h), center, SCALE) {
            let fraction = f64::from(gain) / f64::from(change.max(1));
            if fraction > score
                || (fraction == score && distance(p, origin) < distance(best, origin))
            {
                (best, score) = (p, fraction);
            }
        }
    }
    let (i, j) = best;
    (x - left + i, y - top + j)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Luma;

    fn tiles(xs: &[u32]) -> DynamicImage {
        DynamicImage::ImageLuma8(GrayImage::from_fn(560, 164, |x, y| {
            let tile = xs
                .iter()
                .any(|&cx| x.abs_diff(cx) < 30 && y.abs_diff(82) < 14);
            Luma([if tile { 44 } else { 220 }])
        }))
    }

    #[test]
    fn local_capture_preserves_full_frame_tracking_at_the_center_and_edges() {
        for (p, q) in [(287, 424), (5, 57), (550, 471), (419, 419)] {
            let before = tiles(&[p]);
            let after = tiles(&[q]);
            let patch = TrackingPatch::new((560, 164), (p, 78), 560);
            let (x, y, w, h) = patch.rect;
            let (dx, dy) = patch
                .displacement(&before, &after.crop_imm(x, y, w, h))
                .unwrap();
            let (u, v) = track_point(&before, &after, (p, 78));
            assert_eq!((f64::from(p) + dx, 78. + dy), (f64::from(u), f64::from(v)));
        }
        assert_eq!(
            TrackingPatch::new((3226, 1930), (810, 1530), 3226).rect,
            (602, 1346, 416, 368)
        );
        assert_eq!(
            TrackingPatch::new((3226, 1930), (3225, 1929), 3226).rect,
            (3017, 1745, 209, 185)
        );
    }

    #[test]
    fn preview_scale_extends_the_search_without_rounding_the_displacement() {
        let before = tiles(&[133]);
        let after = tiles(&[328]);
        for edge in [280, 350] {
            let patch = TrackingPatch::new((560, 164), (140, 78), edge);
            let (x, y, w, h) = patch.rect;
            let current = after.crop_imm(x, y, w, h);
            assert_eq!(patch.displacement(&before, &current).unwrap(), (195., 0.));
            assert!(
                patch
                    .displacement(&before, &after.crop_imm(x, y, w - 1, h))
                    .is_err()
            );
        }
    }

    #[test]
    fn an_existing_copy_is_not_evidence_of_motion() {
        let before = tiles(&[160, 280]);
        // The old copy is closer than the moved tile.
        assert_eq!(
            track_point(&before, &tiles(&[160, 424]), (287, 78)),
            (431, 78)
        );
        assert_eq!(track_point(&before, &tiles(&[160]), (287, 78)), (287, 78));
    }

    #[test]
    fn solid_tile_keeps_the_click_offset_when_its_edges_move() {
        let before = tiles(&[280]);
        for cx in [272, 281, 295, 356] {
            assert_eq!(
                track_point(&before, &tiles(&[cx]), (292, 82)),
                (cx + 12, 82)
            );
        }
    }

    #[test]
    fn a_new_overlay_does_not_move_the_background_to_another_copy() {
        let grid = |overlay: bool| {
            DynamicImage::ImageLuma8(GrayImage::from_fn(460, 290, |x, y| {
                let covered = overlay && x.abs_diff(201) <= 53 && y.abs_diff(152) <= 31;
                Luma([if covered {
                    18
                } else if x % 34 < 2 || y % 28 < 2 {
                    100
                } else {
                    224
                }])
            }))
        };
        assert_eq!(
            track_point(&grid(false), &grid(true), (201, 152)),
            (201, 152)
        );
    }

    #[test]
    fn scroll_keeps_the_target_with_its_surroundings() {
        let list = |offset: u32| {
            DynamicImage::ImageLuma8(GrayImage::from_fn(340, 400, |x, y| {
                let y = y + offset;
                let button = x.abs_diff(160) < 30 && (y.abs_diff(160) < 12 || y.abs_diff(253) < 12);
                Luma([if button {
                    48
                } else if y % 34 < 3 {
                    152
                } else {
                    237
                }])
            }))
        };
        assert_eq!(track_point(&list(0), &list(81), (164, 160)), (164, 79));
    }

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
        assert_eq!(
            track_point(&screen(18, 20), &screen(65, 98), (18, 20)),
            (65, 98)
        );
        assert_eq!(
            track_point(&screen(530, 275), &screen(420, 147), (530, 275)),
            (420, 147)
        );
        let blank = DynamicImage::new_luma8(550, 300);
        assert_eq!(track_point(&blank, &screen(134, 40), (140, 53)), (140, 53));
    }
}
