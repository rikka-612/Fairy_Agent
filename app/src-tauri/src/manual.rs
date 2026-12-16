//! Fairy's own handbook: what the app is made of, what each part can do, where it is set
//! up and where it stops. The chapters are Markdown files in `manual/`, built into the
//! binary; `status` is worked out on the spot (settings, connections, permissions,
//! converters, Fairy's own tools). Fairy reads a chapter when a question touches it,
//! instead of carrying all of it in every prompt. Background Codex tasks get the same
//! tool through the kit MCP server.

use serde_json::{json, Value};
use tauri::{AppHandle, Manager};

const CHAPTERS: &[(&str, &str, &str)] = &[
    ("overview", "总览：三层对话、面板和眼睛、模型分工", include_str!("../manual/overview.md")),
    ("tasks", "后台任务：Codex、桌面操控、浏览器操控，审批，复盘", include_str!("../manual/tasks.md")),
    ("tools", "手边工具、按需加载、各工具的依赖、自制工具、缺口记录", include_str!("../manual/tools.md")),
    ("memory", "记忆：档案、事实、检索、遗忘", include_str!("../manual/memory.md")),
    ("proactive", "主动跟进与不打扰：日程、兴趣关注、持续检查、桌面陪伴", include_str!("../manual/proactive.md")),
    ("channels", "连接：微信、QQ、邮件、浏览器扩展与工作流、MCP、skill", include_str!("../manual/channels.md")),
    ("settings", "设置：能改什么、怎么改、哪些只能手改", include_str!("../manual/settings.md")),
    ("limits", "权限与局限：系统权限、安全边界、做不到的事", include_str!("../manual/limits.md")),
    ("data", "数据放在哪：数据库、档案、自制工具、日志、钥匙串", include_str!("../manual/data.md")),
    ("mobile", "手机消息与发送文件到手机：来源语义、send_to_phone、Android 卡片", include_str!("../manual/mobile.md")),
];

pub const NAME: &str = "fairy_manual";

pub fn tool_def() -> Value {
    let list: Vec<String> = CHAPTERS.iter().map(|(id, what, _)| format!("{id}（{what}）")).collect();
    json!({"type": "function", "function": {
        "name": NAME,
        "description": format!(
            "读 Fairy 自己的使用手册：这个应用由哪些部分组成、每部分能做什么、在哪里配置、有什么局限。用户问「你能不能…」「怎么设置…」「为什么做不了…」，或你对自己的某项能力拿不准时先读相关章节，别凭印象答。章节：{}；status 是现场状态（设置、连接、权限、装了哪些转换软件、自制工具）。",
            list.join("；")
        ),
        "parameters": {"type": "object", "properties": {
            "topic": {"type": "string", "description": "章节名，或 status；不填就是目录"}
        }}
    }})
}

pub async fn run(app: &AppHandle, args: &Value) -> String {
    let topic = args["topic"].as_str().unwrap_or_default().trim().to_ascii_lowercase();
    if topic == "status" {
        return status(app).await;
    }
    if let Some((_, _, body)) = CHAPTERS.iter().find(|(id, _, _)| *id == topic) {
        return body.to_string();
    }
    let mut out = String::from("Fairy 使用手册，按章节读（topic 填章节名）：\n");
    for (id, what, _) in CHAPTERS {
        out += &format!("- {id}：{what}\n");
    }
    out + "- status：现场状态\n"
}

fn yes(b: bool) -> &'static str {
    if b { "有" } else { "没有" }
}

