//! End-to-end tests of desktop Computer Use on macOS, through the same action path the
//! agent uses (minus Fairy's overlay). They move the real pointer and type, so they
//! are ignored by default:
//!
//!   cargo test --lib desktop_e2e -- --ignored --nocapture --test-threads=1
//!
//! The probe app (app/tests/fixtures/computer-use-m4) records every event it gets;
//! TextEdit and Finder work only inside a fresh temporary folder.

use super::{actions, platform, Observation, UiElement};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[repr(C)]
#[derive(Clone, Copy)]
struct Point { x: f64, y: f64 }

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGEventCreate(source: *const std::ffi::c_void) -> *mut std::ffi::c_void;
    fn CGEventGetLocation(event: *mut std::ffi::c_void) -> Point;
    fn CGWarpMouseCursorPosition(point: Point) -> i32;
}
#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(value: *const std::ffi::c_void);
}

fn mouse() -> Point {
    unsafe {
        let event = CGEventCreate(std::ptr::null());
        let point = CGEventGetLocation(event);
        CFRelease(event);
        point
    }
}

// No AppleScript here: Apple events to other apps trigger macOS automation prompts.
fn front_app() -> String {
    let asn = Command::new("/usr/bin/lsappinfo").arg("front").output().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default();
    let info = Command::new("/usr/bin/lsappinfo").args(["info", "-only", "name", &asn]).output()
        .map(|o| String::from_utf8_lossy(&o.stdout).to_string()).unwrap_or_default();
    info.split("\"LSDisplayName\"=\"").nth(1).and_then(|r| r.split('"').next()).unwrap_or_default().to_string()
}

fn activate(app: &str) {
    let _ = Command::new("/usr/bin/open").args(["-a", app]).status();
}

fn running(app: &str) -> bool {
    Command::new("/usr/bin/pgrep").args(["-x", app]).status().is_ok_and(|s| s.success())
}

fn pause(ms: u64) { std::thread::sleep(Duration::from_millis(ms)) }

fn wait(what: &str, secs: u64, mut ok: impl FnMut() -> bool) -> Result<(), String> {
    let deadline = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < deadline {
        if ok() { return Ok(()) }
        pause(100);
    }
    Err(format!("等待超时：{what}"))
}

struct Probe { child: Child, dir: PathBuf, sequence: u64 }

impl Probe {
    fn launch(root: &Path) -> Self {
        let dir = root.join("probe");
        let bundle = dir.join("RikkaM4Fixture.app");
        let exe = bundle.join("Contents/MacOS/RikkaM4Fixture");
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::write(bundle.join("Contents/Info.plist"), r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict><key>CFBundleIdentifier</key><string>dev.rikka.m4.fixture</string>
<key>CFBundleExecutable</key><string>RikkaM4Fixture</string><key>CFBundleName</key><string>RikkaM4Fixture</string>
<key>CFBundlePackageType</key><string>APPL</string></dict></plist>"#).unwrap();
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/fixtures/computer-use-m4/window-probe.swift");
        let status = Command::new("/usr/bin/xcrun").args(["swiftc", "-module-cache-path"])
            .arg(dir.join("swift-cache")).arg(&source).arg("-o").arg(&exe).status().expect("swiftc");
        assert!(status.success(), "could not build the probe app");
        let child = Command::new(&exe).arg(&dir).spawn().expect("launch probe");
        let probe = Self { child, dir, sequence: 0 };
        wait("probe window", 15, || probe.state().is_some()).unwrap();
        pause(800);
        probe
    }

    fn state(&self) -> Option<Value> {
        serde_json::from_slice(&std::fs::read(self.dir.join("state.json")).ok()?).ok()
    }

    fn get(&self, key: &str) -> Value { self.state().map(|s| s[key].clone()).unwrap_or(Value::Null) }

    fn command(&mut self, command: &str) -> Result<(), String> {
        self.sequence += 1;
        std::fs::write(self.dir.join("command"), format!("{} {command}", self.sequence)).map_err(|e| e.to_string())?;
        let n = self.sequence;
        wait(&format!("测试窗口执行 {command}"), 8, || self.get("sequence").as_u64() == Some(n))?;
        pause(400);
        Ok(())
    }
}

impl Drop for Probe {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct Agent { rt: tokio::runtime::Runtime, stop: Arc<AtomicBool>, snapshot: u64 }

impl Agent {
    fn observe(&mut self, app: &str) -> Result<Observation, String> {
        let mut obs = platform::observe_app(app, None)?;
        self.snapshot += 1;
        obs.snapshot_id = self.snapshot;
        Ok(obs)
    }

