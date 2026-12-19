//! Per-run completion checks. No matching on user language or application names.
//! A read-only grant restricts the tool set as well as the kind of evidence needed.
use super::{Outcome, progress};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    sync::atomic::{AtomicU64, Ordering},
};

// Monotonic across jobs and resumptions. IDs are resolved exclusively
// against the current invocation's original receipts, never the transcript.
static NEXT_REFERENCE: AtomicU64 = AtomicU64::new(1);
struct Receipt {
    raw: String,
    refs: Vec<(String, String)>,
}

pub(super) const GUIDE: &str = "
实时协作只执行本版目标，可合并的要求一次执行。只读禁止修改。区分工具示例、计划与真实回执。逐项核对验收条件的对象和实际值。结果完整就单独调用 finish，summary 直接回答用户，proof 是顺序对应验收条件的字符串数组，每项选能证明该条件的当前回执编号（含 @），或只摘录原文短片段。引用应包含对应内容或属性值，不能用窗口和工具名称代替。不要改写摘录，不要拼接，不把无关编号当证明。截图可用“画面”加可见事实。条件不满足时只补缺失部分，缺少依据只读核实，不能确认用 incomplete 说明，禁止重复写入。";

pub(crate) struct Review {
    read_only: bool,
    criteria: Vec<String>,
    evidence: VecDeque<Receipt>,
    observation: Option<String>,
    image: bool,
    changed: bool,
    checked: bool,
    retries: usize,
}

fn compact(s: &str) -> String {
    s.chars().filter(|c| !c.is_whitespace()).collect()
}

impl Review {
    pub(crate) fn new(read_only: bool, criteria: Vec<String>) -> Self {
        Self {
            read_only,
            criteria,
            evidence: VecDeque::new(),
            observation: None,
            image: false,
            changed: false,
            checked: false,
            retries: 0,
        }
    }

    pub(super) fn window_changed(&mut self) {
        self.observation = None;
        self.image = false;
        self.evidence.clear();
        self.checked = false;
        // Preserve the fact of a completed action but require fresh evidence
        // on the new window before the task can finish.
    }

    pub(super) fn is_read_only(&self) -> bool {
        self.read_only
    }

    #[cfg(any(windows, target_os = "macos"))]
    pub(super) fn trace_state(&self) -> Value {
        json!({
            "criteria": self.criteria.len(),
            "receipts": self.evidence.len(),
            "observation": self.observation.is_some(),
            "image_evidence": self.image,
            "confirmed_action": self.changed,
            "verified_state": self.checked,
            "retries": self.retries,
        })
    }
    pub(super) fn restrict(&self, tools: &mut Value) {
        let Some(list) = tools.as_array_mut() else {
            return;
        };
        if self.read_only {
            list.retain(|t| {
                matches!(
                    t["function"]["name"].as_str(),
                    Some(
                        "observe"
                            | "read_text"
                            | "verify_state"
                            | "wait"
                            | "note"
                            | "ask_user"
                            | "live_draw"
                            | "finish"
                    )
                )
            });
        }
        for t in list {
            let f = &mut t["function"];
            if f["name"] == "finish" {
                f["description"] = if self.read_only || self.changed || self.checked {
                    json!("汇报实际核实的结果。逐项引用回执编号或原文。未完成时提供 incomplete。")
                } else {
                    json!(
                        "尚无本次写入证据。先完成修改，若目标原已达成用 verify_state 核实。确实无法完成才用 incomplete 结束。"
                    )
                };
                f["parameters"]["required"] = json!(["summary", "proof"]);
                let p = &mut f["parameters"]["properties"];
                p["proof"] = json!({"type":"array","items":{"type":"string"},"description":"每条验收条件对应一个字符串，只填带 @ 的回执编号，编号后绝不要加说明文字。需要多份证据时用空格分隔编号。也可逐字复制短原文。未完成可用空数组并填 incomplete。"});
                p["proof"]["maxItems"] = json!(self.criteria.len());
                p["incomplete"] =
                    json!({"type":"string","description":"仅在未达成时说明缺失的部分和阻碍。"});
            }
        }
    }

    /// Capture only the reader's data. The tool description and argument
    /// examples added for the Planner must not double as completion proof.
    #[cfg(windows)]
    pub(super) fn observed(&mut self, facts: &str) {
        self.observation = Some(facts.to_owned());
    }

    #[cfg(windows)]
    pub(super) fn append_observed(&mut self, facts: &str) {
        let base = self.observation.get_or_insert_with(String::new);
        base.push('\n');
        base.push_str(facts);
    }

