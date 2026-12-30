//! Text actions for the Qwen desktop operator. The chat and executor protocols stay separate.
use serde_json::{Value, json};

// One positional order for both the wire description and the parser.
const COMMANDS: &[&str] = &[
    "click x y [modifiers]",
    "double_click x y [modifiers]",
    "click_area x y [modifiers]",
    "right_click [x y] [name] [modifiers]",
    "drag from_x from_y to_x to_y [hold_ms]",
    "scroll direction [amount]",
    "switch_app app_name",
    "type_text text [replace] [press_enter]",
    "press_key key [modifiers] [hold_ms]",
    "next",
    "ask question",
    "ignore",
    "finish",
    "resumeplan",
];

fn signature(name: &str) -> Option<&'static str> {
    COMMANDS
        .iter()
        .copied()
        .find(|s| s.split_whitespace().next() == Some(name))
}

pub(super) fn describe(tool: &Value) -> String {
    let f = &tool["function"];
    let name = f["name"].as_str().unwrap();
    let mut syntax = signature(name).unwrap();
    if !cfg!(windows) && matches!(name, "click" | "double_click" | "click_area" | "right_click") {
        syntax = syntax.trim_end_matches(" [modifiers]");
    }
    if !cfg!(windows) && name == "press_key" {
        syntax = syntax.trim_end_matches(" [hold_ms]");
    }
    let description = match name {
        "click" => "在目标中心左键单击。",
        "double_click" => "在目标中心左键双击。",
        "next" => "结束本轮，继续当前任务，直接看新画面。可以单独发出，此时不操作界面。",
        _ => f["description"].as_str().unwrap(),
    };
    let mut line = format!("{syntax}　{description}");
    for (key, field) in f["parameters"]["properties"].as_object().unwrap() {
        if matches!(name, "click" | "double_click") && key == "name" {
            continue;
        }
        if let Some(desc) = field["description"].as_str() {
            line.push_str(&format!(" {key} {desc}"));
        }
    }
    line
}

fn word(s: &str) -> &str {
    s.split(|c: char| c.is_whitespace() || matches!(c, '(' | ')' | ',' | '='))
        .next()
        .unwrap()
}

fn value(input: &mut &str, field: &str) -> Result<Value, String> {
    if input.starts_with(['"', '[']) {
        let mut stream = serde_json::Deserializer::from_str(input).into_iter::<Value>();
        let v = stream.next().unwrap().map_err(|e| e.to_string())?;
        *input = &input[stream.byte_offset()..];
        return Ok(v);
    }
    if let Some(tail) = input.strip_prefix('\'') {
        let (v, rest) = tail.split_once('\'').ok_or("指令缺少右引号")?;
        *input = rest;
        return Ok(json!(v));
    }
    let v = word(input);
    if v.is_empty() {
        return Err(format!("指令缺少 {field} 参数"));
    }
    *input = &input[v.len()..];
    match field {
        "name" | "question" | "text" | "modifiers" | "direction" | "app_name" => Ok(json!(v)),
        "key" => {
            // Pass spaced chords through the same '+' parser as Ctrl+A.
            let mut key = v.to_owned();
            while key.ends_with('+') || input.trim_start().starts_with('+') {
                let tail = input.trim_start();
                let part = word(tail);
                if part.is_empty() || signature(part).is_some() {
                    return Err("缺少按键 key".into());
                }
                key.push_str(part);
                *input = &tail[part.len()..];
            }
            Ok(Value::String(key))
        }
        "replace" | "press_enter" => v
            .parse::<bool>()
            .map(Value::Bool)
            .map_err(|_| format!("{field} 需要布尔值")),
        _ => v
            .parse::<serde_json::Number>()
            .map(Value::Number)
            .map_err(|_| format!("{field} 需要数字")),
    }
}

// Consume complete actions in order. A quoted argument owns all of its contents,
// including newlines, punctuation and words that are themselves commands.
pub(super) fn next(mut input: &str, finished: bool) -> Result<Option<(&str, Value, &str)>, String> {
    input = input.trim_start();
    if input.is_empty() { return Ok(None); }
    let name = word(input);
    if name == "next" {
        return Ok(Some((name, json!({}), &input[name.len()..])));
    }
    let syntax = signature(name).ok_or_else(|| format!("未知操作指令 {name}"))?;
    let fields = || syntax.split_whitespace().skip(1).map(|f| f.trim_matches(['[', ']']));
    input = input[name.len()..].trim_start_matches([' ', '\t']);
    let parens = input.starts_with('(');
    if parens {
        input = &input[1..];
    }
    let mut args = json!({});
    loop {
        let tail = input.trim_start();
        let newline = input[..input.len() - tail.len()].contains('\n');
        input = tail;
        if !parens && newline { break; }
        if parens && let Some(rest) = input.strip_prefix(')') {
            input = rest.trim_start();
            break;
        }
        let token = word(input);
        let next = fields().find(|k| args.get(k).is_none()
            && !(args.get("name").is_some() && matches!(*k, "x" | "y"))
            && !(*k == "name" && args.get("x").is_some()));
        if !parens
            && (input.is_empty()
                || (signature(token).is_some() && !matches!(next, Some("text" | "question" | "key" | "app_name"))))
        {
            if !finished && token.len() == input.len() && token != "next" { return Ok(None); }
            break;
        }
        let named = input[token.len()..].trim_start().strip_prefix('=');
        let flag = named.is_none() && name == "type_text" && args.get("text").is_some()
            && matches!(token, "replace" | "press_enter");
        let field = if let Some(rest) = named {
            input = rest.trim_start();
            if !fields().any(|f| f == token) && !(matches!(name, "click" | "double_click") && token == "name") {
                return Err(format!("{name} 没有参数 {token}"));
            }
            token
        } else if flag {
            input = &input[token.len()..];
            token
        } else if matches!(name, "click" | "double_click" | "right_click") && next == Some("x") && input.starts_with(['"', '\'']) {
            "name"
        } else if matches!(name, "click" | "double_click") && next == Some("modifiers") && token.parse::<serde_json::Number>().is_ok() {
            return Err(format!("{name} 的参数过多"));
        } else {
            next.ok_or_else(|| format!("{name} 的参数过多"))?
        };
        if args.get(field).is_some() {
            return Err(format!("{name} 的 {field} 参数重复"));
        }
        let v = if flag { Value::Bool(true) } else { value(&mut input, field)? };
        args[field] = if field == "modifiers" && v.is_string() { json!([v]) } else { v };
        input = input.trim_start_matches([' ', '\t']);
        if let Some(rest) = input.strip_prefix(',') {
            input = rest;
        }
    }
    for k in ["x", "y", "from_x", "from_y", "to_x", "to_y"] {
        if let Some(v) = args.get(k)
            && !v.as_f64().is_some_and(|n| (0.0..=1000.0).contains(&n))
        {
            return Err(format!("{k} 超出画面范围"));
        }
    }
    if args.get("x").is_some() != args.get("y").is_some() {
        return Err("点击需要完整的坐标 x、y".into());
    }
    let name = if name == "click" && args["x"].is_number() {
        "click_area"
    } else {
        name
    };
    Ok(Some((name, args, input)))
}
