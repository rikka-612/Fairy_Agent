//! Shared, whitelisted text formatting for Word paragraphs and PowerPoint
//! text frames. Changes apply to the whole addressed range.
use super::{office::Dispatch, *};
use std::collections::BTreeMap;
pub(super) fn params() -> Value {
    json!({"type":"object","additionalProperties":{"type":"object","properties":{"font":{"type":"string","description":"字体族名，中文字体同时应用到东亚文字"},"size":{"type":"number","minimum":6,"maximum":96},"bold":{"type":"boolean"},"italic":{"type":"boolean"},"color":{"type":"string","pattern":"^#[0-9A-Fa-f]{6}$"},"align":{"type":"string","enum":["left","center","right"]}},"additionalProperties":false}})
}
/// Snapshot the range itself, never the ribbon or the insertion point.
/// Omit unavailable, inherited or mixed values rather than guessing them.
pub(super) fn snapshot(r: &Dispatch, ppt: bool) -> Value {
    let Ok(font) = r.obj("Font") else {
        return Value::Null;
    };
    let mut fields = json!({});
    if let Ok(name) = font.text("NameFarEast").or_else(|_| font.text("Name"))
        && !name.is_empty()
    {
        fields["font"] = json!(name);
    }
    if let Ok(size) = font.numeric("Size")
        && size.is_finite()
        && size > 0.0
        && size < 10_000.0
    {
        fields["size"] = json!(size);
    }
    for (name, field) in [("Bold", "bold"), ("Italic", "italic")] {
        if let Ok(v @ (-1 | 0)) = font.int(name) {
            fields[field] = json!(v == -1);
        }
    }
    let color = if ppt {
        font.obj("Color").and_then(|v| v.int("RGB"))
    } else {
        font.int("Color")
    };
    if let Ok(c @ 0..=0xffffff) = color
        && c != 9_999_999
    {
        fields["color"] = json!(format!(
            "#{:02X}{:02X}{:02X}",
            c & 255,
            (c >> 8) & 255,
            (c >> 16) & 255
        ));
    }
    if let Ok(a) = r.obj("ParagraphFormat").and_then(|p| p.int("Alignment"))
        && let Some(label) =
            ["left", "center", "right"].get(a.saturating_sub(i32::from(ppt)) as usize)
    {
        fields["align"] = json!(label);
    }
    fields
}