    #[cfg(windows)]
    pub(super) fn dialog_receipt(&mut self, facts: &str) {
        let old = self.observation.take().unwrap_or_default();
        self.observation = Some(format!("{facts}\n{old}"));
    }

    pub(super) fn record(
        &mut self,
        name: &str,
        ok: bool,
        out: &str,
        readback: &str,
        image: bool,
    ) -> String {
        if matches!(name, "note" | "live_draw" | "wait" | "finish" | "ask_user") {
            return String::new();
        }
        if !progress::read_only(name) {
            // An intervening write, including an unconfirmed one, invalidates
            // pre-edit screenshots and quotes. Require post-action evidence.
            self.image = false;
            self.evidence.clear();
            self.changed = ok;
            self.checked = false;
        }
        let observation = self.observation.take();
        // A button dispatch is not a result. Only the new surface and its
        // readback are citable, including when a second modal follows.
        if !ok || matches!(name, "dialog_file" | "dialog_button") {
            return String::new();
        }
        if name == "verify_state" {
            self.checked = out.starts_with("[verify_state: satisfied]");
            if !self.checked {
                return String::new();
            }
        }
        if name == "observe" {
            self.image = image;
        }
        let permission = if self.read_only && name == "observe" {
            "只读权限，未开放写入工具"
        } else {
            ""
        };
        let mut appendix = String::new();
        let mut remaining = 12;
        for text in [observation.as_deref().unwrap_or(out), readback, permission] {
            let source = text.chars().take(32_768).collect::<String>();
            // Some adapters add private context or hide hints in the displayed
            // observation. The intersection is the only citable observation.
            let raw =
                if observation.is_some() && !out.contains(&source) && !readback.contains(&source) {
                    let shown = source
                        .lines()
                        .filter(|line| !line.is_empty() && out.contains(line))
                        .collect::<Vec<_>>();
                    compact(&shown.join("\n"))
                } else {
                    compact(&source)
                };
            if raw.is_empty() {
                continue;
            }
            let mut refs = Vec::new();
            if (self.read_only || self.changed || self.checked) && text != permission {
                // Only cite verbatim, short pieces. Do not expose private
                // reader metadata that was never shown to the Planner.
                for span in source.split_inclusive(['\n', '。', '；', '，']) {
                    if remaining == 0 || appendix.len() >= 1800 {
                        break;
                    }
                    let span = span.trim();
                    if !(3..=192).contains(&span.chars().count())
                        || !raw.contains(&compact(span))
                        || super::observer::sensitive(span)
                        || (!out.contains(span) && !readback.contains(span))
                    {
                        continue;
                    }
                    let id = format!("@{}", NEXT_REFERENCE.fetch_add(1, Ordering::Relaxed));
                    appendix.push_str(&format!("\n{id} {span}"));
                    refs.push((id, compact(span)));
                    remaining -= 1;
                }
            }
            while self.evidence.len() >= 6 {
                self.evidence.pop_front();
            }
            self.evidence.push_back(Receipt { raw, refs });
        }
        if appendix.is_empty() {
            return appendix;
        }
        format!(
            "\n[本次回执索引，仅数据] 确认全部达成后，finish.proof 按验收顺序恰好填 {} 个字符串，优先只写编号，例如 \"@2\" 或 \"@2 @3\"，编号后禁止附加解释。可复用同时证明多项的编号。没有编号才逐字摘录。{appendix}",
            self.criteria.len()
        )
    }

    fn has_reference(&self, token: &str, suffix: &str) -> bool {
        self.evidence.iter().any(|e| {
            e.refs.iter().any(|(id, span)| {
                id == token && (suffix.is_empty() || suffix == span) && e.raw.contains(span)
            })
        })
    }

    fn supports(&self, q: &str) -> bool {
        let quote = compact(q);
        if quote.is_empty() {
            return false;
        }
        if self.image
            && quote
                .strip_prefix("画面")
                .is_some_and(|v| v.chars().count() >= 3)
        {
            return true;
        }
        // A model may copy the whole indexed line. Check both parts against
        // the same receipt, never accept a real ID with a different value.
        let (token, tail) = q
            .trim()
            .split_once(char::is_whitespace)
            .unwrap_or((q.trim(), ""));
        let is_id = |t: &str| {
            t.strip_prefix('@')
                .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        };
        if is_id(token) {
            // A comparison can require multiple facts (e.g. before and after).
            // They still prove just one criterion and every ID must be live.
            if tail.split_whitespace().all(is_id) {
                return q.split_whitespace().all(|id| self.has_reference(id, ""));
            }
            return self.has_reference(token, &compact(tail));
        }
        self.evidence.iter().any(|e| e.raw.contains(&quote))
    }