    fn act(&self, obs: &Observation, name: &str, mut args: Value) -> (bool, String) {
        args["snapshot_id"] = json!(obs.snapshot_id);
        self.rt.block_on(actions::run_detached(&self.stop, name, &args, obs))
    }

    fn act_ok(&self, obs: &Observation, name: &str, args: Value) -> Result<String, String> {
        let (ok, out) = self.act(obs, name, args);
        if ok { Ok(out) } else { Err(format!("{name} 失败：{out}")) }
    }
}

fn find<'a>(obs: &'a Observation, what: &str, matches: impl Fn(&UiElement) -> bool) -> Result<&'a UiElement, String> {
    obs.elements.iter().find(|e| matches(e)).ok_or_else(|| {
        let seen: Vec<_> = obs.elements.iter().take(40).map(|e| format!("{}「{}」", e.role, e.label)).collect();
        format!("{what} 不在观察结果里；看到：{}", seen.join("、"))
    })
}

fn center(element: &UiElement) -> Value {
    let (x, y, w, h) = element.frame.expect("element has a frame");
    json!({"x": x + w / 2, "y": y + h / 2})
}

fn with(mut base: Value, extra: Value) -> Value {
    for (k, v) in extra.as_object().unwrap() { base[k] = v.clone(); }
    base
}

