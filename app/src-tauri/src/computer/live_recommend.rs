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

// Bilingual catalog metadata supplements the descriptions supplied at runtime.
fn facets(name: &str) -> &'static str {
    match name {
        "slide_action" => "背景色 底色 蓝底 深蓝 纯色 新加 幻灯片 新增一页 增加第二页",
        "insert_picture" => "放到 放在 放进 标志 居中 图标 正中间 等比 logo 贴图 图片嵌入 原比例",
        "image_asset" => "提取 原图 透明背景 剪贴板 另存 PNG 内嵌 嵌入",
        "web_image" => "网站 浏览器 官网 网页 标志 图标 品牌 logo 图片 取图 下载 svg",
        "new_presentation" => "新建一份 创建 空白 新做 PPT 幻灯片",
        "new_workbook" => "新建一份 创建 新做 表格 Excel xlsx",
        "sheet_format" => "厘米 行高 列宽 底色 排版 对齐 表头",
        "sheet_update" => "填写 填好 数据 表格 写入 单元格 公式",
        "office_save" | "document_save" => "保存 存好 原文档",
        "document_output" => "导出 桌面 新建 首次 保存为 另存 文件",
        "switch_app" => "切换 打开 回到 窗口",
        "read_text" => "网页 内容 摘要 链接 提取 读取",
        _ => "",
    }
}
// Reviewed Desktop runs, stripped of values that cannot be reused. A case
// only competes when its main operation is available in this window.
const CASES: &[(&str, &str, &str, &str)] = &[
    (
        "W1",
        "new_presentation",
        "新建 空白 一页 PPT 演示文稿",
        "优先一次 run_steps，steps=[{\"new_presentation\":{}},{\"document_output\":{\"mode\":\"save_as\",\"stem\":\"文件名\",\"location\":\"desktop\"}}]，名称和位置按要求填写，可附 on_success。",
    ),
    (
        "U2",
        "web_image",
        "官网 网页 标志 logo 图片 放到 演示文稿",
        "已有预读引用时，直接在目标文稿里合批 web_image(image_ref,action=stage) → insert_picture(source 引用 1.asset) → office_save。当前在浏览器时可取图后同批 switch_app。",
    ),
    (
        "V3",
        "slide_action",
        "演示文稿 幻灯片 新增 空白 新加 第二页 保持不动",
        "已有文稿追加页：slide_action(blank)、insert_picture、office_save 可合批，核对新页序号和图片位置。",
    ),
    (
        "W4",
        "image_asset",
        "提取 内嵌 嵌入 原样 保存为 原图 分别 png",
        "已知来源文档路径和页号时，一批多次 image_asset(path,slide,save_as)，按返回的原图字节核对。",
    ),
    (
        "V7",
        "image_asset",
        "剪贴板 透明背景 复制 原图 粘贴",
        "已知文档和页号时 image_asset(path,slide,copy=true) 直接复制，clipboard_rgba_match 可证明含透明度的像素一致。",
    ),
    (
        "W5",
        "sheet_format",
        "工作表 表格 Excel 单元格 底色 行高 列宽",
        "同一工作表可合批 sheet_update、多个 sheet_format 和 document_output 首存。save_as 后文件已经打开并显示，按回执收尾。",
    ),
    (
        "W6",
        "insert_picture",
        "原图 放进 对齐 图片 表格 宽 磅 比例",
        "目标工作表已打开且有素材编号时，按单元格定位多次 insert_picture 与 office_save 合批，看回执的尺寸和锚点。",
    ),
];

