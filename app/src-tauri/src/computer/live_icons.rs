//! Local OmniParser icon crops for a named Live click. IDs are one-based and
//! refer only to this frame. The detector never chooses a click target.
use super::live_vision;
use crate::kit::shots;
use icon_pixels::Resizer;
use image::{DynamicImage, RgbaImage};
use ort::{ep, session::Session, value::TensorRef};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Instant,
};

const SOURCE: &str =
    "iaa2005/OmniParser-v2-icon-detect-ONNX/resolve/b2c82d53d9f464e916ac203a6803ae30452413ac/model.onnx";
const SHA256: &str = "f0d35b8d80f1c22eafb2977e835e297eeea7f3ee9ec603e75d495051a0b00f5a";
pub(crate) const MODEL_FILE: &str = "omniparser-v2-icons.onnx";
const EDGE: usize = 960;
const PLANE: usize = EDGE * EDGE;

pub(crate) struct Gallery {
    pub image: String,
    /// Center and extent in fractions of the source image, in displayed order.
    pub regions: Vec<[f64; 4]>,
    pub prepare_ms: u128,
    pub inference_ms: u128,
    pub draw_ms: u128,
    pub duration_ms: u128,
}

struct Detector {
    session: Mutex<Session>,
    font: ab_glyph::FontVec,
}

async fn detector(dir: PathBuf) -> Result<&'static Detector, String> {
    static MODEL: tokio::sync::OnceCell<Detector> = tokio::sync::OnceCell::const_new();
    MODEL
        .get_or_try_init(|| async move {
            let path = dir.join(MODEL_FILE);
            if !path.is_file() {
                std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
                crate::embed::model_file(&reqwest::Client::new(), SOURCE, &path, Some(SHA256)).await?;
            }
            tokio::task::spawn_blocking(move || {
                let start = Instant::now();
                let session = load(&path).map_err(|e| e.to_string())?;
                crate::log!("Live icon detector ready in {} ms", start.elapsed().as_millis());
                let font = shots::font().ok_or("无法加载图册编号字体")?;
                Ok(Detector { session: Mutex::new(session), font })
            })
            .await
            .map_err(|e| e.to_string())?
        })
        .await
}

fn load(path: &std::path::Path) -> ort::Result<Session> {
    // OAR and the icon detector must share the process-wide ORT environment.
    let env = oar_ocr::core::inference::initialize_ort_environment()?;
    let gpu = ep::DirectML::default().with_performance_preference(ep::directml::PerformancePreference::HighPerformance);
    let mut builder = Session::builder(&env)?
        .with_memory_pattern(false)?
        .with_dimension_override("batch", 1)?
        .with_dimension_override("width", EDGE as i64)?
        .with_dimension_override("height", EDGE as i64)?;
    // ORT normally continues on CPU if DirectML registration fails.
    match gpu.build().register(&mut builder) {
        Ok(()) => crate::log!("Live icon detector: DirectML registered"),
        Err(e) => crate::log!("Live icon detector: CPU (DirectML unavailable: {e})"),
    }
    let mut session = builder.commit_from_file(path)?;
    // Compile the GPU graph once, away from the first decision.
    infer(&mut session, &vec![0.; 3 * PLANE])?;
    Ok(session)
}

pub(crate) fn warm(dir: PathBuf) {
    tauri::async_runtime::spawn(async move {
        if let Err(e) = detector(dir).await { crate::log!("Live icon detector: {e}"); }
    });
}

