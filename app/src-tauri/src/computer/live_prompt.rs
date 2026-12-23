//! Keep the active task's text and tool receipts intact. Only project the
//! visual attachments needed by the next request.
use serde_json::{Value, json};
use std::time::Instant;

// Relative to a monotonic clock, including prewarmed frames received
// before the first projection. Never persist a changing age in history.
fn tick(at: Instant) -> i64 {
    static ORIGIN: std::sync::LazyLock<Instant> = std::sync::LazyLock::new(Instant::now);
    at.saturating_duration_since(*ORIGIN).as_millis() as i64
        - ORIGIN.saturating_duration_since(at).as_millis() as i64
}

pub(super) fn stamp(item: &mut Value, at: Instant) {
    item["_live_frame_ms"] = json!(tick(at));
}

fn picture(m: &Value) -> bool {
    m["content"]
        .as_array()
        .is_some_and(|blocks| blocks.iter().any(|p| p["type"] == "image_url"))
}

// Compare two real observations of the same window. Never attach a
// historical frame on its own or expose its old control/snapshot IDs.
fn compare_frame(history: &[Value], i: usize, current: &mut Value, responsive: bool) -> Option<bool> {
    let m = &history[i];
    let window = m.get("_live_window")?.as_array()?;
    let stamp = m["_live_frame_ms"].as_i64()?;
    let older = history[..i].iter().rev().find(|p| p["_live_snapshot"].is_number() && picture(p))?;
    let gap = stamp.checked_sub(older["_live_frame_ms"].as_i64()?)?;
    if older["_live_window"].as_array()? != window || !(1..=5000).contains(&gap)
        || tick(Instant::now()).saturating_sub(older["_live_frame_ms"].as_i64()?) > 5000 {
        return None;
    }
    let prior = older["content"].as_array()?.iter().find(|p| p["type"] == "image_url")?;
    let blocks = current["content"].as_array_mut()?;
    let latest = blocks.iter().find(|p| p["type"] == "image_url")?;
    if latest["image_url"]["url"].as_str()? == prior["image_url"]["url"].as_str()? {
        blocks.push(json!({"type":"text","text":format!("与前 {gap}ms 的窗口截图完全相同。结合预期效果判断操作是否生效。")}));
        return Some(false);
    }
    if !responsive { return None; }
    blocks.insert(0, prior.clone());
    blocks.insert(0, json!({"type":"text","text":format!("历史对照图，比下图早 {gap}ms。只用于判断变化，按下一张图决定当前操作。")}));
    Some(true)
}

// Receipts and window state since the last planner call, with the current frame.
pub(super) fn effect(goal: &str, recent: &[Value], snapshot: Option<u64>) -> Option<Value> {
    let id = snapshot?;
    let frame = recent.iter().rev().find(|m| m["_live_snapshot"] == id)?;
    let url = frame["content"][1]["image_url"]["url"].as_str()?;
    let receipts: Vec<_> = recent.iter()
        .filter(|m| m["role"] == "tool" || m["role"] == "user")
        .filter_map(|m| m["content"].as_str()).collect();
    Some(json!([
        {"type":"text","text":{"任务":goal,"本轮回执":receipts}},
        {"type":"image","image_url":url}
    ]))
}

