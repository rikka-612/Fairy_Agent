//! Retrieval only. We never remove tools, manufacture calls or feed previous
//! arguments, page content or script output back as instructions.
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    io::{Read, Seek, SeekFrom},
    sync::{LazyLock, Mutex},
};

#[derive(Default)]
struct Usage {
    samples: BTreeMap<String, VecDeque<(u64, bool)>>,
    pending: BTreeMap<String, Vec<(String, usize)>>,
    recovery: BTreeMap<String, VecDeque<usize>>,
}
static USAGE: LazyLock<Mutex<Usage>> = LazyLock::new(Default::default);
fn push<T>(q: &mut VecDeque<T>, item: T) {
    if q.len() >= 48 {
        q.pop_front();
    }
    q.push_back(item);
}
impl Usage {
    fn record(&mut self, row: &Value) {
        let Some(run) = row["run"].as_str() else {
            return;
        };
        let fields = &row["fields"];
        match row["event"].as_str() {
            Some("executor_model_started") => {
                if let Some(failures) = self.pending.get_mut(run) {
                    for (_, n) in failures {
                        *n += 1;
                    }
                }
            }
            Some("tool_result") => {
                let (Some(name), Some(ms), Some(ok)) = (
                    fields["tool"].as_str(),
                    fields["duration_ms"].as_u64(),
                    fields["ok"].as_bool(),
                ) else {
                    return;
                };
                if matches!(name, "observe" | "update_plan" | "finish") {
                    return;
                }
                push(self.samples.entry(name.into()).or_default(), (ms, ok));
                if ok {
                    self.end(run);
                } else {
                    self.pending
                        .entry(run.into())
                        .or_default()
                        .push((name.into(), 0));
                }
            }
            Some("run_finished") => self.end(run),
            _ => (),
        }
    }
    fn end(&mut self, run: &str) {
        for (name, n) in self.pending.remove(run).unwrap_or_default() {
            push(self.recovery.entry(name).or_default(), n);
        }
    }
    fn describe(&self, name: &str) -> Option<String> {
        let q = self.samples.get(name)?;
        let mut ms = q.iter().map(|p| p.0).collect::<Vec<_>>();
        ms.sort_unstable();
        let mut text = format!(
            "{name} {}ms 成功{}/{}",
            ms[ms.len() / 2],
            q.iter().filter(|p| p.1).count(),
            q.len()
        );
        if let Some(costs) = self.recovery.get(name) {
            text.push_str(&format!(
                " 失败后到下次成功或停止平均{:.1}轮",
                costs.iter().sum::<usize>() as f64 / costs.len() as f64
            ));
        }
        Some(text)
    }
}

// Read only bounded tails in the background. Never retain content from the log.
pub(crate) fn warm(dir: &std::path::Path) {
    let dir = dir.to_owned();
    let _ = std::thread::Builder::new()
        .name("live-costs".into())
        .spawn(move || {
            let mut past = Usage::default();
            for file in ["fairy-live.prev.jsonl", "fairy-live.jsonl"] {
                let Ok(mut f) = std::fs::File::open(dir.join(file)) else {
                    continue;
                };
                let len = f.metadata().map_or(0, |m| m.len());
                let offset = len.saturating_sub(4 * 1024 * 1024);
                let mut bytes = Vec::new();
                if f.seek(SeekFrom::Start(offset)).is_err()
                    || f.take(len - offset).read_to_end(&mut bytes).is_err()
                {
                    continue;
                }
                for line in bytes
                    .split(|c| *c == b'\n')
                    .filter(|l| l.len() < 128 * 1024)
                {
                    if let Ok(row) = serde_json::from_slice::<Value>(line)
                        && row["pid"] != std::process::id()
                    {
                        past.record(&row);
                    }
                }
            }
            if let Ok(mut now) = USAGE.lock() {
                for (k, q) in &now.samples {
                    for &v in q {
                        push(past.samples.entry(k.clone()).or_default(), v)
                    }
                }
                for (k, q) in &now.recovery {
                    for &v in q {
                        push(past.recovery.entry(k.clone()).or_default(), v)
                    }
                }
                past.pending = std::mem::take(&mut now.pending);
                *now = past;
            }
        });
}
pub(crate) fn record(row: &Value) {
    if matches!(
        row["event"].as_str(),
        Some("executor_model_started" | "tool_result" | "run_finished")
    ) && let Ok(mut u) = USAGE.lock()
    {
        u.record(row)
    }
}

