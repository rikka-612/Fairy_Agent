//! The scripting hosts receive only these closed, bounded data records.
//! Keep discovery and the executor's field allow-list in one table.
use super::*;
struct Op(&'static str, &'static str, &'static str);
const AI: &[Op] = &[
    Op("board", "name x y w h", ""),
    Op("board_edit", "board", "name w h"),
    Op("layer", "name", ""),
    Op("layer_edit", "name", "rename visible opacity"),
    Op(
        "rect",
        "name x y w h",
        "board layer radius fill stroke weight dash gradient radial opacity",
    ),
    Op(
        "ellipse",
        "name x y w h",
        "board layer fill stroke weight dash gradient radial opacity",
    ),
    Op(
        "polygon",
        "name x y w h sides",
        "board layer fill stroke weight dash gradient radial opacity",
    ),
    Op(
        "star",
        "name x y w h sides",
        "inner board layer fill stroke weight dash gradient radial opacity",
    ),
    Op(
        "path",
        "name points",
        "closed board layer fill stroke weight dash gradient radial opacity",
    ),
    Op(
        "text",
        "name text x y",
        "board layer font fill size tracking align opacity",
    ),
    Op(
        "edit",
        "name",
        "rename layer x y board dx dy rotate scale z text font size tracking align fill stroke weight dash gradient radial opacity",
    ),
    Op(
        "duplicate",
        "name source",
        "layer x y board dx dy rotate scale z text font size tracking align fill stroke weight dash gradient radial opacity",
    ),
    Op("group", "name members", "layer opacity"),
    Op("clip", "name members", "layer opacity"),
    Op("layout", "members x y", "columns gap gapY board"),
    Op("align", "members edge", ""),
];
const PS: &[Op] = &[
    Op("group", "name", "members layer opacity visible blend"),
    Op("rect", "name x y w h fill", "layer opacity visible blend"),
    Op(
        "text",
        "name text x y",
        "layer font size fill opacity visible blend",
    ),
    Op(
        "edit",
        "name",
        "rename layer dx dy rotate scale text font size fill opacity visible blend",
    ),
    Op(
        "duplicate",
        "name source",
        "layer dx dy rotate scale text font size fill opacity visible blend",
    ),
    Op("canvas", "w h", ""),
    Op("resize", "w h", ""),
];
fn table(ai: bool, live: bool) -> impl Iterator<Item = &'static Op> {
    const LIVE_AI: &[Op] = &[
        Op("delete", "uuid", ""),
        Op("select", "uuid", ""),
        Op("deselect", "", ""),
        Op(
            "edit_id",
            "uuid",
            "rename layer x y board dx dy rotate scale z text font size tracking align fill stroke weight dash gradient radial opacity w h",
        ),
        Op(
            "duplicate_id",
            "uuid name",
            "layer x y board dx dy rotate scale z opacity",
        ),
        Op("ungroup", "uuid", ""),
        Op("active_board", "board", ""),
        Op("select_ids", "ids", ""),
        Op("group_ids", "name ids", "layer opacity"),
        Op("clip_ids", "name ids", "layer opacity"),
        Op("align_ids", "ids edge", ""),
        Op("grid_ids", "ids x y", "columns gap gapY board"),
        Op("space_x", "ids gap", ""),
        Op("space_y", "ids gap", ""),
        Op("center_on_board", "uuid", "board"),
        Op("outline_text", "uuid", ""),
        Op("flip_horizontal", "uuid", ""),
        Op("flip_vertical", "uuid", ""),
    ];
    const LIVE_PS: &[Op] = &[
        Op("delete", "name", ""),
        Op("select", "name", ""),
        Op("layer", "name", "layer visible opacity blend"),
        Op("crop", "x y w h", ""),
        Op("flip_horizontal", "name", ""),
        Op("flip_vertical", "name", ""),
        Op("gaussian_blur", "name radius", ""),
        Op("desaturate", "name", ""),
        Op("invert", "name", ""),
        Op("brightness_contrast", "name brightness contrast", ""),
        Op("sharpen", "name", ""),
        Op("move_above", "name source", ""),
        Op("move_below", "name source", ""),
        Op("rotate_canvas", "rotate", ""),
    ];
    let extra = if !live {
        &[][..]
    } else if ai {
        LIVE_AI
    } else {
        LIVE_PS
    };
    (if ai { AI } else { PS }).iter().chain(extra)
}
pub(super) fn params(ai: bool, live: bool) -> Value {
    let mut fields =
        json!({"op":{"type":"string","enum":table(ai, live).map(|x|x.0).collect::<Vec<_>>()}});
    let mut lines = Vec::new();
    for Op(op, req, maybe) in table(ai, live) {
        lines.push(if maybe.is_empty() {
            format!("{op}({req})")
        } else {
            format!("{op}({req} [{maybe}])")
        });
        for k in req.split_whitespace().chain(maybe.split_whitespace()) {
            fields[k] = match k {
                "uuid" | "name" | "source" | "rename" | "layer" | "font" | "text" | "stroke"
                | "fill" | "align" | "z" | "edge" | "blend" => json!({"type":"string"}),
                "closed" | "visible" | "radial" => json!({"type":"boolean"}),
                "points" => {
                    json!({"type":"array","items":{"type":"array","items":{"type":"number"}}})
                }
                "gradient" | "members" | "ids" => json!({"type":"array","items":{"type":"string"}}),
                "dash" => json!({"type":"array","items":{"type":"number"}}),
                _ => json!({"type":"number"}),
            };
        }
    }
    let mut props = json!({"steps":{"type":"array","maxItems":64,
        "description":format!("按顺序执行，括号内为同层字段，方括号为可选。{}",lines.join("；")),
        "items":{"type":"object","properties":fields,"required":["op"],"additionalProperties":false}},
        "png":{"type":"boolean","description":"编辑和预览一起提出时在同一批次开启，生成与副本同名的 PNG"},
        "last_copy":{"type":"boolean","description":"仅补导本任务已成功发布的副本预览。必须 steps 为空且 png 为 true，不重复编辑。"}});
    if ai {
        props["board"] = json!({"type":"integer","description":"PNG 输出画板，从 1 起"});
        props["scale"] = json!({"type":"number","description":"PNG 缩放百分比"});
    }
    json!({"type":"object","properties":props,"required":["steps"],"additionalProperties":false})
}
fn text(x: &Value, max: usize) -> bool {
    x.as_str().is_some_and(|s| {
        !s.trim().is_empty()
            && s.chars().count() <= max
            && !s
                .chars()
                .any(|c| c.is_control() && !(max > 200 && matches!(c, '\n' | '\r' | '\t')))
    })
}
fn rgb(x: &Value) -> bool {
    x.as_str().is_some_and(|s| {
        s.len() == 7 && s.starts_with('#') && s[1..].bytes().all(|b| b.is_ascii_hexdigit())
    })
}
fn num(x: &Value, lo: f64, hi: f64) -> bool {
    x.as_f64().is_some_and(|n| (lo..=hi).contains(&n))
}
fn valid(k: &str, x: &Value, ai: bool) -> bool {
    match k {
        "uuid" | "name" | "source" | "rename" | "layer" | "font" => text(x, 120),
        "text" => text(x, 2500),
        "stroke" | "fill" => rgb(x) || (ai && x == "none"),
        "closed" | "visible" | "radial" | "png" => x.is_boolean(),
        "w" | "h" => num(x, 1., if ai { 16000. } else { 12000. }) && (ai || x.is_u64()),
        "x" | "y" | "dx" | "dy" | "gap" | "gapY" => num(x, -16000., 16000.),
        "board" | "columns" | "sides" => {
            x.is_u64()
                && num(
                    x,
                    if k == "sides" { 3. } else { 1. },
                    if k == "board" { 256. } else { 64. },
                )
        }
        "weight" | "radius" | "size" => num(x, 0.01, 1200.),
        "inner" => num(x, 0.01, 0.99),
        "scale" => num(x, 1., 500.),
        "rotate" | "tracking" => num(x, -1000., 1000.),
        "opacity" => num(x, 0., 100.),
        "edge" => matches!(
            x.as_str(),
            Some("left" | "right" | "top" | "bottom" | "centerX" | "centerY")
        ),
        "align" => matches!(x.as_str(), Some("left" | "center" | "right")),
        "z" => matches!(x.as_str(), Some("front" | "back")),
        "blend" => matches!(
            x.as_str(),
            Some("normal" | "screen" | "multiply" | "overlay")
        ),
        "brightness" | "contrast" => num(x, -100., 100.),
        "members" | "ids" => x.as_array().is_some_and(|a| {
            (2..=64).contains(&a.len())
                && a.iter()
                    .enumerate()
                    .all(|(i, v)| text(v, 120) && !a[..i].contains(v))
        }),
        "gradient" => x
            .as_array()
            .is_some_and(|a| a.len() == 2 && a.iter().all(rgb)),
        "dash" => x
            .as_array()
            .is_some_and(|a| (1..=6).contains(&a.len()) && a.iter().all(|v| num(v, 0.01, 1000.))),
        "points" => x.as_array().is_some_and(|a| {
            (2..=256).contains(&a.len())
                && a.iter().all(|q| {
                    q.as_array().is_some_and(|r| {
                        matches!(r.len(), 2 | 6) && r.iter().all(|v| num(v, -16000., 16000.))
                    })
                })
        }),
        _ => false,
    }
}
pub(super) fn validate(ai: bool, v: &Value) -> Res<()> {
    validate_steps(ai, false, v)
}
pub(super) fn validate_steps(ai: bool, live: bool, v: &Value) -> Res<()> {
    require(v.to_string().len() <= 48 * 1024, "请求太长")?;
    let obj = v.as_object().ok_or("需要结构化操作")?;
    for (k, x) in obj {
        require(
            k == "steps"
                || (k == "last_copy" && x.is_boolean())
                || ((k == "png" || ai && matches!(k.as_str(), "board" | "scale"))
                    && valid(k, x, ai)),
            "副本或导出参数无效",
        )?;
    }
    require(
        (!obj.contains_key("scale") && !obj.contains_key("board")) || v["png"] == true,
        "请明确导出 PNG",
    )?;
    let steps = v["steps"].as_array().ok_or("需要 steps")?;
    require(
        v["last_copy"] != true || (steps.is_empty() && v["png"] == true),
        "只允许从已核实的副本补导 PNG，不能同时编辑",
    )?;
    require(
        steps.len() <= 64 && (!steps.is_empty() || v["png"] == true),
        "需要有效步骤或导出",
    )?;
    for (i, s) in steps.iter().enumerate() {
        let Op(op, req, opts) = table(ai, live)
            .find(|r| s["op"] == r.0)
            .ok_or("当前应用没有这种操作")?;
        let data = s.as_object().ok_or("步骤格式错误")?;
        if let Some(missing) = req.split_whitespace().find(|k| !data.contains_key(*k)) {
            return Err(format!("第 {} 步 {op} 缺少 {missing}", i + 1));
        }
        for (k, x) in data {
            if k != "op"
                && (!req
                    .split_whitespace()
                    .chain(opts.split_whitespace())
                    .any(|f| f == k)
                    || !valid(k, x, ai))
            {
                return Err(format!("第 {} 步 {op} 的字段或范围无效", i + 1));
            }
        }
        if *op == "rotate_canvas" {
            require(
                matches!(s["rotate"].as_f64(), Some(-90.0 | 90.0 | 180.0)),
                "画布仅支持旋转 90、-90 或 180 度",
            )?;
        }
        require(
            data.contains_key("x") == data.contains_key("y")
                && data.contains_key("w") == data.contains_key("h"),
            "坐标和尺寸必须成对",
        )?;
        require(
            !(data.contains_key("fill") && data.contains_key("gradient"))
                && (!data.contains_key("radial") || data.contains_key("gradient")),
            "填充方式冲突",
        )?;
        require(
            !matches!(*op, "edit" | "edit_id" | "board_edit" | "layer_edit") || data.len() > 2,
            "未指定更改",
        )?;
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preview_reuse_never_replays_mutations_or_accepts_a_path() {
        for ai in [true, false] {
            assert!(validate(ai, &json!({"last_copy":true,"steps":[],"png":true})).is_ok());
            for v in [
                json!({"last_copy":true,"steps":[{"op":"edit","name":"a","opacity":50}],"png":true}),
                json!({"last_copy":true,"steps":[],"png":false}),
                json!({"last_copy":"some-name","steps":[],"png":true}),
                json!({"last_copy":true,"steps":[],"png":true,"path":"elsewhere"}),
            ] {
                assert!(validate(ai, &v).is_err());
            }
        }
    }

    #[test]
    fn live_targets_are_host_specific() {
        for (ai, step) in [
            (true, json!({"op":"delete","uuid":"473"})),
            (false, json!({"op":"delete","name":"layer"})),
        ] {
            let plan = json!({"steps":[step]});
            assert!(validate_steps(ai, true, &plan).is_ok());
            assert!(validate_steps(!ai, true, &plan).is_err());
            assert!(validate(ai, &plan).is_err());
            let ops = params(ai, true)["properties"]["steps"]["items"]["properties"]["op"]["enum"]
                .clone();
            assert!(ops.as_array().unwrap().contains(&json!("delete")));
        }
        for step in [
            json!({"op":"delete"}),
            json!({"op":"delete","uuid":""}),
            json!({"op":"edit_id","uuid":"42"}),
        ] {
            assert!(validate_steps(true, true, &json!({"steps":[step]})).is_err());
        }
    }

    #[test]
    fn multi_object_edits_and_filters_validate_before_dispatch() {
        let check = |ai, step: Value| validate_steps(ai, true, &json!({"steps":[step]}));
        assert!(check(true, json!({"op":"space_x","ids":["1","2"],"gap":12})).is_ok());
        assert!(check(true, json!({"op":"group_ids","ids":["1","1"],"name":"g"})).is_err());
        assert!(
            check(
                false,
                json!({"op":"brightness_contrast","name":"A","brightness":-20,"contrast":20})
            )
            .is_ok()
        );
        assert!(check(false, json!({"op":"rotate_canvas","rotate":45})).is_err());
        assert!(check(false, json!({"op":"rotate_canvas","rotate":90})).is_ok());
    }

    #[test]
    fn closed_operations() {
        for ai in [true, false] {
            for v in [
                json!({"op":"eval","code":"x"}),
                json!({"op":"text","name":"a","x":1,"y":2,"text":"hello","file":"x"}),
                json!({"op":"edit","name":"a","opacity":101}),
                json!({"op":"group","name":"g","members":["a","a"]}),
                json!({"op":"path","name":"q","points":[[1,2],[3]]}),
            ] {
                assert!(validate(ai, &json!({"steps":[v]})).is_err());
            }
            assert!(validate(ai, &json!({"steps":[],"png":true,"path":"../x"})).is_err());
            assert!(
                validate(
                    ai,
                    &json!({"steps":[{"op":"text","text":"x","name":"a","x":1,"y":2}]})
                )
                .is_ok()
            );
        }
    }
}
