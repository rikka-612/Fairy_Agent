//! Keep the generic resize kernels and pixel loops optimized in Fairy's dev build.
use ab_glyph::{Font, FontVec, ScaleFont, point};
use fast_image_resize::{
    FilterType, ResizeAlg, ResizeOptions,
    images::{CroppedImage, CroppedImageMut},
};
use image::{DynamicImage, Rgba, RgbaImage};

pub use fast_image_resize::Resizer;

fn options() -> ResizeOptions {
    // Captures are BGRA. The unused alpha byte can be zero even on opaque windows.
    ResizeOptions::new()
        .resize_alg(ResizeAlg::Convolution(FilterType::Bilinear))
        .use_alpha(false)
}

pub fn detector_input(
    resizer: &mut Resizer,
    image: &DynamicImage,
    edge: usize,
    w: usize,
    h: usize,
) -> Result<Vec<f32>, String> {
    let mut small = RgbaImage::new(w as u32, h as u32);
    resizer
        .resize(image, &mut small, &options())
        .map_err(|e| e.to_string())?;
    let plane = edge * edge;
    let mut input = vec![114. / 255.; 3 * plane];
    let (dx, dy) = ((edge - w) / 2, (edge - h) / 2);
    for (y, row) in small
        .as_raw()
        .as_chunks::<4>()
        .0
        .chunks_exact(w)
        .enumerate()
    {
        let at = (dy + y) * edge + dx;
        for (x, &[b, g, r, _]) in row.iter().enumerate() {
            input[at + x] = r as f32 / 255.;
            input[plane + at + x] = g as f32 / 255.;
            input[2 * plane + at + x] = b as f32 / 255.;
        }
    }
    Ok(input)
}

/// Fit a crop directly into its cell without allocating a copy of either region.
pub fn draw_tile(
    resizer: &mut Resizer,
    image: &DynamicImage,
    [x, y, sw, sh]: [u32; 4],
    sheet: &mut RgbaImage,
    [left, top, w, h]: [u32; 4],
) -> Result<(), String> {
    let scale = (w as f64 / sw as f64).min(h as f64 / sh as f64);
    let tw = ((sw as f64 * scale).round() as u32).max(1);
    let th = ((sh as f64 * scale).round() as u32).max(1);
    let src = CroppedImage::new(image, x, y, sw, sh).map_err(|e| e.to_string())?;
    let mut dst = CroppedImageMut::new(sheet, left + (w - tw) / 2, top + (h - th) / 2, tw, th)
        .map_err(|e| e.to_string())?;
    resizer
        .resize(&src, &mut dst, &options())
        .map_err(|e| e.to_string())
}

/// The sheet already has a white background. Draw only the glyphs in the header.
pub fn draw_id(sheet: &mut RgbaImage, font: &FontVec, id: usize, [x, y, w, h]: [u32; 4]) {
    let label = format!("v{id}");
    let size = h as f32 * 0.84;
    let scaled = font.as_scaled(size);
    let width: f32 = label
        .chars()
        .map(|c| scaled.h_advance(scaled.glyph_id(c)))
        .sum();
    let mut left = x as f32 + (w as f32 - width) / 2.;
    let baseline = y as f32 + (h as f32 - scaled.height()) / 2. + scaled.ascent();
    for ch in label.chars() {
        let glyph = scaled.glyph_id(ch);
        if let Some(outline) =
            font.outline_glyph(glyph.with_scale_and_position(size, point(left, baseline)))
        {
            let origin = outline.px_bounds().min;
            outline.draw(|dx, dy, coverage| {
                let px = (origin.x + dx as f32) as u32;
                let py = (origin.y + dy as f32) as u32;
                if (x..x + w).contains(&px) && (y..y + h).contains(&py) {
                    let v = (255. - 237. * coverage).round() as u8;
                    sheet.put_pixel(px, py, Rgba([v, v, v, 255]));
                }
            });
        }
        left += scaled.h_advance(glyph);
    }
}

mod tracking;
pub use tracking::{track_point, tracking_region};
