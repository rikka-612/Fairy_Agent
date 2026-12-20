//! Evidence and completion policy for desktop tasks. No app or goal dispatch.
use serde_json::Value;

#[cfg(any(target_os = "macos", windows))]
pub(super) const GUIDE: &str = "先确认目标窗口和验收依据。用 list_windows 或 observe(include_screenshot:false) 定位目标。优先用 run_steps(steps:[...], observe:{}) 一次批量完成已知动作并读取返回的增量差异；原生步骤名：click、double_click、right_click、set_value、type_text、press_key、hotkey、scroll、drag，前台参数用 delivery_mode:\"foreground\"。循环、分支或批量遍历文件/列表（如整理文件夹）用单个 run_script，仅在前台快捷键必要时设 allow_foreground:true。菜单用 menu_select。若提供了 browser_* 工具，网页操作直接用它们而非无障碍树点击。在关键检查点用 verify_state 或 observe(since:\"latest\") 验证，验证通过后立即 finish，不要重复已完成动作。若界面不提供进一步证据，如实区分已执行和未核实部分后 finish，不要反复读取或重复提交。";
#[cfg(not(any(target_os = "macos", windows)))]
pub(super) const GUIDE: &str = "先确认目标窗口和验收依据。保留原件时先核对副本。操作后读回结果，完成后立即 finish，说明无法核实的部分，不要重复提交。";

// A receipt describes one operation, never the user's entire goal.
#[derive(Default, PartialEq, Eq, Clone, Copy)]
enum Evidence {
    #[default]
    Empty,
    Observed,
    Pending,
    Unsatisfied,
    Unknown,
}

#[derive(Default)]
pub(super) struct Progress {
    evidence: Evidence,
    inspection_round: usize,
    changed: bool,
    reads: usize,
}

pub(super) fn read_only(name: &str) -> bool {
    matches!(
        name,
        "observe"
            | "list_windows"
            | "list_apps"
            | "read_text"
            | "find_text"
            | "zoom"
            | "wait"
            | "wait_for"
            | "note"
            | "live_marks"
            | crate::kit::MORE
            | "finish"
            | "clipboard_read"
            | "app_dictionary"
            | "ask_user"
            | "verify_state"
            | "browser_observe"
            | "browser_read_text"
            | "browser_open_url"
    )
}

fn advances_evidence(name: &str) -> bool {
    matches!(
        name,
        "observe"
            | "read_text"
            | "wait_for"
            | "browser_observe"
            | "browser_read_text"
            | "browser_open_url"
    )
}

fn confirmed_action_name(name: &str) -> bool {
    // CDP-driven DOM actions confirm their own effect on success.
    matches!(name, "browser_click" | "browser_set_value")
}

impl Progress {
    fn mark_observed(&mut self) {
        self.evidence = Evidence::Observed;
        self.inspection_round = 0;
    }

    // Use the same restricted final round in the app and the benchmark runners.
    // Never aborts: after evidence succeeds it lifts all restrictions; once the
    // inspection budget is spent it narrows the tool list to `finish` so the
    // agent can stop gracefully instead of crashing the task.
    pub(super) fn prepare_round(&mut self, tools: &mut Value) -> Result<(), String> {
        if self.evidence == Evidence::Observed {
            self.inspection_round = 0;
            return Ok(());
        }
        if self.inspection_round > 0 {
            let allow_reads = self.inspection_round == 1;
            self.inspection_round = self.inspection_round.saturating_add(1);
            if let Some(list) = tools.as_array_mut() {
                list.retain(|t| {
                    let name = t["function"]["name"].as_str();
                    if !allow_reads {
                        return name == Some("finish");
                    }
                    matches!(
                        name,
                        Some(
                            "finish"
                                | "observe"
                                | "read_text"
                                | "verify_state"
                                | "browser_observe"
                                | "browser_read_text"
                        )
                    )
                });
            }
        }
        Ok(())
    }

    pub(super) fn record_verify(&mut self, status: &str) {
        if status == "satisfied" {
            self.mark_observed();
            return;
        }
        self.evidence = match status {
            "unsatisfied" => Evidence::Unsatisfied,
            _ if self.evidence == Evidence::Unsatisfied => Evidence::Unsatisfied,
            _ => Evidence::Unknown,
        };
    }