pub(super) fn terms(text: &str) -> BTreeSet<String> {
    let mut result = BTreeSet::new();
    let mut prev = None;
    for c in text.chars() {
        if c.is_alphabetic() && !c.is_ascii() {
            if let Some(p) = prev {
                result.insert(format!("{p}{c}"));
            }
            prev = Some(c);
        } else {
            prev = None
        }
    }
    for word in text
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|s| s.len() > 1)
    {
        result.insert(word.to_ascii_lowercase());
    }
    result
}

#[derive(Default)]
pub(super) struct Recent {
    confirmed: Vec<&'static str>,
    pub(super) failure: Option<(String, String)>,
}
impl Recent {
    pub(super) fn observe(&mut self, tool: &str, ok: bool, receipt: &str, fields: &Value) {
        if ok && matches!(tool, "observe" | "update_plan") {
            return;
        }
        self.confirmed.clear();
        if ok {
            for (field, fact) in [
                (
                    "clipboard_rgba_match",
                    "已从系统剪贴板读回图片，逐像素核对 RGBA 和透明度。再读剪贴板无法提供更强的像素证据。",
                ),
                ("file_bytes_match", "已从目标文件读回并逐字节比对。"),
                ("output_verified", "已核对输出文件及写入结果。"),
                ("saved", "应用已确认保存。"),
            ] {
                if fields[field] == true {
                    self.confirmed.push(fact);
                }
            }
            self.failure = None;
        } else {
            // Raw error text stays in the original tool reply.
            let cause = if receipt.contains("snapshot_id") {
                "快照"
            } else if receipt.contains("参数") {
                "参数"
            } else if receipt.contains("超时") {
                "超时"
            } else {
                "见失败回执"
            };
            self.failure = Some((tool.into(), cause.into()));
        }
    }
}
fn name(t: &Value) -> &str {
    t["function"]["name"].as_str().unwrap_or_default()
}