async fn status(app: &AppHandle) -> String {
    let st = app.state::<crate::App>();
    let mut out = String::from("## 设置\n");
    out += &crate::onboard::run_tool(app, "get_settings", &json!({}));
    out += "\n\n## 连接\n";
    out += &format!("- 微信：{}\n", if st.wechat.is_connected() { "已连接" } else { "未连接" });
    out += &format!("- QQ 机器人：{}\n", if st.qq.is_ready() { "已连接" } else { "未连接" });
    out += &format!("- 邮件：{}\n", crate::mail::status_line(&st));
    out += &format!("- 浏览器扩展：{}\n", if st.workflows.extension_connected() { "已连接" } else { "现在没连上（浏览器没开、或没装扩展）" });
    let mcp = st.mcp.tools().await;
    let mut servers: Vec<String> = mcp.iter().filter_map(|t| t.name.strip_prefix("mcp__")?.split("__").next().map(str::to_owned)).collect();
    servers.dedup();
    out += &format!("- MCP 外部工具：{}\n", if servers.is_empty() { "没有".into() } else { format!("{}（共 {} 个工具）", servers.join("、"), mcp.len()) });
    out += &format!("- Codex CLI：{}\n", if crate::dsh::find_codex_bin().is_some() { "已就绪" } else { "没找到，后台任务做不了" });

    out += "\n## 系统权限\n";
    out += &permissions();

    out += "\n## 转换用的软件\n";
    let (ffmpeg, soffice) = tokio::task::spawn_blocking(|| (crate::kit::convert::ffmpeg().is_some(), crate::kit::convert::soffice().is_some())).await.unwrap_or_default();
    out += &format!("- ffmpeg（音视频、Windows 录 mp4）：{}\n- LibreOffice：{}\n", yes(ffmpeg), yes(soffice));
    #[cfg(windows)]
    {
        let word = ["C:\\Program Files\\Microsoft Office\\root\\Office16\\WINWORD.EXE", "C:\\Program Files (x86)\\Microsoft Office\\root\\Office16\\WINWORD.EXE"]
            .iter().any(|p| std::path::Path::new(p).is_file());
        out += &format!("- Microsoft Office：{}\n", yes(word));
    }
    #[cfg(target_os = "macos")]
    {
        out += "- textutil（txt/rtf/docx/html 互转）：有（系统自带）\n";
        let pages = std::path::Path::new("/Applications/Pages.app").is_dir();
        out += &format!("- Pages / Numbers / Keynote：{}\n", yes(pages));
    }

    out += "\n## Fairy 自己的东西\n";
    let tools = crate::kit::usertools::installed(app);
    out += &format!("- 自制工具：{}\n", if tools.is_empty() { "没有".into() } else { tools.iter().map(|t| format!("x_{}", t.name)).collect::<Vec<_>>().join("、") });
    out += &format!("- 监听的文件夹：{}\n", crate::kit::watch::manage(app, &json!({"action": "list"})).unwrap_or_else(|e| e).replace('\n', "；"));
    out += &format!("- 已装的 skill：{}\n", crate::skills::run_tool(app, "list_skills", &json!({})).replace('\n', "；"));
    out
}

#[cfg(target_os = "macos")]
fn permissions() -> String {
    #[link(name = "ApplicationServices", kind = "framework")]
    unsafe extern "C" {
        fn AXIsProcessTrusted() -> bool;
    }
    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGPreflightScreenCaptureAccess() -> bool;
    }
    let (ax, screen) = unsafe { (AXIsProcessTrusted(), CGPreflightScreenCaptureAccess()) };
    // Full Disk Access: whether a protected store opens.
    let disk = crate::kit::home()
        .map(|h| std::fs::File::open(h.join("Library/Group Containers/group.com.apple.usernoted/db2/db")).is_ok())
        .unwrap_or(false);
    let on = |b: bool| if b { "已打开" } else { "没打开" };
    format!(
        "- 辅助功能（读选中文字、写回、操控桌面）：{}\n- 屏幕录制（截图、看屏幕、录屏）：{}\n- 完全磁盘访问（读通知）：{}\n没打开的在「系统设置 › 隐私与安全性」里给 Fairy 打开。\n",
        on(ax), on(screen), on(disk)
    )
}

#[cfg(windows)]
fn permissions() -> String {
    "- Windows 上这些功能不需要单独授权。\n".into()
}

#[cfg(not(any(target_os = "macos", windows)))]
fn permissions() -> String {
    String::new()
}

#[cfg(test)]
mod tests {
    #[test]
    fn every_chapter_is_listed_and_filled() {
        for (id, what, body) in super::CHAPTERS {
            assert!(body.starts_with("# "), "{id}");
            assert!(body.len() > 400, "{id}");
            assert!(!what.is_empty());
        }
        let def = super::tool_def().to_string();
        assert!(def.contains("status"));
    }
}