fn terms(text: &str) -> BTreeSet<String> {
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
    successes: VecDeque<String>,
    failure: Option<(String, String)>,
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
            if self.successes.len() == 4 {
                self.successes.pop_front();
            }
            self.successes.push_back(tool.into());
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
    browser: bool,
    asset: bool,
    recent: &Recent,
) -> (Vec<String>, String) {
    let Some(list) = tools.as_array_mut() else {
        return Default::default();
    };
    if !recent.confirmed.is_empty() && list.iter().any(|t| name(t) == "finish") {
        return (
            vec!["finish".into()],
            format!(
                "\n最近一次操作的回读结果：{} 逐项对照用户要求。已交付则直接 finish，不另加美化、脚本、重开或重复检查。有明确缺项或反证才继续。",
                recent.confirmed.join("")
            ),
        );
    }
    let query = terms(&focus.chars().take(4000).collect::<String>());
    let context = terms(app);
    let mut ranks = Vec::new();
    let matches = |s: &str| terms(s).intersection(&query).count();
    for tool in list.iter() {
        let n = name(tool);
        if matches!(n, "run_steps" | "update_plan" | "observe" | "finish" | "") {
            continue;
        }
        let f = &tool["function"];
        let desc = f["description"]
            .as_str()
            .unwrap_or_default()
            .chars()
            .take(180)
            .collect::<String>();
        let mut score = matches(facets(n)) * 4 + matches(n) * 3 + matches(&desc).min(6);
        if let Some(props) = f["parameters"]["properties"].as_object() {
            score += props.keys().map(|k| matches(k)).sum::<usize>().min(3);
        }
        if score > 0 {
            score += terms(&desc).intersection(&context).count().min(2)
        }
        if browser && matches!(n, "web_image" | "read_text" | "browser_tab") {
            score = score.saturating_mul(2) + usize::from(score > 0) * 3;
        }
        if asset && n == "insert_picture" && score > 0 {
            score += 7
        }
        if recent.successes.iter().any(|s| s == n) {
            score = score.saturating_sub(3)
        }
        if recent
            .successes
            .back()
            .is_some_and(|s| s == "new_presentation" || s == "new_workbook")
            && n == "document_output"
        {
            score += 10
        }
        if score > 0 {
            ranks.push((n.to_owned(), score));
        }
    }
    ranks.sort_by_key(|p| std::cmp::Reverse(p.1));
    let top: Vec<_> = ranks.into_iter().take(5).map(|p| p.0).collect();
    if top.is_empty() {
        return Default::default();
    }
    let has = |n: &str| top.iter().any(|s| s == n);
    let mut text = format!(
        "\n根据当前任务检索的可选工具：{}。以实际窗口和最新指令为准。",
        top.join("、")
    );
    if let Some((_, (id, _, _, hint))) = CASES
        .iter()
        .filter(|c| has(c.1))
        .map(|c| (matches(c.2), c))
        .filter(|p| p.0 >= 2)
        .max_by_key(|p| p.0)
    {
        text.push_str(&format!("\n已验收的相似做法 {id}：{hint}"))
    }
    let mut edges = Vec::new();
    let mut example = "";
    for (src, field, target, arg) in [
        ("web_image", "asset", "insert_picture", "source"),
        ("image_asset", "asset", "insert_picture", "source"),
        ("image_asset", "path", "open_file", "path"),
        ("inspect_files", "path", "image_asset", "path"),
        ("read_text", "text", "clipboard_write", "text"),
        ("read_text", "url", "open_url", "url"),
        ("web_image", "asset", "image_asset", "source"),
    ] {
        if has(src)
            && list.iter().any(|t| {
                name(t) == target && t["function"]["parameters"]["properties"].get(arg).is_some()
            })
        {
            if edges.is_empty() {
                example = field;
            }
            edges.push(format!("{src}.{field} → {target}.{arg}"));
        }
    }
    if !edges.is_empty() {
        text.push_str(&format!(
            "\n回执含对应字段时可衔接：{}。同批引用如 {{\"$ref\":\"1.{}\"}}，跨批用实际值。",
            edges.join("；"),
            example
        ));
    }
    if let Ok(stats) = USAGE.lock() {
        let costs = top
            .iter()
            .map(String::as_str)
            .chain(
                (!has("run_command") && list.iter().any(|t| name(t) == "run_command"))
                    .then_some("run_command"),
            )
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
        let tools = json!([
            "run_command",
            "insert_picture",
            "image_asset",
            "web_image",
            "run_steps",
            "click"
        ]);
        let mut tools = Value::Array(
            tools
                .as_array()
                .unwrap()
                .iter()
                .map(|n| json!({"function":{"name":n,"parameters":{"properties":{"source":{}}}}}))
                .collect(),
        );
        let (top, hints) = suggest(
            &mut tools,
            "官网标志放到正中间",
            "浏览器",
            true,
            false,
            &Recent::default(),
        );
        assert_eq!(top[0], "web_image");
        assert!(hints.contains("web_image.asset → insert_picture.source"));
        assert_eq!(tools.as_array().unwrap().len(), 6);
        assert_eq!(name(&tools[0]), "run_steps");
        let (top, _) = suggest(
            &mut tools,
            "标志放到正中间",
            "演示文稿",
            false,
            true,
            &Recent::default(),
        );
        assert_eq!(top[0], "insert_picture");
    }
    #[test]
    fn live_readback_is_evidence_not_a_completion_decision() {
        let mut recent = Recent::default();
        let mut tools = json!([{"function":{"name":"finish"}},{"function":{"name":"image_asset"}}]);
        recent.observe(
            "image_asset",
            true,
            "",
            &json!({"clipboard_rgba_match":true}),
        );
        let (top, text) = suggest(&mut tools, "原图剪贴板", "", false, true, &recent);
        assert_eq!(top, ["finish"]);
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
