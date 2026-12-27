//! Literal text locations on the original window image sent to Live as a preview.
use super::{WindowGeometry, extra::squash};
use crate::kit::ocr::Line;

#[derive(Clone, Copy, Debug)]
pub(super) struct Hit<'a> {
    pub label: &'a str,
    pub line: &'a str,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub matched: bool,
}

// Keep separate occurrences even when the OCR engine merged adjacent buttons into one line.
pub(super) fn candidates<'a>(lines: &'a [Line], name: &str) -> Vec<Hit<'a>> {
    let query = squash(name);
    let query_len = query.chars().count();
    let mut hits = Vec::new();
    for line in lines {
        let text = squash(&line.text);
        let len = text.chars().count();
        let mut push = |label: &'a str, first: usize, end: usize, matched| {
            let (x, width) = if line.spans.len() == len {
                let (left, right) = (line.spans[first].0, line.spans[end - 1].1);
                ((left + right) / 2., right - left)
            } else {
                (line.x + line.w * (first + end) as f64 / (2. * len as f64), line.w * (end - first) as f64 / len as f64)
            };
            hits.push(Hit {
                line: &line.text, label, matched, x, y: line.y + line.h / 2., width, height: line.h,
            });
        };
        // A substring locates a point, not a label. Keep the original word
        // and the other candidates on the same OCR line.
        let mut chars = text.char_indices().enumerate();
        let mut first = 0;
        let mut covered = 0;
        for word in line.text.split_whitespace() {
            let end = first + word.chars().flat_map(char::to_lowercase).count();
            for (start, (byte, _)) in chars.by_ref().take(end - first) {
                if query_len != 0 && text[byte..].starts_with(&query) {
                    covered = start + query_len;
                    let label = if covered <= end { word } else { line.text.as_str() };
                    push(label, start, covered, true);
                }
            }
            if covered <= first { push(word, first, end, false); }
            first = end;
        }
    }
    hits
}