pub(super) fn project(
    history: &[Value],
    trace: crate::live::trace::Trace<'_>,
    snapshot: Option<u64>,
    responsive: bool,
    archive: Option<(&super::SharedEdits, &str)>,
) -> Vec<Value> {
    let latest = history
        .iter()
        .rposition(|m| m["role"] == "assistant" && m["tool_calls"].is_array())
        .unwrap_or(0);
    let mut image_count = 0;
    let now = tick(Instant::now());
    let mut frame_ages = Vec::new();
    let mut comparison = None;
    let mut window = false;
    let mut input = Vec::with_capacity(history.len());
    for (i, m) in history.iter().enumerate().rev() {
        if !picture(m) {
            if !(m["role"] == "user" && m["content"] == "（旧窗口画面已省略）") {
                input.push(m.clone());
            }
            continue;
        }

        let frame = m["_live_snapshot"].as_u64();
        let is_window = frame.is_some();
        // Only the current snapshot can serve as the window observation.
        if (is_window && (frame != snapshot || window)) || (!is_window && image_count >= 2 && i < latest) {
            continue;
        }
        window |= is_window;
        image_count += 1;
        let mut item = m.clone();
        if is_window
            && let Some((edits, app)) = archive
            && let Some(url) = item["content"][1]["image_url"]["url"].as_str()
            && let Ok(mut edits) = edits.lock()
        {
            edits.images.views.remember(app, url);
        }
        if let Some(fields) = item.as_object_mut() {
            fields.remove("_live_snapshot");
            fields.remove("_live_asset");
            fields.remove("_live_reference");
            fields.remove("_live_window");
            if let Some(ms) = fields.remove("_live_frame_ms").and_then(|v| v.as_i64())
                && let Some(caption) = item["content"][0]["text"].as_str()
            {
                let age = now.saturating_sub(ms).max(0);
                frame_ages.push(age);
                item["content"][0]["text"] = json!(format!("{caption} 发起本轮请求时距取得该画面 {age}ms。"));
            }
        }
        if is_window {
            comparison = compare_frame(history, i, &mut item, responsive);
            if comparison == Some(true) { image_count += 1; }
        }
        input.push(item);
    }
    input.reverse();
    trace.event(
        "live_context_projected",
        json!({"before":history.len(),"after":input.len(),
        "images_before":history.iter().filter(|m|picture(m)).count(),"images_after":image_count,
        "window_frame":window,"comparison_frame":comparison,"snapshot":snapshot,"frame_ages_ms_newest_first":frame_ages}),
    );
    input
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn completion_uses_this_rounds_receipts_and_bound_frame() {
        let recent = [
            json!({"role":"assistant","content":"正在输入"}),
            json!({"role":"tool","content":"已输入"}),
            json!({"role":"user","content":"窗口状态（数据）\n窗口：编辑"}),
            json!({"role":"user","_live_snapshot":7,"content":[{},{"image_url":{"url":"after"}}]}),
            json!({"role":"user","_live_reference":true,"content":[{},{"image_url":{"url":"other"}}]}),
        ];
        assert!(effect("目标", &recent, None).is_none());
        assert!(effect("目标", &recent, Some(8)).is_none());
        assert!(effect("目标", &recent[4..], Some(7)).is_none());
        let state = effect("目标", &recent, Some(7)).unwrap();
        assert_eq!(state[0]["text"]["本轮回执"], json!(["已输入", "窗口状态（数据）\n窗口：编辑"]));
        assert_eq!(state[1]["image_url"], "after");
    }

    #[test]
    fn compare_only_fresh_same_window_frames_in_chronological_order() {
        let frame = |id, win, url: &str| json!({"role":"user","_live_snapshot":id,"_live_window":[7,win],
            "_live_frame_ms":tick(Instant::now()) - (3-id)*100,
            "content":[{"type":"text","text":"now"},{"type":"image_url","image_url":{"url":url}}]});
        let a=frame(1i64,9,"first");
        let b=frame(2,9,"second");
        let mut item=b.clone();
        assert_eq!(compare_frame(&[a.clone(),b.clone()],1,&mut item,true),Some(true));
        assert_eq!(item["content"][1]["image_url"]["url"],"first");
        assert_eq!(item["content"][3]["image_url"]["url"],"second");
        let mut item=b.clone();
        assert_eq!(compare_frame(&[a.clone(),b.clone()],1,&mut item,false),None);
        assert_eq!(compare_frame(&[frame(1,8,"first"),b.clone()],1,&mut item,true),None);
        assert_eq!(compare_frame(&[frame(1,9,"second"),b],1,&mut item,true),Some(false));
        assert_eq!(item["content"].as_array().unwrap().len(),3);
    }

    #[test]
    fn projection_dates_the_original_frame_without_rewriting_history() {
        let mut frame = json!({"role":"user","_live_snapshot":9,"content":[{"type":"text","text":"画面"},{"type":"image_url","image_url":{"url":"observed"}}]});
        stamp(&mut frame, Instant::now() - std::time::Duration::from_secs(12));
        let h = vec![json!({"role":"system"}), frame];
        let projected = project(&h, Default::default(), Some(9), false, None);
        assert!(projected[1].get("_live_frame_ms").is_none());
        assert!(projected[1]["content"][0]["text"].as_str().unwrap().contains("ms"));
        assert_eq!(h[1]["content"][0]["text"], "画面");
        assert_eq!(projected[1]["content"][1], h[1]["content"][1]);
        assert_eq!(project(&h, Default::default(), Some(10), false, None).len(), 1);
        assert!(tick(Instant::now()) - h[1]["_live_frame_ms"].as_i64().unwrap() >= 11999);
    }

    #[test]
    fn drops_stale_frames_but_retains_the_asset_preview() {
        let image = |title: &str| json!({"role":"user","content":[{"type":"text","text":title},{"type":"image_url"}]});
        let mut history = vec![
            json!({"role":"system"}),
            image("这是刚截取的目标窗口画面 snapshot_id=41。"),
            image("图片素材 img2"),
        ];
        history[1]["_live_snapshot"] = json!(41);
        for (snapshot, count) in [(None, 1), (Some(41), 2), (Some(42), 1)] {
            let shown = project(&history, Default::default(), snapshot, false, None);
            assert_eq!(shown.iter().filter(|m| picture(m)).count(), count);
            assert_eq!(shown.last(), history.last());
            assert!(shown.iter().all(|m| m.get("_live_snapshot").is_none()));
        }
    }

    #[test]
    fn keeps_calls_and_full_receipts_as_the_task_grows() {
        let mut history = vec![json!({"role":"system","content":"os"})];
        for i in 0..14 {
            history.push(json!({"role":"assistant","tool_calls":[{"id":i,"function":{"name":"run_steps"}}]}));
            history.push(json!({"role":"tool","tool_call_id":i,"content":format!(
                "1/2 read_text — {}\n{}\n2/2 paste — failed{i}",
                "正文".repeat(1000), "数据".repeat(1000)
            )}));
            let input = project(&history, Default::default(), None, false, None);
            assert_eq!(input, history);
        }
    }
}