#[derive(Default, PartialEq)]
pub(super) struct Style {
    font: Option<String>,
    size: Option<f64>,
    bold: Option<bool>,
    italic: Option<bool>,
    color: Option<i32>,
    align: Option<i32>,
}
pub(super) fn rgb(s: &str) -> Res<i32> {
    require(
        s.len() == 7 && s.starts_with('#') && s.as_bytes()[1..].iter().all(u8::is_ascii_hexdigit),
        "颜色请用 #RRGGBB",
    )?;
    let n = i32::from_str_radix(&s[1..], 16).map_err(|_| "无效颜色")?;
    Ok(((n & 255) << 16) | (n & 0xff00) | (n >> 16))
}
pub(super) fn parse(
    plan: &Value,
    items: &BTreeMap<String, String>,
) -> Res<BTreeMap<String, Style>> {
    let mut result = BTreeMap::new();
    let Some(fonts) = plan.get("format") else {
        return Ok(result);
    };
    for (k, style) in fonts.as_object().ok_or("format 是位置到样式的映射")? {
        require(
            items.contains_key(k) && !items[k].is_empty() && result.len() < 48,
            "排版目标为空、超限或不在快照内",
        )?;
        let mut spec = Style::default();
        for (name, v) in style
            .as_object()
            .filter(|v| !v.is_empty())
            .ok_or("需要指定至少一种格式")?
        {
            if (matches!(name.as_str(), "font" | "color" | "align") && v.as_str().is_some_and(|s| s.trim().is_empty()))
                || (name == "size" && v.as_f64() == Some(0.)) {
                continue;
            }
            match name.as_str() {
                "font" => {
                    spec.font = Some(
                        v.as_str()
                            .map(str::trim)
                            .filter(|s| {
                                !s.is_empty()
                                    && s.chars().count() <= 120
                                    && !s.chars().any(char::is_control)
                            })
                            .ok_or("无效字体名称")?
                            .to_owned(),
                    )
                }
                "bold" => spec.bold = Some(v.as_bool().ok_or("bold 需要布尔值")?),
                "italic" => spec.italic = Some(v.as_bool().ok_or("italic 需要布尔值")?),
                "color" => spec.color = Some(rgb(v.as_str().ok_or("颜色需为字符串")?)?),
                "size" => {
                    spec.size = Some(
                        v.as_f64()
                            .filter(|x| (6.0..=96.).contains(x) && (*x * 2.).fract() == 0.)
                            .ok_or("字号需为 6 至 96 的整磅或半磅")?,
                    )
                }
                "align" => {
                    spec.align = Some(match v.as_str() {
                        Some("left") => 0,
                        Some("center") => 1,
                        Some("right") => 2,
                        _ => return Err("无效对齐方式".into()),
                    })
                }
                _ => return Err("未知格式字段".into()),
            }
        }
        require(spec != Style::default(), "需要指定至少一种格式")?;
        result.insert(k.clone(), spec);
    }
    Ok(result)
}
impl Style {
    pub(super) fn apply(&self, r: &Dispatch, ppt: bool, write: bool) -> Res<()> {
        let f = r.obj("Font")?;
        if let Some(name) = &self.font {
            if write {
                f.set("Name", name.as_str().into())?;
                if f.text("NameFarEast").is_ok() {
                    f.set("NameFarEast", name.as_str().into())?;
                }
            }
            let actual = f.text("NameFarEast").or_else(|_| f.text("Name"))?;
            require(actual.eq_ignore_ascii_case(name), "字体读回不符")?;
        }
        if let Some(size) = self.size {
            if write {
                f.set("Size", size.into())?;
            }
            require((f.numeric("Size")? - size).abs() < 0.05, "字号读回不符")?;
        }
        for (name, v) in [("Bold", self.bold), ("Italic", self.italic)] {
            if let Some(set) = v {
                let flag = if set { -1i32 } else { 0i32 };
                if write {
                    f.set(name, flag.into())?;
                }
                require(f.int(name)? == flag, "字重或斜体读回不符")?;
            }
        }
        if let Some(color) = self.color {
            if ppt {
                let c = f.obj("Color")?;
                if write {
                    c.set("RGB", color.into())?;
                }
                require(c.int("RGB")? == color, "文字颜色读回不符")?;
            } else {
                if write {
                    f.set("Color", color.into())?;
                }
                require(f.int("Color")? == color, "文字颜色读回不符")?;
            }
        }
        if let Some(a) = self.align {
            let p = r.obj("ParagraphFormat")?;
            let a = a + i32::from(ppt);
            if write {
                p.set("Alignment", a.into())?;
            }
            require(p.int("Alignment")? == a, "对齐方式读回不符")?;
        }
        Ok(())
    }
}
#[test]
fn typography_has_bounded_fields() {
    assert_eq!(rgb("#15A3F2").unwrap(), 0xf2a315);
    let items = BTreeMap::from([("1".into(), "sample".into())]);
    let style = parse(&json!({"format":{"1":{"font":"","size":0,"color":"","align":"","bold":false}}}), &items).unwrap();
    assert_eq!(style["1"].bold, Some(false));
    assert!(style["1"].size.is_none() && style["1"].color.is_none());
    for s in [
        json!({"color":"red"}),
        json!({"size":12.3}),
        json!({"bold":"yes"}),
        json!({"command":"save"}),
    ] {
        assert!(parse(&json!({"format":{"1":s}}), &items).is_err());
    }
}