#[test]
#[ignore]
fn desktop_e2e() {
    platform::check_permission().expect("Accessibility permission");
    let root = std::env::temp_dir().join(format!("fairy-desktop-e2e-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let (mouse_before, front_before) = (mouse(), front_app());
    let textedit_running = running("TextEdit");
    // Start TextEdit now, in the background: this test process has no main run loop,
    // so its NSWorkspace list of running apps is fixed at first use.
    if !textedit_running {
        let _ = Command::new("/usr/bin/open").args(["-g", "-a", "TextEdit"]).status();
        let _ = wait("TextEdit 启动", 10, || running("TextEdit"));
        pause(1500);
    }
    let mut agent = Agent {
        rt: tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap(),
        stop: Arc::new(AtomicBool::new(false)), snapshot: 0,
    };
    let mut probe = Probe::launch(&root);
    let mut results: Vec<(String, Result<String, String>)> = Vec::new();
    let mut run = |name: &str, f: &mut dyn FnMut() -> Result<String, String>| {
        let started = Instant::now();
        let outcome = f().map(|note| format!("{note}（{:.1}s）", started.elapsed().as_secs_f32()));
        println!("{} {name}  {}", if outcome.is_ok() { "PASS" } else { "FAIL" }, outcome.as_ref().unwrap_or_else(|e| e));
        results.push((name.into(), outcome));
    };
    const PROBE: &str = "RikkaM4Fixture";

    run("E1 读取原生窗口：两个输入框、按钮、两行同名按钮", &mut || {
        probe.command("activate")?;
        let obs = agent.observe(PROBE)?;
        for label in ["Primary input", "Secondary input", "Commit sample"] {
            find(&obs, label, |e| e.label.contains(label))?;
        }
        let applies = obs.elements.iter().filter(|e| e.label == "Apply").count();
        if applies != 2 { return Err(format!("应有 2 个 Apply，看到 {applies}")) }
        Ok(format!("窗口「{}」，{} 个控件", obs.window_title, obs.elements.len()))
    });

    run("E2 无障碍写入中文与表情并读回核实", &mut || {
        let obs = agent.observe(PROBE)?;
        let input = find(&obs, "Primary input", |e| e.label.contains("Primary input"))?;
        let text = "你好 Fairy 👋 测试";
        let out = agent.act_ok(&obs, "ax_set_value", json!({"ref_id": input.id, "value": text}))?;
        wait("输入框内容", 3, || probe.get("text") == text)?;
        Ok(format!("读回一致；工具结果：{}", &out.chars().take(60).collect::<String>()))
    });

    run("E3 无障碍按下按钮（带延迟提交）", &mut || {
        let (left, commits) = (probe.get("left").as_u64().unwrap_or(0), probe.get("commits").as_u64().unwrap_or(0));
        let obs = agent.observe(PROBE)?;
        let commit = find(&obs, "Commit sample", |e| e.label.contains("Commit sample"))?;
        agent.act_ok(&obs, "ax_press", json!({"ref_id": commit.id}))?;
        wait("提交完成", 3, || probe.get("commits").as_u64() == Some(commits + 1))?;
        if probe.get("left").as_u64() != Some(left + 1) { return Err("按钮被按了不止一次".into()) }
        Ok("恰好一次".into())
    });

    run("E4 后台点击：别的应用在前台，不移动光标、不抢焦点", &mut || {
        let obs = agent.observe(PROBE)?;
        let commit = find(&obs, "Commit sample", |e| e.label.contains("Commit sample"))?.clone();
        activate("Finder");
        pause(900);
        let (front, at) = (front_app(), mouse());
        let finder = |name: &str| name == "Finder" || name == "访达";
        if !finder(&front) { return Err(format!("准备失败：前台是 {front}")) }
        let left = probe.get("left").as_u64().unwrap_or(0);
        let obs = agent.observe(PROBE)?;
        let out = agent.act_ok(&obs, "click", with(center(&commit), json!({"mode": "background"})))?;
        wait("后台点击生效", 3, || probe.get("left").as_u64() == Some(left + 1))?;
        let after = mouse();
        if !finder(&front_app()) { return Err(format!("焦点被抢走：现在前台是 {}", front_app())) }
        if (after.x - at.x).abs() > 1.0 || (after.y - at.y).abs() > 1.0 { return Err("光标被移动了".into()) }
        Ok(format!("前台保持 Finder，光标未动；{}", &out.chars().take(50).collect::<String>()))
    });

    run("E5 列表重新排序后，用旧快照点击不能点错行", &mut || {
        probe.command("activate")?;
        let obs = agent.observe(PROBE)?;
        let first = obs.elements.iter().find(|e| e.label == "Apply").ok_or("没有 Apply")?.clone();
        let hits_before = probe.get("rows").as_array().map_or(0, Vec::len);
        probe.command("reorder")?;
        let (ok, out) = agent.act(&obs, "ax_press", json!({"ref_id": first.id}));
        pause(400);
        let rows = probe.get("rows");
        let new_hits: Vec<String> = rows.as_array().unwrap()[hits_before..].iter().map(|v| v.as_str().unwrap_or("").to_string()).collect();
        match (ok, new_hits.as_slice()) {
            (false, []) => Ok(format!("如实拒绝了过期快照：{}", &out.chars().take(60).collect::<String>())),
            (true, [hit]) if hit == "green" => Ok("按到了原来那一行（green）".into()),
            _ => Err(format!("结果 ok={ok}，实际按到 {new_hits:?}；{out}")),
        }
    });

    run("E6 前台点击输入框后打字（中英文、符号、表情），再全选替换", &mut || {
        probe.command("activate")?;
        let obs = agent.observe(PROBE)?;
        let second = find(&obs, "Secondary input", |e| e.label.contains("Secondary input"))?.clone();
        agent.act_ok(&obs, "click", with(center(&second), json!({"mode": "foreground"})))?;
        let text = "多语言 ✓ Ünïcödé 😀 end";
        let obs = agent.observe(PROBE)?;
        agent.act_ok(&obs, "type_text", json!({"text": text, "mode": "foreground"}))?;
        wait("第二个输入框内容", 3, || probe.get("switched") == text)?;
        let obs = agent.observe(PROBE)?;
        agent.act_ok(&obs, "type_text", json!({"text": "替换后", "replace": true, "mode": "foreground"}))?;
        wait("替换后的内容", 3, || probe.get("switched") == "替换后")
            .map_err(|e| format!("{e}：现在是「{}」", probe.get("switched")))?;
        Ok("打字和替换都正确".into())
    });

    run("E7 诱饵窗口挡在前面时，按旧快照操作原窗口", &mut || {
        probe.command("activate")?;
        let obs = agent.observe(PROBE)?;
        let primary = find(&obs, "Primary input", |e| e.label.contains("Primary input"))?.clone();
        probe.command("beta")?;
        let beta_events = |p: &Probe| p.get("events").as_object().map_or(0, |m| m.iter().filter(|(k, _)| k.starts_with("M4 Beta")).map(|(_, v)| v.as_u64().unwrap_or(0)).sum::<u64>());
        let before = beta_events(&probe);
        agent.act_ok(&obs, "click", with(center(&primary), json!({"mode": "foreground"})))?;
        agent.act_ok(&obs, "type_text", json!({"text": "到了原窗口", "replace": true, "mode": "foreground"}))?;
        wait("原窗口收到文字", 3, || probe.get("text") == "到了原窗口")
            .map_err(|e| format!("{e}：现在是「{}」", probe.get("text")))?;
        let leaked = beta_events(&probe) - before;
        probe.command("beta-close")?;
        if leaked > 0 { return Err(format!("诱饵窗口收到了 {leaked} 个事件")) }
        Ok("事件全部送到原窗口".into())
    });

    run("E8 窗口移动、改变大小后用旧快照点击", &mut || {
        probe.command("activate")?;
        let obs = agent.observe(PROBE)?;
        let commit = find(&obs, "Commit sample", |e| e.label.contains("Commit sample"))?.clone();
        // Coordinates are window-relative: after a move the same spot is the same button.
        probe.command("move")?;
        let left = probe.get("left").as_u64().unwrap_or(0);
        let (ok, out) = agent.act(&obs, "click", with(center(&commit), json!({"mode": "foreground"})));
        pause(500);
        let pressed = probe.get("left").as_u64() == Some(left + 1);
        if ok != pressed { return Err(format!("移动后：报告 ok={ok} 但实际点中={pressed}；{out}")) }
        // A resize changes what the relative spot points at: that must be refused.
        probe.command("resize")?;
        let left = probe.get("left").as_u64().unwrap_or(0);
        let (ok, out) = agent.act(&obs, "click", with(center(&commit), json!({"mode": "foreground"})));
        pause(500);
        if ok || probe.get("left").as_u64() != Some(left) { return Err(format!("窗口改变大小后仍按旧快照点击：{out}")) }
        let obs = agent.observe(PROBE)?;
        let commit = find(&obs, "Commit sample", |e| e.label.contains("Commit sample"))?.clone();
        agent.act_ok(&obs, "click", with(center(&commit), json!({"mode": "foreground"})))?;
        wait("重新观察后点击生效", 3, || probe.get("left").as_u64() == Some(left + 1))?;
        Ok(format!("移动后{}；改变大小后拒绝，重新观察后成功", if pressed { "正确点中" } else { "如实拒绝" }))
    });

    run("E9 窗口最小化后按旧快照点击", &mut || {
        probe.command("activate")?;
        let obs = agent.observe(PROBE)?;
        let commit = find(&obs, "Commit sample", |e| e.label.contains("Commit sample"))?.clone();
        probe.command("minimize")?;
        pause(800);
        let left = probe.get("left").as_u64().unwrap_or(0);
        let (ok, out) = agent.act(&obs, "click", with(center(&commit), json!({"mode": "foreground"})));
        pause(600);
        let pressed = probe.get("left").as_u64() == Some(left + 1);
        probe.command("restore")?;
        match (ok, pressed) {
            (true, true) => Ok("恢复窗口后点中了按钮".into()),
            (false, false) => Ok(format!("如实拒绝：{}", &out.chars().take(60).collect::<String>())),
            _ => Err(format!("报告与实际不符：ok={ok} 实际点中={pressed}；{out}")),
        }
    });
    drop(probe);

    let docs = root.join("docs");
    std::fs::create_dir_all(&docs).unwrap();
    run("E10 TextEdit：新文稿、多行输入、⌘A ⌘B、另存到临时文件夹", &mut || {
        activate("TextEdit");
        pause(1500);
        // A fresh TextEdit may open its file panel; start a new document as a person would.
        let obs = agent.observe("TextEdit")?;
        if let Some(new) = obs.elements.iter().find(|e| e.role.contains("Button") && (e.label == "新建文稿" || e.label == "New Document")).cloned() {
            agent.act_ok(&obs, "ax_press", json!({"ref_id": new.id}))?;
        } else {
            agent.act_ok(&obs, "send_hotkey", json!({"key": "n", "modifiers": ["cmd"], "mode": "foreground"}))?;
        }
        pause(1200);
        let obs = agent.observe("TextEdit")?;
        let area = find(&obs, "文本区域", |e| e.role.contains("TextArea") || e.role.contains("text area") || e.role == "AXTextArea")?.clone();
        agent.act_ok(&obs, "click", with(center(&area), json!({"mode": "foreground"})))?;
        let obs = agent.observe("TextEdit")?;
        agent.act_ok(&obs, "type_text", json!({"text": "第一行：Fairy 桌面测试\n第二行 second line\n第三行 ✓", "mode": "foreground"}))?;
        let obs = agent.observe("TextEdit")?;
        agent.act_ok(&obs, "send_hotkey", json!({"key": "a", "modifiers": ["cmd"], "mode": "foreground"}))?;
        agent.act_ok(&obs, "send_hotkey", json!({"key": "b", "modifiers": ["cmd"], "mode": "foreground"}))?;
        agent.act_ok(&obs, "send_hotkey", json!({"key": "s", "modifiers": ["cmd"], "mode": "foreground"}))?;
        pause(1200);
        // The save sheet: go to the temporary folder, name the file, save.
        let obs = agent.observe("TextEdit")?;
        agent.act_ok(&obs, "send_hotkey", json!({"key": "g", "modifiers": ["cmd", "shift"], "mode": "foreground"}))?;
        pause(900);
        let obs = agent.observe("TextEdit")?;
        agent.act_ok(&obs, "type_text", json!({"text": docs.to_string_lossy(), "replace": true, "press_enter": true, "mode": "foreground"}))?;
        pause(1200);
        let obs = agent.observe("TextEdit")?;
        // As a model would: the text field named like "存储为：" / "Save As:".
        let name = find(&obs, "文件名输入框", |e| e.role.contains("TextField")
            && (e.label.contains("存储为") || e.label.contains("保存为") || e.label.to_lowercase().contains("save as")))?.clone();
        agent.act_ok(&obs, "ax_set_value", json!({"ref_id": name.id, "value": "fairy-e2e"}))?;
        let obs = agent.observe("TextEdit")?;
        let save = find(&obs, "存储按钮", |e| e.role.contains("Button") && matches!(e.label.as_str(), "存储" | "保存" | "Save"))?.clone();
        agent.act_ok(&obs, "ax_press", json!({"ref_id": save.id}))?;
        let file = docs.join("fairy-e2e.rtf");
        wait("文件写入", 6, || file.is_file())?;
        let body = std::fs::read_to_string(&file).unwrap_or_default();
        if !body.contains("Fairy") || !body.contains("second line") || !body.contains("\\b") {
            return Err(format!("文件内容不对：{}", &body.chars().take(200).collect::<String>()));
        }
        let obs = agent.observe("TextEdit")?;
        let _ = agent.act(&obs, "send_hotkey", json!({"key": "w", "modifiers": ["cmd"], "mode": "foreground"}));
        Ok("文件已保存且是粗体".into())
    });

    run("E11 Finder：在临时文件夹里新建并命名文件夹（直接输入 / 先 observe 再输入）", &mut || {
        let opened = platform::open_file(&docs.to_string_lossy())?;
        pause(1500);
        let listing = || std::fs::read_dir(&docs).map(|d| d.filter_map(Result::ok).map(|e| e.file_name().to_string_lossy().to_string()).collect::<Vec<_>>()).unwrap_or_default();
        let mut notes = Vec::new();
        for (round, observe_between) in [(1, false), (2, true)] {
            let obs = agent.observe("Finder")?;
            agent.act_ok(&obs, "send_hotkey", json!({"key": "n", "modifiers": ["cmd", "shift"], "mode": "foreground"}))?;
            pause(1200);
            let obs = if observe_between { agent.observe("Finder")? } else { obs };
            let name = format!("Fairy 测试文件夹 {round}");
            agent.act_ok(&obs, "type_text", json!({"text": name, "press_enter": true, "mode": "foreground"}))?;
            let dir = docs.join(&name);
            let ok = wait("文件夹出现", 4, || dir.is_dir()).is_ok();
            notes.push(format!("{}：{}", if observe_between { "先 observe" } else { "直接输入" }, if ok { "成功".to_string() } else { format!("失败，现有 {:?}", listing()) }));
            if !ok {
                // Leave no rename field open for the next round.
                let obs = agent.observe("Finder")?;
                let _ = agent.act(&obs, "send_hotkey", json!({"key": "escape", "mode": "foreground"}));
                pause(500);
            }
        }
        let obs = agent.observe("Finder")?;
        let _ = agent.act(&obs, "send_hotkey", json!({"key": "w", "modifiers": ["cmd"], "mode": "foreground"}));
        let summary = notes.join("；");
        if notes.iter().any(|n| n.contains("失败")) { Err(summary) } else { Ok(format!("{summary}；{opened}")) }
    });

    // Leave the desktop as it was (Finder shows a deleted folder's parent, "T").
    if let Some(finder) = platform::resolve_app("Finder") {
        platform::close_windows_titled(finder as i32, &["T", "docs"]);
    }
    if !textedit_running { let _ = Command::new("/usr/bin/pkill").args(["-x", "TextEdit"]).status(); }
    if !front_before.is_empty() { activate(&front_before); }
    unsafe { CGWarpMouseCursorPosition(mouse_before); }
    platform::release();
    let _ = std::fs::remove_dir_all(&root);
    let failed: Vec<_> = results.iter().filter(|(_, r)| r.is_err()).map(|(n, _)| n.as_str()).collect();
    println!("\n{}/{} passed", results.len() - failed.len(), results.len());
    assert!(failed.is_empty(), "failed: {failed:?}");
}

/// Where does typing go right after Finder's ⌘⇧N? (diagnostic for the rename case)
#[test]
#[ignore]
fn desktop_diag_finder_rename() {
    let root = std::env::temp_dir().join(format!("fairy-diag-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let mouse_before = mouse();
    let front_before = front_app();
    let mut agent = Agent {
        rt: tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap(),
        stop: Arc::new(AtomicBool::new(false)), snapshot: 0,
    };
    platform::open_file(&root.to_string_lossy()).unwrap();
    pause(1500);
    let obs = agent.observe("Finder").unwrap();
    println!("target {:?}  title {:?}", obs.target, obs.window_title);
    println!("before hotkey: foreground={:?} focus={:?}", platform::foreground_window(), platform::focused_description());
    println!("hotkey: {:?}", agent.act(&obs, "send_hotkey", json!({"key": "n", "modifiers": ["cmd", "shift"], "mode": "foreground"})));
    pause(1200);
    println!("after hotkey: foreground={:?} is_target={} focus={:?} front_windows={:?}",
        platform::foreground_window(), platform::is_foreground(obs.target), platform::focused_description(),
        crate::context::macos::windows_for_pid(obs.target.pid as i32, true).iter().map(|w| (w.id, w.title.clone())).collect::<Vec<_>>());
    let raised = platform::raise_window(obs.target);
    println!("raise_window -> {raised:?}; focus now {:?}", platform::focused_description());
    println!("type: {:?}", agent.act(&obs, "type_text", json!({"text": "诊断文件夹", "mode": "foreground"})));
    pause(500);
    println!("after typing: focus={:?}", platform::focused_description());
    let obs2 = agent.observe("Finder").unwrap();
    let _ = agent.act(&obs2, "send_hotkey", json!({"key": "return", "mode": "foreground"}));
    pause(800);
    println!("folder contents: {:?}", std::fs::read_dir(&root).unwrap().filter_map(Result::ok).map(|e| e.file_name()).collect::<Vec<_>>());
    let obs3 = agent.observe("Finder").unwrap();
    let _ = agent.act(&obs3, "send_hotkey", json!({"key": "w", "modifiers": ["cmd"], "mode": "foreground"}));
    activate(&front_before);
    unsafe { CGWarpMouseCursorPosition(mouse_before); }
    let _ = std::fs::remove_dir_all(&root);
}