pub(super) fn suggest(
    tools: &mut Value,
    focus: &str,
    app: &str,
    recent: &Recent,
) -> (Vec<String>, String) {
    let Some(list) = tools.as_array_mut() else {
        return Default::default();
    };
    let query = terms(&focus.chars().take(4000).collect::<String>());
    let context = terms(app);
    // A window name on its own carries no intent. Weight matching terms by
    // how much they distinguish a tool within this window's actual catalog.
    let intent = query.difference(&context).cloned().collect::<BTreeSet<_>>();
    let mut frequency = BTreeMap::new();
    let mut matches = Vec::new();
    for tool in list.iter() {
        let n = name(tool);
        if matches!(n, "run_steps" | "update_plan" | "observe" | "finish" | "") {
            continue;
        }
        let f = &tool["function"];
        let desc = terms(&f["description"].as_str().unwrap_or_default().chars().take(180).collect::<String>());
        let names = terms(n);
        let params = f["parameters"]["properties"].as_object().into_iter()
            .flat_map(|p| p.keys()).flat_map(|k| terms(k)).collect::<BTreeSet<_>>();
        let hits = intent.iter().filter_map(|word| {
            let weight = if names.contains(word) { 3 } else if desc.contains(word) { 2 }
                else if params.contains(word) { 1 } else { return None };
            *frequency.entry(word).or_insert(0usize) += 1;
            Some((word, weight))
        }).collect::<Vec<_>>();
        if !hits.is_empty() {
            matches.push((n.to_owned(), hits, desc.intersection(&context).count().min(2)));
        }
    }
    let mut ranks = matches.into_iter().filter_map(|(n, hits, bonus)| {
        let score: usize = hits.iter().map(|(word, weight)| {
            weight * (list.len() / frequency[word]).ilog2() as usize
        }).sum();
        (score > 0).then_some((n, score * 3 + bonus))
    }).collect::<Vec<_>>();
    ranks.sort_by_key(|p| std::cmp::Reverse(p.1));
    let best = ranks.first().map_or(0, |p| p.1);
    let top: Vec<_> = ranks.into_iter().filter(|p| p.1 * 3 >= best).take(5).map(|p| p.0).collect();
    let mut text = String::new();
    if !recent.confirmed.is_empty() {
        text.push_str(&format!("\n最近一次核对结果：{} 对照全部要求，交付齐全即可 finish。", recent.confirmed.join("")));
    }
    if !top.is_empty() {
        text.push_str(&format!("\n与任务相关的可选工具：{}。", top.join("、")));
    }
    if let Ok(stats) = USAGE.lock() {
        let costs = top
            .iter()
            .map(String::as_str)
            .filter_map(|n| stats.describe(n))
            .collect::<Vec<_>>();
        if !costs.is_empty() {
            text.push_str(&format!(
                "\n本机近期工具耗时中位数（不含模型），仅供参考：{}。",
                costs.join("；")
            ))
        }
    }
    if let Some((n, why)) = &recent.failure {
        text.push_str(&format!("上次 {n} 失败（{why}），结合回执调整。"))
    }
    list.sort_by_key(|t| {
        if name(t) == "run_steps" {
            0
        } else {
            top.iter().position(|s| s == name(t)).unwrap_or(top.len()) + 1
        }
    });
    (top, text)
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn live_retrieval_keeps_every_tool_and_uses_active_context() {
        // Arbitrary capabilities must work without tool aliases or workflow templates.
        let mut tools = json!([
            {"function":{"name":"other","description":"查看详情"}},
            {"function":{"name":"publish_calendar","description":"日历，导出活动"}},
            {"function":{"name":"publish_timeline","description":"剪辑，导出活动"}},
            {"function":{"name":"set_region","parameters":{"properties":{"timezone":{}}}}},
            {"function":{"name":"run_steps"}}
        ]);
        let (top, _) = suggest(&mut tools, "导出活动", "剪辑", &Recent::default());
        assert_eq!(top, ["publish_timeline", "publish_calendar"]);
        assert_eq!(tools.as_array().unwrap().len(), 5);
        assert_eq!(name(&tools[0]), "run_steps");
        let (top, _) = suggest(&mut tools, "change timezone", "", &Recent::default());
        assert_eq!(top, ["set_region"]);
        let (top, _) = suggest(&mut tools, "other", "", &Recent::default());
        assert_eq!(top, ["other"]);
    }

    #[test]
    fn foreground_and_ubiquitous_terms_alone_do_not_recommend_tools() {
        let mut tools = json!([
            {"function":{"name":"x","description":"Atlas 打开 清单"}},
            {"function":{"name":"y","description":"Atlas 打开 目录"}},
            {"function":{"name":"z","description":"打开 目录"}}
        ]);
        assert!(suggest(&mut tools, "Atlas 打开", "Atlas", &Recent::default()).0.is_empty());
        assert_eq!(suggest(&mut tools,"Atlas 打开清单","Atlas",&Recent::default()).0,["x"]);
    }

    #[test]
    fn live_readback_is_evidence_not_a_completion_decision() {
        let mut recent = Recent::default();
        let mut tools = json!([{"function":{"name":"finish"}},{"function":{"name":"export","description":"导出文档"}}]);
        recent.observe(
            "image_asset",
            true,
            "",
            &json!({"clipboard_rgba_match":true}),
        );
        let (top, text) = suggest(&mut tools, "复制后导出文档", "", &recent);
        assert_eq!(top, ["export"]);
        assert!(text.contains("逐像素"));
        assert_eq!(tools.as_array().unwrap().len(), 2);
        recent.observe("switch_app", true, "", &Value::Null);
        assert!(recent.confirmed.is_empty());
    }

    #[test]
    fn verified_output_survives_refresh_but_not_another_change_or_failed_observation() {
        let mut r = Recent::default();
        let fields = json!({"output_verified":true});
        for (tool, ok) in [("observe",false),("sheet_update",true),("run_command",false)] {
            r.observe("document_output",true,"",&fields);
            r.observe("observe",true,"",&Value::Null);
            assert_eq!(r.confirmed.len(),1);
            r.observe(tool,ok,"",&Value::Null);
            assert!(r.confirmed.is_empty());
        }
        r.observe("document_output",true,"",&json!({"output_verified":false}));
        assert!(r.confirmed.is_empty());
    }
    #[test]
    fn live_cost_accounts_only_for_followups_in_the_same_run() {
        let mut u = Usage::default();
        for (run, event) in [
            ("a", "tool_result"),
            ("b", "executor_model_started"),
            ("a", "executor_model_started"),
            ("a", "run_finished"),
        ] {
            u.record(
                &json!({"run":run,"event":event,"fields":{"tool":"t","duration_ms":22,"ok":false}}),
            )
        }
        assert_eq!(
            u.describe("t").unwrap(),
            "t 22ms 成功0/1 失败后到下次成功或停止平均1.0轮"
        );
        assert!(u.pending.is_empty());
    }
}
