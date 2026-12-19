//! Only restore a value if the observed document and Fairy's last write still match.
//! Do not issue application-wide Undo, which could discard intervening user edits.
use super::*;

impl LiveDoc {
    pub(super) fn identity(&self) -> String {
        json!([
            self.target.pid,
            self.target.id,
            self.state["full"],
            self.state["sheet"]
        ])
        .to_string()
    }
    pub(super) fn can_restore(&self) -> bool {
        self.edits
            .lock()
            .is_ok_and(|log| log.undo.iter().any(|(key, _)| key == &self.identity()))
    }
    pub(super) fn remember(&self, change: Value) {
        if let Ok(mut log) = self.edits.lock() {
            if log.undo.len() >= 24 {
                log.undo.remove(0);
            }
            log.undo.push((self.identity(), change));
        }
    }
    pub(super) fn patch(&self, doc: &Dispatch, args: &Value) -> Res<String> {
        let i = args["paragraph"]
            .as_i64()
            .filter(|v| (1..=100000).contains(v))
            .ok_or("无效段号")? as i32;
        let para = || {
            doc.obj("Paragraphs")?
                .result("Item", vec![i.into()])?
                .obj("Range")?
                .text("Text")
        };
        let before = para()?;
        let receipt = word::live_patch(doc, args)?;
        if args["action"] == "replace" {
            let after = para()?;
            self.remember(json!({"paragraph":i,"before":before,"after":after,"find":args["find"],"text":args["text"]}));
        }
        Ok(receipt)
    }
    pub(super) fn restore(&self, doc: &Dispatch, stop: &AtomicBool) -> Res<String> {
        let key = self.identity();
        let mut log = self.edits.lock().map_err(|_| "历史不可用")?;
        let pos = log
            .undo
            .iter()
            .rposition(|(k, _)| *k == key)
            .ok_or("当前文档无可恢复操作")?;
        let item = &log.undo[pos].1;
        let result = match self.kind {
            Kind::Sheet => sheet::live_correct(doc, item, stop, true)?.0,
            Kind::Word => {
                require(
                    !doc.flag("ReadOnly")? && doc.int("ProtectionType")? == -1,
                    "文档不可写",
                )?;
                let index = item["paragraph"].as_i64().ok_or("无段号")? as i32;
                let range = || {
                    doc.obj("Paragraphs")?
                        .result("Item", vec![index.into()])?
                        .obj("Range")
                };
                let r = range()?;
                require(
                    r.text("Text")? == item["after"]
                        && r.obj("Fields")?.int("Count")? == 0
                        && r.obj("Revisions")?.int("Count")? == 0,
                    "原段落已改动或含修订，不撤销",
                )?;
                let original = item["before"].as_str().ok_or("无原文")?;
                let find = item["find"].as_str().ok_or("无原文")?;
                let text = item["text"].as_str().ok_or("无原文")?;
                let offset = original.find(find).ok_or("缺少原定位")?;
                let start = r.int("Start")? + original[..offset].encode_utf16().count() as i32;
                r.call(
                    "SetRange",
                    vec![
                        start.into(),
                        (start + text.encode_utf16().count() as i32).into(),
                    ],
                )?;
                require(r.text("Text")? == text, "文字已变化，停止恢复")?;
                r.set("Text", find.into())?;
                require(range()?.text("Text")? == original, "恢复未确认，请核对")?;
                format!("第 {index} 段已恢复原文字片段 {find}")
            }
            _ => return Err("该应用无可恢复操作".into()),
        };
        log.undo.remove(pos);
        Ok(format!("已撤销 Fairy 最近的局部修改，未保存。{result}"))
    }
}
