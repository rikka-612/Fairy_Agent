//! One canvas per application window, in the same 0..1000 coordinates as observe.
//! Model output is declarative data, never SVG/HTML, input events, or window IDs.
use crate::computer::WindowTarget;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Kind {
    Pen,
    Oval,
    Box,
    Arrow,
    Line,
    Highlight,
    Text,
    List,
    Formula,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Color {
    Blue,
    Green,
    Gold,
    Coral,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Shape {
    kind: Kind,
    points: Vec<[u16; 2]>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    color: Option<Color>,
    #[serde(default)]
    pin: bool,
}

impl Shape {
    fn validate(&self) -> Result<(), String> {
        let n = self.points.len();
        let ok = match self.kind {
            Kind::Pen => (2..=64).contains(&n),
            Kind::Text | Kind::List | Kind::Formula => n == 1 && !self.text.trim().is_empty(),
            _ => n == 2 && self.points[0] != self.points[1],
        };
        if !ok
            || self.points.iter().flatten().any(|&p| p > 1000)
            || self.text.chars().count() > 500
            || self.text.lines().count() > 12
        {
            return Err("标注的坐标、笔画或文字长度无效。".into());
        }
        Ok(())
    }
}

#[derive(Debug, Deserialize)]
#[serde(tag = "op", rename_all = "lowercase", deny_unknown_fields)]
pub(super) enum Edit {
    Add { shape: Shape },
    Replace { id: String, shape: Shape },
    Pin { id: String },
    Remove { id: String },
    Clear,
    Undo,
}
#[derive(Clone, Debug, Serialize)]
pub(super) struct Mark {
    #[serde(skip)]
    window: WindowTarget,
    id: String,
    user: bool,
    #[serde(flatten)]
    shape: Shape,
    #[serde(skip_serializing_if = "Option::is_none")]
    until: Option<u64>,
}

#[derive(Default, Clone)]
pub(super) struct Board {
    pub version: u64,
    serial: u64,
    marks: Vec<Mark>,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}
fn deadline(pin: bool) -> Option<u64> {
    (!pin).then(|| now() + 12000)
}
impl Board {
    pub fn scrolled(&mut self, window: WindowTarget) {
        let before = self.marks.len();
        self.marks.retain(|m| {
            m.window != window
                || (m.shape.pin && matches!(m.shape.kind, Kind::Text | Kind::List | Kind::Formula))
        });
        if before != self.marks.len() {
            self.version += 1;
        }
    }
    pub fn expire(&mut self) {
        let t = now();
        // Expiry is not a user revision. A delayed response may add another
        // pointer, but IDs that have already faded cannot be modified.
        self.marks.retain(|m| m.until.is_none_or(|d| d > t));
    }
    pub fn for_window(&self, target: Option<WindowTarget>) -> Vec<&Mark> {
        let t = now();
        self.marks
            .iter()
            .filter(|m| Some(m.window) == target && m.until.is_none_or(|d| d > t))
            .collect()
    }
    pub fn snapshot(&self, target: Option<WindowTarget>) -> Value {
        json!({"version":self.version,"marks":self.for_window(target)})
    }
    pub fn references(
        &self,
        target: Option<WindowTarget>,
        ids: &[String],
    ) -> Result<Option<(WindowTarget, String)>, String> {
        if ids.is_empty() {
            return Ok(None);
        }
        let available = self.for_window(target);
        let mut selected = Vec::new();
        if ids.len() > 12 {
            return Err("请缩小标注范围。".into());
        }
        for id in ids {
            let m = available
                .iter()
                .find(|m| m.id == *id)
                .ok_or("标注已失效，请重新圈选。")?;
            selected
                .push(json!({"id":m.id,"kind":m.shape.kind,"points":m.shape.points,"user":m.user}));
        }
        Ok(Some((
            target.ok_or("没有标注窗口")?,
            json!(selected).to_string(),
        )))
    }
    pub fn apply(
        &mut self,
        target: Option<WindowTarget>,
        edits: Vec<Edit>,
        user: bool,
    ) -> Result<(), String> {
        if edits.is_empty() {
            return Ok(());
        }
        let window = target
            .filter(|t| !t.is_desktop())
            .ok_or("请先切到要标注的窗口。")?;
        if edits.len() > 16 {
            return Err("一次最多添加或修改 16 个标注。".into());
        }
        let mut next = self.clone();
        next.expire();
        for e in edits {
            let locate = |id: &str| {
                next.marks
                    .iter()
                    .position(|m| m.window == window && m.id == id)
                    .ok_or("标注已失效，请重新圈选。")
            };
            match e {
                Edit::Add { shape } => {
                    shape.validate()?;
                    if next.marks.len() >= 64 || next.for_window(Some(window)).len() >= 32 {
                        return Err("标注太多，请先清理部分标注。".into());
                    }
                    next.serial += 1;
                    next.marks.push(Mark {
                        window,
                        id: format!("m{}", next.serial),
                        user,
                        until: deadline(shape.pin),
                        shape,
                    });
                }
                Edit::Replace { id, shape } => {
                    shape.validate()?;
                    let i = locate(&id)?;
                    let m = &mut next.marks[i];
                    m.user = user;
                    m.until = deadline(shape.pin);
                    m.shape = shape;
                }
                Edit::Pin { id } => {
                    let i = locate(&id)?;
                    let m = &mut next.marks[i];
                    m.shape.pin = !m.shape.pin;
                    m.until = deadline(m.shape.pin);
                }
                Edit::Remove { id } => {
                    let i = locate(&id)?;
                    next.marks.remove(i);
                }
                Edit::Clear => next.marks.retain(|m| m.window != window),
                Edit::Undo => {
                    if let Some(i) = next.marks.iter().rposition(|m| m.window == window) {
                        next.marks.remove(i);
                    }
                }
            }
        }
        next.version += 1;
        *self = next;
        Ok(())
    }
}

pub(crate) fn tool() -> Value {
    json!({"type":"function","function":{
        "name":"live_marks",
        "description":"按用户要求标注当前窗口，不修改文档。add、replace 传 shape，replace、remove、pin 传 id。points 为窗口坐标 0..1000。text/list/formula 用一点，pen 2..64 点，其他两点。默认 12 秒，可用 pin 保留。",
        "parameters":{"type":"object","additionalProperties":false,"required":["op"],"properties":{
            "op":{"type":"string","enum":["add","remove","pin","clear","undo","replace"]},
            "id":{"type":"string"},
            "shape":{"type":"object","additionalProperties":false,"required":["kind","points"],"properties":{
                "kind":{"type":"string","enum":["text","list","formula","pen","oval","box","arrow","line","highlight"]},
                "points":{"type":"array","items":{"type":"array","items":{"type":"integer","minimum":0,"maximum":1000}}},
                "text":{"type":"string"},"color":{"type":"string","enum":["blue","green","gold","coral"]},"pin":{"type":"boolean"}
            }}
        }}
    }})
}