#[derive(Clone, Copy)]
struct Rect {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

impl Rect {
    fn iou(self, b: Self) -> f32 {
        let w = ((self.x + self.w).min(b.x + b.w) - self.x.max(b.x)).max(0.);
        let h = ((self.y + self.h).min(b.y + b.h) - self.y.max(b.y)).max(0.);
        w * h / (self.w * self.h + b.w * b.h - w * h)
    }
}

fn infer(session: &mut Session, pixels: &[f32]) -> ort::Result<Vec<Rect>> {
    let input = TensorRef::from_array_view(([1, 3, EDGE, EDGE], pixels))?;
    let outputs = session.run(ort::inputs![input])?;
    let (_, data) = outputs[0].try_extract_tensor::<f32>()?;
    // YOLO11's single-class output is [cx, cy, width, height, icon score].
    let n = data.len() / 5;
    let scores = &data[4 * n..];
    let mut ids: Vec<_> = (0..n).filter(|&i| scores[i] >= 0.05).collect();
    ids.sort_by(|&i, &j| scores[j].total_cmp(&scores[i]));
    let mut boxes = Vec::<Rect>::new();
    for i in ids {
        let (w, h) = (data[2 * n + i], data[3 * n + i]);
        let r = Rect { x: data[i] - w / 2., y: data[n + i] - h / 2., w, h };
        if !boxes.iter().any(|b| b.iou(r) > 0.5) {
            boxes.push(r);
        }
    }
    Ok(boxes)
}

impl Detector {
    fn detect(&self, image: &DynamicImage, resizer: &mut Resizer) -> Result<(Vec<Rect>, u128, u128), String> {
        let prepare = Instant::now();
        let scale = EDGE as f32 / image.width().max(image.height()) as f32;
        let w = ((image.width() as f32 * scale).round() as usize).max(1);
        let h = ((image.height() as f32 * scale).round() as usize).max(1);
        let (dx, dy) = ((EDGE - w) / 2, (EDGE - h) / 2);
        let input = icon_pixels::detector_input(resizer, image, EDGE, w, h)?;
        let prepare_ms = prepare.elapsed().as_millis();
        let mut session = self.session.lock().unwrap();
        let inference = Instant::now();
        let mut boxes = infer(&mut session, &input).map_err(|e| e.to_string())?;
        let inference_ms = inference.elapsed().as_millis();
        drop(session);
        for b in &mut boxes {
            b.x = (b.x - dx as f32) / scale;
            b.y = (b.y - dy as f32) / scale;
            b.w /= scale;
            b.h /= scale;
        }
        boxes.sort_by_key(|b| (((b.y + b.h / 2.) / 20.) as i32, (b.x + b.w / 2.) as i32));
        Ok((boxes, prepare_ms, inference_ms))
    }
}

fn draw(image: &DynamicImage, boxes: &[Rect], font: &ab_glyph::FontVec, resizer: &mut Resizer) -> Result<String, String> {
    let (iw, ih) = (image.width(), image.height());
    let cols = (boxes.len() as f64).sqrt().ceil() as u32;
    let rows = (boxes.len() as u32).div_ceil(cols);
    let (w, h) = (1024 / cols, 1024 / rows);
    let top = (0.27 * h as f32).round() as u32;
    let mut sheet = RgbaImage::from_raw(cols * w, rows * h, vec![255; (cols * w * rows * h * 4) as usize]).unwrap();
    let tw = w.saturating_sub(12).max(1);
    let th = (h - top).saturating_sub(10).max(1);
    for (i, b) in boxes.iter().enumerate() {
        let (ox, oy) = (i as u32 % cols * w, i as u32 / cols * h);
        let x = (b.x.round() as u32).saturating_sub(1);
        let y = (b.y.round() as u32).saturating_sub(1);
        let right = ((b.x + b.w).round() as u32 + 1).min(iw);
        let bottom = ((b.y + b.h).round() as u32 + 1).min(ih);
        icon_pixels::draw_tile(resizer, image, [x, y, right - x, bottom - y], &mut sheet,
            [ox + (w - tw) / 2, oy + top + (h - top - th) / 2, tw, th])?;
        icon_pixels::draw_id(&mut sheet, font, i + 1, [ox, oy, w, top]);
    }
    Ok(live_vision::url(&live_vision::encode_bgra(&sheet, 1024).map_err(|e| e.to_string())?))
}

pub(super) async fn gallery(dir: PathBuf, image: Arc<DynamicImage>) -> Result<Option<Gallery>, String> {
    let start = Instant::now();
    let model = detector(dir).await?;
    tokio::task::spawn_blocking(move || {
        let mut resizer = Resizer::new();
        let (mut boxes, prepare_ms, inference_ms) = model.detect(&image, &mut resizer)?;
        // The model also sees letterbox padding, which has no window coordinates.
        boxes.retain(|b| {
            (0.0..image.width() as f32).contains(&(b.x + b.w / 2.))
                && (0.0..image.height() as f32).contains(&(b.y + b.h / 2.))
        });
        if boxes.is_empty() {
            return Ok(None);
        }
        let (w, h) = (image.width() as f64, image.height() as f64);
        let regions: Vec<_> = boxes.iter().map(|b| [
            (b.x + b.w / 2.) as f64 / w, (b.y + b.h / 2.) as f64 / h,
            b.w as f64 / w, b.h as f64 / h,
        ]).collect();
        let drawing = Instant::now();
        let image = draw(&image, &boxes, &model.font, &mut resizer)?;
        Ok(Some(Gallery { image, regions, prepare_ms, inference_ms,
            draw_ms: drawing.elapsed().as_millis(), duration_ms: start.elapsed().as_millis() }))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    #[test]
    fn icon_input_preserves_bgra_even_when_capture_alpha_is_zero() {
        let frame = DynamicImage::ImageRgba8(RgbaImage::from_pixel(8, 4, Rgba([10, 50, 200, 0])));
        let input = icon_pixels::detector_input(&mut Resizer::new(), &frame, 4, 4, 2).unwrap();
        for (plane, byte) in input.chunks_exact(16).zip([200., 50., 10.]) {
            assert_eq!(plane[..4], [114. / 255.; 4]);
            assert_eq!(plane[4..12], [byte / 255.; 8]);
            assert_eq!(plane[12..], [114. / 255.; 4]);
        }
    }

    #[test]
    fn gallery_tile_samples_only_its_crop_and_keeps_the_header_clear() {
        let white = Rgba([255; 4]);
        let ink = Rgba([40, 80, 120, 255]);
        let frame = DynamicImage::ImageRgba8(RgbaImage::from_fn(8, 4, |x, _| {
            if x < 4 { white } else { ink }
        }));
        let mut sheet = RgbaImage::from_pixel(10, 8, white);
        icon_pixels::draw_tile(&mut Resizer::new(), &frame, [4, 0, 4, 4], &mut sheet, [1, 2, 8, 6]).unwrap();
        for (x, y, &pixel) in sheet.enumerate_pixels() {
            assert_eq!(pixel, if (2..8).contains(&x) && y >= 2 { ink } else { white });
        }
    }
}