// Rank each set of identical labels once, preserving OCR order for ties.
fn ordinals(hits: &[Hit<'_>]) -> Vec<String> {
    let mut by_label = std::collections::HashMap::<&str, Vec<usize>>::new();
    for (i, hit) in hits.iter().enumerate() {
        by_label.entry(hit.label).or_default().push(i);
    }
    let mut labels = vec![String::new(); hits.len()];
    for same in by_label.values_mut().filter(|v| v.len() > 1) {
        same.sort_by(|&i, &j| hits[i].y.total_cmp(&hits[j].y));
        let mut rows: Vec<Vec<usize>> = Vec::new();
        let mut bottom = 0.;
        for &i in same.iter() {
            let hit = &hits[i];
            if rows.is_empty() || hit.y - hit.height / 2. >= bottom {
                rows.push(Vec::new());
                bottom = hit.y + hit.height / 2.;
            }
            rows.last_mut().unwrap().push(i);
        }
        let count = rows.len();
        for (row, group) in rows.iter_mut().enumerate() {
            group.sort_by(|&i, &j| hits[i].x.total_cmp(&hits[j].x));
            for (col, &i) in group.iter().enumerate() {
                labels[i] = format!("同名目标共{count}排，本项在第{}排，本排从左到右第{}个，共{}个。",
                    row + 1, col + 1, group.len());
            }
        }
    }
    labels
}

pub(super) fn labels(hits: &[Hit<'_>], geometry: WindowGeometry) -> Vec<(usize, String)> {
    let (_, _, w, h) = geometry.rect;
    let ordinals = ordinals(hits);
    hits.iter()
        .enumerate()
        .map(|(i, hit)| {
            let distance = |p: &Hit<'_>| ((p.x - hit.x) * w).powi(2) + ((p.y - hit.y) * h).powi(2);
            // Only the three nearest labels are sent. Keep stable order on ties.
            let mut near = [(f64::INFINITY, ""); 3];
            for other in hits.iter().filter(|p| p.label != hit.label) {
                let d = distance(other);
                if d >= near[2].0 { continue; }
                let at = near.partition_point(|p| p.0 <= d);
                near[at..].rotate_right(1);
                near[at] = (d, other.label);
            }
            let context = near
                .iter()
                .filter(|p| p.0.is_finite())
                .map(|p| p.1)
                .collect::<Vec<_>>()
                .join("、");
            let mut label = format!("屏幕文字「{}」 位置({:.1}%,{:.1}%) {}",
                hit.label, hit.x * 100., hit.y * 100., ordinals[i]);
            if hit.label != hit.line {
                label.push_str(&format!(" 所在行「{}」", hit.line));
            }
            label.push_str(&format!(" 邻近文字按距离由近到远为{context}"));
            (i, label)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(label: &str, x: f64, y: f64) -> Line {
        Line {
            text: label.into(),
            x,
            y,
            w: 0.2,
            h: 0.04,
            spans: vec![],
        }
    }

    #[cfg(windows)]
    #[test]
    fn bordered_controls_have_a_unique_click_inside_the_button() {
        for (png, name, x, y) in [
            (include_bytes!("../../../../eval/screen-ocr/save-dialog.png").as_slice(), "不保存", 530..669, 403..447),
            (include_bytes!("../../../../eval/screen-ocr/faceted.png").as_slice(), "下一页", 362..598, 286..350),
            (include_bytes!("../../../../eval/screen-ocr/compact.png").as_slice(), "导出 PDF", 47..199, 187..217),
            (include_bytes!("../../../../eval/screen-ocr/muted.png").as_slice(), "上一步", 650..886, 286..350),
            (include_bytes!("../../../../eval/screen-ocr/shadow.png").as_slice(), "上一步", 650..886, 286..350),
        ] {
            let mut bgra = image::load_from_memory(png).unwrap().into_rgba8();
            for p in bgra.pixels_mut() {
                p.0.swap(0, 2);
                p[3] = 0;
            }
            let (w, h) = bgra.dimensions();
            let lines = crate::kit::ocr::recognize_bgra(&bgra.into()).unwrap();
            let hits = candidates(&lines, name);
            let mut matches = hits.iter().filter(|hit| hit.matched);
            let hit = matches.next().expect(name);
            assert!(matches.next().is_none(), "{name}");
            assert!(x.contains(&((hit.x * w as f64) as u32)), "{name}: {hit:?}");
            assert!(y.contains(&((hit.y * h as f64) as u32)), "{name}: {hit:?}");
        }
    }

    #[test]
    fn substring_uses_word_positions_even_across_large_gaps() {
        let mut l = line("Go 下一 页", 0., 0.3);
        l.w = 0.9;
        l.spans = vec![
            (0., 0.05),
            (0.05, 0.10),
            (0.60, 0.70),
            (0.70, 0.80),
            (0.80, 0.90),
        ];
        let lines = [l];
        let hits = candidates(&lines, "下一页");
        assert_eq!(hits[0].label, "Go");
        assert!(hits[1].matched);
        assert!((hits[1].x - 0.75).abs() < 1e-6);
        assert!((hits[1].width - 0.30).abs() < 1e-6);
        assert!((candidates(&lines, "g O")[0].x - 0.05).abs() < 1e-6);
        assert!(!candidates(&lines, "翻页")[0].matched);
    }

    #[test]
    fn contextual_selection_keeps_the_button_separate_from_its_page_number() {
        let mut l = line("1 / 1000 下一页", 0., 0.3);
        l.w = 0.9;
        let lines = [l];
        let hits = candidates(&lines, "下一页按钮");
        assert_eq!(hits.len(), 4);
        assert!(hits.iter().all(|h| !h.matched));
        assert_eq!(hits[3].label, "下一页");
        assert!((hits[3].x - 0.75).abs() < 1e-6);
        assert!((hits[3].width - 0.30).abs() < 1e-6);
        let direct = candidates(&lines, "下一页");
        assert!(direct[3].matched);
        assert_eq!(hits[3].x, direct[3].x);
    }

    #[test]
    fn substring_does_not_hide_other_buttons_or_replace_the_recognized_word() {
        let lines = [line("是否保存 不保存 取消", 0., 0.)];
        let hits = candidates(&lines, "否");
        assert_eq!(hits.iter().map(|h| h.label).collect::<Vec<_>>(), ["是否保存", "不保存", "取消"]);
        assert_eq!(hits[1].line, "是否保存 不保存 取消");
        let lines = [line("UID: 123", 0., 0.)];
        assert_eq!(candidates(&lines, "d")[0].label, "UID:");
    }

    #[test]
    fn multiple_occurrences_on_one_line_are_not_a_unique_target() {
        let lines = [line("菜单 菜单", 0.1, 0.2)];
        let hits = candidates(&lines, "菜单");
        assert_eq!(hits.iter().filter(|h| h.matched).count(), 2);
        assert!((hits[0].x - 0.15).abs() < 1e-6);
        assert!((hits[1].x - 0.25).abs() < 1e-6);
        assert_eq!(candidates(&[line("哈哈哈", 0., 0.)], "哈哈").len(), 2);
    }

    #[test]
    fn duplicate_context_uses_visual_rows_and_pixel_distances() {
        let lines = [
            line("打开", 0.5, 0.6),
            line("打开", 0.1, 0.61),
            line("打开", 0.5, 0.1),
            line("乙", 0.4, 0.6),
            line("甲", 0.5, 0.4),
        ];
        let hits = candidates(&lines, "打开");
        let geometry = WindowGeometry {
            rect: (0., 0., 1800., 600.),
            scale: 1.,
        };
        let options = labels(&hits, geometry);
        assert!(
            options[0]
                .1
                .contains("共2排，本项在第2排，本排从左到右第2个")
        );
        assert!(options[0].1.ends_with("甲、乙"));
        assert!(!options[3].1.contains("同名"));
    }
}