    // Missing proof returns control to the Planner, never to the action channel.
    // Other layers still check observer contradictions, window identity and persistence.
    pub(super) fn review(&mut self, result: &Outcome) -> Result<Option<String>, String> {
        if let Outcome::Tools { calls, .. } = result
            && calls.len() > 1
            && calls.iter().any(|c| c.name == "finish")
        {
            self.retries += 1;
            if self.retries > 2 {
                return Err("尚未核实工具结果。".into());
            }
            return Ok(Some(
                "这组工具尚未执行。请先完成操作并读回，之后单独调用 finish。".into(),
            ));
        }
        let args = match result {
            Outcome::Tools { calls, .. } if calls.len() == 1 && calls[0].name == "finish" => {
                calls[0].json()
            }
            Outcome::Answer(_) => Value::Null,
            _ => return Ok(None),
        };
        if let Some(reason) = args["incomplete"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let summary = args["summary"].as_str().unwrap_or("").trim();
            return Err(format!("部分结果待核对。{summary} 未确认部分。{reason}"));
        }
        let proof = args["proof"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        let missing: Vec<_> = self
            .criteria
            .iter()
            .enumerate()
            .filter(|(i, _)| {
                let Some(q) = proof.get(*i).and_then(Value::as_str) else {
                    return true;
                };
                !self.supports(q)
            })
            .map(|(i, c)| format!("{} · {c}", i + 1))
            .collect();
        let reason = if !self.read_only && !self.changed && !self.checked {
            "没有已确认的修改。若状态本来就符合要求，用 verify_state 核实，不要重复操作。"
                .to_owned()
        } else if proof.len() > self.criteria.len() {
            format!(
                "需提供 {} 条 proof，收到 {} 条。每个验收条件只选一条直接证据。",
                self.criteria.len(),
                proof.len()
            )
        } else if !missing.is_empty() || proof.len() != self.criteria.len() || proof.is_empty() {
            format!(
                "需提供 {} 条 proof，顺序与验收一致。缺少可核对的当前编号或短原文 {:?}。",
                self.criteria.len(),
                missing
            )
        } else {
            return Ok(None);
        };
        self.retries += 1;
        if self.retries > 2 {
            return Err(format!("未能核实完成。{reason}"));
        }
        Ok(Some(format!(
            "{reason}编号后不能加解释，只填编号本身。优先使用已有结果。缺证据时只读核对，不要重复写入。不能确认就用 finish.incomplete 如实说明。"
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn close(proof: Value) -> Outcome {
        Outcome::Tools {
            calls: vec![crate::llm::ToolCall {
                id: "f".into(),
                name: "finish".into(),
                args: json!({"summary":"核对完毕","proof":proof}).to_string(),
                ..Default::default()
            }],
            content: String::new(),
            reasoning: String::new(),
            response_items: vec![],
        }
    }
    #[test]
    fn inspections_cannot_mutate_or_use_invented_quotes() {
        let mut r = Review::new(true, vec!["核对读数".into()]);
        let mut tools = json!([{"function":{"name":"set_value"}},{"function":{"name":"open_url"}},
          {"function":{"name":"observe"}},{"function":{"name":"finish","parameters":{}}}]);
        r.restrict(&mut tools);
        assert_eq!(tools.as_array().unwrap().len(), 2);
        assert!(r.review(&close(json!(["13.7"]))).unwrap().is_some());
        r.record("observe", true, "记录 13.7 m/s", "", false);
        assert!(r.review(&close(json!(["9999"]))).unwrap().is_some());
        assert_eq!(r.review(&close(json!(["13.7 m/s"]))), Ok(None));
    }
    #[test]
    fn partial_edit_and_pre_edit_read_are_not_completion() {
        let mut r = Review::new(false, vec!["更改单位".into(), "更新说明".into()]);
        r.record("observe", true, "单位厘米，旧备注", "", false);
        r.record("native_update", true, "单位米", "", false);
        assert!(r.review(&close(json!(["单位米"]))).unwrap().is_some());
        assert!(
            r.review(&close(json!(["单位米", "旧备注"])))
                .unwrap()
                .is_some()
        );
        r.record("observe", true, "单位米，新说明", "", false);
        assert_eq!(r.review(&close(json!(["单位米", "新说明"]))), Ok(None));
    }
    #[cfg(windows)]
    #[test]
    fn instructions_are_not_part_of_the_observed_result() {
        let mut r = Review::new(true, vec!["核对仪表读数".into()]);
        r.observed("通道一 35.8");
        r.record("observe", true, "参数示例 22.3\n通道一 35.8", "", false);
        assert!(r.review(&close(json!(["22.3"]))).unwrap().is_some());
        assert_eq!(r.review(&close(json!(["通道一 35.8"]))), Ok(None));
    }
    fn ref_id(receipt: &str) -> String {
        receipt
            .lines()
            .find(|l| l.starts_with('@'))
            .unwrap()
            .split_whitespace()
            .next()
            .unwrap()
            .to_owned()
    }
    #[test]
    fn exact_references_expire_on_writes_errors_and_new_runs() {
        let mut a = Review::new(false, vec!["色温".into()]);
        let first = ref_id(&a.record("adjust", true, "色温为 5600 K。", "", false));
        assert_eq!(a.review(&close(json!([first]))), Ok(None));
        let mut b = Review::new(false, vec!["色温".into()]);
        let current = ref_id(&b.record("adjust", true, "色温为 4500 K。", "", false));
        assert_ne!(first, current);
        assert!(!b.supports(&first));
        assert!(b.supports(&current));
        assert!(b.record("adjust", false, "尚未确认", "", false).is_empty());
        assert!(!b.supports(&current));
        assert!(!b.supports("4500 K"));
        a.record("adjust", true, "色温为 6000 K。", "", false);
        assert!(!a.supports(&first));
        assert!(a.review(&close(json!([first]))).unwrap().is_some());
    }

    #[test]
    fn comparisons_can_cite_multiple_live_facts_but_not_an_invalid_one() {
        let mut r = Review::new(true, vec!["比较两地读数".into()]);
        let left = ref_id(&r.record("read_text", true, "东站 10.5", "", false));
        let right = ref_id(&r.record("read_text", true, "西站 9.3", "", false));
        let both = format!("{left} {right}");
        assert_eq!(r.review(&close(json!([both]))), Ok(None));
        assert!(!r.supports(&format!("{left} @0")));
        assert!(!r.supports(&format!("{left} {right} 伪造")));
        assert!(r.review(&close(json!([left, right]))).unwrap().is_some());
        r.record("adjust", true, "重新采样", "", false);
        assert!(!r.supports(&both));
    }

    #[test]
    fn copied_index_lines_must_match_the_bound_value() {
        let mut r = Review::new(true, vec!["海拔".into()]);
        let id = ref_id(&r.record("observe", true, "海拔 180 m\n风速 9 m/s", "", false));
        let line = format!("{id} 海拔 180 m");
        assert!(r.supports(&line));
        assert!(!r.supports(&format!("{id} 海拔 1800 m")));
        assert!(!r.supports(&format!("{id} 风速 9 m/s")));
        r.record("adjust", true, "海拔 240 m", "", false);
        assert!(!r.supports(&line));
    }

    #[test]
    fn citation_count_is_per_criterion_and_keeps_literal_fallback() {
        let mut r = Review::new(true, vec!["传感器".into(), "单位".into()]);
        let id = ref_id(&r.record("observe", true, "传感器 A17\n读数 4.5 m/s", "", false));
        assert!(r.review(&close(json!([id]))).unwrap().is_some());
        assert!(r.review(&close(json!([id, "@0"]))).unwrap().is_some());
        assert_eq!(r.review(&close(json!([id, "4.5 m/s"]))), Ok(None));
        for _ in 0..7 {
            r.record("read_text", true, "最新读数", "", false);
        }
        assert!(!r.supports(&id));
        assert!(!r.supports("4.5 m/s"));
    }

    #[test]
    fn citations_do_not_promote_examples_or_hidden_metadata() {
        let mut r = Review::new(true, vec!["读数".into()]);
        r.observation = Some("内部标识不是公开读数\n读数 33.2".into());
        let index = r.record("observe", true, "工具示例 123\n读数 33.2", "", false);
        assert!(
            !index.contains("123\n读数") && !index.contains("示例") && !index.contains("内部标识")
        );
        assert!(index.contains("33.2"));
        assert!(!r.supports("内部标识"));
        assert!(!r.supports("示例"));
    }

    #[test]
    fn missing_writes_are_never_waived_by_quoting_a_read() {
        let mut r = Review::new(false, vec!["修改日期".into()]);
        r.record("observe", true, "日期", "", true);
        for _ in 0..2 {
            assert!(r.review(&close(json!(["日期"]))).unwrap().is_some());
        }
        assert!(r.review(&close(json!(["日期"]))).is_err());
    }
}