    #[cfg(any(target_os = "macos", windows))]
    pub(super) fn verification_result(
        &mut self,
        result: Result<(String, String), String>,
    ) -> (bool, String) {
        let (status, text) = result.unwrap_or_else(|err| ("unknown".into(), err));
        self.record_verify(&status);
        let hint = match status.as_str() {
            "satisfied" => "所查条件已满足。若已覆盖目标，请立即 finish，无需再次检查。",
            "unsatisfied" => "所查条件不满足，请核对实际差异。",
            _ => "证据不足。请按原因调整核验条件，勿重复执行原动作。",
        };
        (status == "satisfied", format!("[verify_state: {status}] {hint}\n{text}"))
    }

    pub(super) fn record_batch(&mut self, ok: bool, observed: bool, checked: bool) {
        self.changed = true;
        self.reads = 0;
        if ok && (observed || checked) {
            self.mark_observed();
        } else {
            self.evidence = Evidence::Pending;
        }
    }

    pub(super) fn record(&mut self, name: &str, ok: bool, output: &str) -> Option<&'static str> {
        if !read_only(name) {
            let confirmed = if confirmed_action_name(name) {
                ok
            } else {
                ok && serde_json::from_str::<Value>(output)
                    .is_ok_and(|reply| reply["effect"] == "confirmed")
            };
            self.record_batch(ok, false, confirmed);
        } else if ok && !matches!(name, "note" | "wait" | "finish" | "ask_user") {
            match self.evidence {
                Evidence::Empty => self.mark_observed(),
                Evidence::Pending if advances_evidence(name) => self.mark_observed(),
                _ => {}
            }
            if self.changed {
                self.reads += 1;
                if self.reads == 3 {
                    return Some("请对照目标。已完成就 finish；若没有新的核验途径，请说明证据缺口，勿重复执行。");
                }
            }
        }
        None
    }

    pub(super) fn review(&mut self, claim: &str) -> Result<Option<&'static str>, String> {
        if claim.trim().is_empty() {
            return Err("缺少任务结果说明".into());
        }
        match self.evidence {
            Evidence::Observed => Ok(None),
            Evidence::Empty => Err("没有可核验的执行记录。".into()),
            Evidence::Unsatisfied => Err("最近验证的条件未满足，无法确认任务完成。".into()),
            Evidence::Pending | Evidence::Unknown => {
                if self.inspection_round == 0 {
                    self.inspection_round = 1;
                    Ok(Some(
                        "结果尚未确认。请只读核对一次（优先 verify_state 或 observe(since:\"latest\")），随后立即 finish。不要重复执行已做动作。",
                    ))
                } else {
                    // Inspection budget spent: accept the reported summary and let the agent stop.
                    Ok(None)
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[cfg(any(target_os = "macos", windows))]
    #[test]
    fn driver_error_is_not_a_successful_verification() {
        let mut p = Progress::default();
        p.record("observe", true, "window");
        let (ok, hint) = p.verification_result(Err("timeout".into()));
        assert!(!ok && hint.contains("timeout"));
        assert!(p.review("done").unwrap().is_some());
        assert!(p.verification_result(Ok(("satisfied".into(), "result".into()))).0);
        assert_eq!(p.review("done"), Ok(None));
    }

    #[test]
    fn notes_and_failures_are_not_evidence() {
        let mut p = Progress::default();
        for name in ["note", "finish", "wait", "ask_user"] {
            p.record(name, true, "done");
        }
        p.record("observe", false, "unavailable");
        assert!(p.review("done").is_err());
        p.record("observe", true, "visible");
        assert!(p.review("").is_err());
        assert_eq!(p.review("read"), Ok(None));
    }

    #[test]
    fn confirmed_or_observed_batches_need_no_extra_round() {
        for (observed, checked) in [(true, false), (false, true)] {
            let mut p = Progress::default();
            p.record_batch(true, observed, checked);
            assert_eq!(p.review("done"), Ok(None));
        }
    }

    #[test]
    fn partial_batch_and_blind_writes_require_fresh_evidence() {
        for (ok, observed) in [(false, true), (true, false)] {
            let mut p = Progress::default();
            p.record_batch(ok, observed, false);
            for name in ["list_windows", "note", "wait", "find_text"] {
                p.record(name, true, "old data");
            }
            assert!(p.review("done").unwrap().is_some());
            p.record("observe", true, "fresh");
            assert_eq!(p.review("done"), Ok(None));
        }
    }

    #[test]
    fn observed_resets_inspection_round() {
        let mut p = Progress::default();
        p.record_verify("unknown");
        assert!(p.review("done").unwrap().is_some());
        assert_eq!(p.inspection_round, 1);
        p.record_verify("satisfied");
        assert_eq!(p.inspection_round, 0);
        assert_eq!(p.review("done"), Ok(None));
    }

    #[test]
    fn observed_read_resets_inspection_round() {
        let mut p = Progress::default();
        p.record("click", true, r#"{"effect":"unverifiable"}"#);
        assert!(p.review("done").unwrap().is_some());
        assert_eq!(p.inspection_round, 1);
        p.record("observe", true, "fresh");
        assert_eq!(p.inspection_round, 0);
        assert_eq!(p.review("done"), Ok(None));
    }

    #[test]
    fn prepare_round_never_crashes_after_inspection() {
        let mut p = Progress::default();
        p.record_verify("unknown");
        assert!(p.review("done").unwrap().is_some());
        let mut tools = json!([
            {"function":{"name":"observe"}},
            {"function":{"name":"finish"}}
        ]);
        assert!(p.prepare_round(&mut tools).is_ok());
        assert_eq!(tools.as_array().unwrap().len(), 2);
        assert!(p.prepare_round(&mut tools).is_ok());
        assert_eq!(tools, json!([{"function":{"name":"finish"}}]));
        assert!(p.prepare_round(&mut tools).is_ok());
        assert_eq!(tools, json!([{"function":{"name":"finish"}}]));
    }

    #[test]
    fn prepare_round_unrestricts_when_evidence_recovered() {
        let mut p = Progress::default();
        p.record("click", true, r#"{"effect":"unverifiable"}"#);
        assert!(p.review("done").unwrap().is_some());
        let mut tools = json!([
            {"function":{"name":"click"}},
            {"function":{"name":"verify_state"}}
        ]);
        p.prepare_round(&mut tools).unwrap();
        assert_eq!(tools, json!([{"function":{"name":"verify_state"}}]));
        p.record_verify("satisfied");
        let mut tools2 = json!([{"function":{"name":"observe"}},{"function":{"name":"finish"}}]);
        p.prepare_round(&mut tools2).unwrap();
        assert_eq!(tools2.as_array().unwrap().len(), 2);
    }

    #[test]
    fn second_finish_after_unknown_succeeds_gracefully() {
        let mut p = Progress::default();
        p.record_verify("unknown");
        assert!(p.review("done").unwrap().is_some());
        assert_eq!(p.review("done"), Ok(None));
    }

    #[test]
    fn failed_verification_survives_unrelated_reads() {
        let mut p = Progress::default();
        p.record_verify("unsatisfied");
        p.record("observe", true, "window");
        p.record_verify("unknown");
        assert!(p.review("done").is_err());
        p.record_verify("satisfied");
        assert_eq!(p.review("done"), Ok(None));
    }

    #[test]
    fn action_invalidates_previous_evidence() {
        let mut p = Progress::default();
        p.record("click", true, r#"{"effect":"confirmed"}"#);
        assert_eq!(p.review("done"), Ok(None));
        p.record("run_script", true, "returned");
        assert!(p.review("done").unwrap().is_some());
    }

    #[test]
    fn nudge_after_three_reads_but_not_before_a_write() {
        let mut p = Progress::default();
        for _ in 0..4 {
            assert!(p.record("observe", true, "window").is_none());
        }
        p.record_batch(true, true, false);
        for i in 1..=4 {
            assert_eq!(p.record("observe", true, "window").is_some(), i == 3);
        }
    }

    #[test]
    fn browser_tools_confirm_evidence() {
        let mut p = Progress::default();
        p.record("browser_click", true, "ok");
        assert_eq!(p.review("done"), Ok(None));

        let mut p2 = Progress::default();
        p2.record("browser_set_value", true, "ok");
        assert_eq!(p2.review("done"), Ok(None));

        let mut p3 = Progress::default();
        p3.record("browser_click", false, "err");
        assert!(p3.review("done").unwrap().is_some());
    }

    #[test]
    fn browser_read_tools_produce_evidence() {
        for name in ["browser_observe", "browser_read_text", "browser_open_url"] {
            let mut p = Progress::default();
            p.record(name, true, "dom");
            assert_eq!(p.review("done"), Ok(None));
        }
    }

    #[test]
    fn browser_reads_promote_pending_to_observed() {
        let mut p = Progress::default();
        p.record("browser_click", false, "err");
        p.record("browser_observe", true, "dom");
        assert_eq!(p.review("done"), Ok(None));
    }
}
