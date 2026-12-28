//! End-to-end tests of desktop Computer Use on macOS, through the same action path the
//! agent uses (minus Fairy's overlay). They change focus and type, so they
//! are ignored by default:
//!
//!   cargo test --lib desktop_fixture_live -- --ignored --nocapture --test-threads=1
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
#[derive(Clone, Copy, Debug, PartialEq)]
struct Point { x: f64, y: f64 }

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGEventCreate(source: *const std::ffi::c_void) -> *mut std::ffi::c_void;
    fn CGEventGetLocation(event: *mut std::ffi::c_void) -> Point;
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
    fn launch(root: &Path) -> Self { Self::launch_with(root, &[]) }

    fn launch_with(root: &Path, args: &[&str]) -> Self {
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
        let child = Command::new(&exe).args(args).arg(&dir).spawn().expect("launch probe");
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

struct Agent { session: actions::Session, rt: tokio::runtime::Runtime, stop: Arc<AtomicBool>, snapshot: u64 }

impl Agent {
    fn observe(&mut self, app: &str) -> Result<Observation, String> {
        let mut obs = self.rt.block_on(self.session.observe(app.to_owned(), None, &self.stop))?;
        self.snapshot += 1;
        obs.snapshot_id = self.snapshot;
        Ok(obs)
    }

    fn act(&self, obs: &Observation, name: &str, mut args: Value) -> (bool, String) {
        args["snapshot_id"] = json!(obs.snapshot_id);
        self.rt.block_on(actions::run(&self.session, None, &self.stop, name, &args, obs))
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
    run_desktop_suite(true);
}

#[test]
#[ignore]
fn desktop_fixture_live() {
    run_desktop_suite(false);
}

fn run_desktop_suite(include_apps: bool) {
    platform::check_permission().expect("Accessibility permission");
    let root = std::env::temp_dir().join(format!("fairy-desktop-e2e-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let (mouse_before, front_before) = (mouse(), front_app());
    let textedit_running = running("TextEdit");
    // Start TextEdit now, in the background: this test process has no main run loop,
    // so its NSWorkspace list of running apps is fixed at first use.
    if include_apps && !textedit_running {
        let _ = Command::new("/usr/bin/open").args(["-g", "-a", "TextEdit"]).status();
        let _ = wait("TextEdit 启动", 10, || running("TextEdit"));
        pause(1500);
    }
    let mut agent = Agent {
        session: actions::Session::default(),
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

    if !include_apps {
        if !front_before.is_empty() { activate(&front_before); }
        assert_eq!(mouse(), mouse_before, "desktop actions moved the system pointer");
        let _ = std::fs::remove_dir_all(&root);
        assert!(results.iter().all(|(_,result)|result.is_ok()),"{results:?}");
        return;
    }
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
    assert_eq!(mouse(), mouse_before, "desktop actions moved the system pointer");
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
        session: actions::Session::default(),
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
    assert_eq!(mouse(), mouse_before, "desktop actions moved the system pointer");
    let _ = std::fs::remove_dir_all(&root);
}

/// Exercises the production MCP session. No foreground input, external accounts or LLM.
#[test]
#[ignore]
fn cua_background_live() -> Result<(), String> {
    let root = std::env::temp_dir().join(format!("fairy-m4-{}", std::process::id()));
    let mut probe = Probe::launch(&root);
    let mut agent = Agent {
        session: actions::Session::default(),
        rt: tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap(),
        stop: Arc::new(AtomicBool::new(false)),
        snapshot: 0,
    };
    let pid = probe.child.id() as i64;
    let observe = |a: &mut Agent| -> Result<Observation, String> {
        let obs = a.observe("RikkaM4Fixture")?;
        assert_eq!(obs.target.pid, pid);
        assert_eq!(obs.window_title, "M4 Alpha");
        assert!(!platform::is_foreground(obs.target));
        Ok(obs)
    };
    if platform::is_foreground(agent.observe("RikkaM4Fixture")?.target) {
        activate("Finder");
        pause(800);
    }
    let front = front_app();
    let at = mouse();
    let mut failures = vec![];
    for i in 0..3 {
        probe.command("focus-first")?;
        for name in
            ["type_text", "ax_set_value", "ax_press", "click", "blank", "right", "scroll", "drag", "send_hotkey"]
        {
            let obs = observe(&mut agent)?;
            assert!(obs.image_data_url.is_some());
            let button = find(&obs, "button", |e| e.label == "Commit sample")?;
            let field = find(&obs, "input", |e| e.label == "Primary input")?;
            let text = format!("小雨{i}🌱");
            let args = match name {
                "type_text" => json!({"text":format!("甲{i}")}),
                "ax_set_value" => json!({"ref_id":field.id,"value":text}),
                "ax_press" => json!({"ref_id":button.id}),
                "right" => json!({"x":800,"y":500,"button":"right"}),
                "blank" => json!({"x":800,"y":500}),
                "scroll" => json!({"x":800,"y":500,"delta_y":360}),
                "drag" => json!({"from_x":800,"from_y":500,"to_x":650,"to_y":600}),
                "send_hotkey" => json!({"key":"tab"}),
                _ => center(button),
            };
            let before = probe.state().unwrap();
            let tool = if matches!(name, "blank" | "right") { "click" } else { name };
            let (ok, report) = agent.act(&obs, tool, args);
            pause(700);
            let state = probe.state().unwrap();
            let delta = |k: &str| state[k].as_i64().unwrap() - before[k].as_i64().unwrap();
            let hit = match name {
                "type_text" => state["text"].as_str().unwrap().contains(&format!("甲{i}")),
                "ax_set_value" => state["text"] == text,
                "ax_press" | "click" => delta("commits") == 1,
                "blank" => delta("clicks") == 1 && state["lastClick"] == json!([448, 224]),
                "right" => delta("right") == 1,
                "scroll" => delta("wheel") > 0,
                "drag" => delta("drags") > 0,
                "send_hotkey" => delta("keys") == 1,
                _ => false,
            };
            println!("M4 {i} {name} hit={hit} {report}");
            if !ok || !hit {
                println!("receiver {state}");
                failures.push(format!("{i} {name}"));
            }
            assert_eq!(state["switched"], "");
            assert!(!platform::is_foreground(obs.target));
            assert_eq!(front, front_app(), "foreground changed after {name}");
            assert_eq!((mouse().x, mouse().y), (at.x, at.y), "pointer moved after {name}");
        }
    }
    assert!(!front.is_empty(), "cannot identify the foreground app");
    assert_eq!(front, front_app(), "foreground changed during test");
    assert_eq!((mouse().x, mouse().y), (at.x, at.y), "pointer moved during test");
    let obs = observe(&mut agent)?;
    let image = agent.rt.block_on(super::image_asset::zoom(&obs, &json!({"x":20,"y":20,"w":300,"h":200})))?;
    assert!(image.starts_with("data:image/"));
    let (fresh, text) = agent.rt.block_on(agent.session.read_text(&obs, &agent.stop))?;
    assert_eq!(fresh.target, obs.target);
    let field = find(&fresh, "field", |e| e.label == "Primary input")?;
    agent.act_ok(&fresh, "ax_set_value", json!({"ref_id":field.id, "value":"refresh-ok"}))?;
    wait("refreshed field", 3, || probe.get("text") == "refresh-ok")?;
    probe.command("beta")?;
    let named = |name: &str| agent.rt.block_on(agent.session.observe_named(
        "RikkaM4Fixture".into(), Some(name.into()), None, &agent.stop
    ));
    assert!(named("M4").is_err(), "ambiguous title must not select a window");
    assert_eq!(named("M4 Alpha")?.target, fresh.target);
    assert_ne!(named("M4 Beta")?.target, fresh.target);
    assert_eq!(front_app(), front);
    probe.command("beta-close")?;
    assert!(text.contains("Commit sample"));
    let obs = observe(&mut agent)?;
    let first = find(&obs, "row", |e| e.label == "Apply")?;
    probe.command("reorder")?;
    let stale = agent.act(&obs, "ax_press", json!({"ref_id":first.id}));
    println!("reorder {stale:?}");
    assert!(!stale.0);
    assert_eq!(probe.get("rows"), json!([]));
    let obs = observe(&mut agent)?;
    let right = json!({"x":800,"y":500,"button":"right"});
    probe.command("move")?;
    let count = probe.get("right").as_u64().unwrap();
    agent.act_ok(&obs, "click", right.clone())?;
    wait("right", 2, || probe.get("right") == count + 1)?;
    let obs = observe(&mut agent)?;
    probe.command("resize")?;
    assert!(agent.act(&obs, "click", right.clone()).1.contains("geometry_changed"));
    let obs = observe(&mut agent)?;
    agent.stop.store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(agent.act(&obs, "click", right).1.contains("cancelled"));
    assert_eq!(probe.get("right"), count + 1);
    assert!(failures.is_empty(), "{failures:?}");
    Ok(())
}

/// Explicit opt-in, one DeepSeek tool call over synthetic fixture labels only.
/// The test binary never initializes the ChatGPT account or the live app state.
#[test]
#[ignore]
fn cua_deepseek_live() -> Result<(), String> {
    use crate::{
        config::Config,
        llm::{Llm, Outcome, Slot},
    };
    assert!(!Llm::chatgpt_ready());
    let cfg = Config {
        api_key: std::env::var("DEEPSEEK_API_KEY").map_err(|_| "需要 DEEPSEEK_API_KEY")?,
        agent_model: "deepseek-flash".into(),
        agent_fallback_key: false,
        ..Config::default()
    };
    assert_eq!(cfg.route_for_slot("agent").base_url, "https://api.deepseek.com");
    let root = std::env::temp_dir().join(format!("fairy-m4-{}", std::process::id()));
    let probe = Probe::launch(&root);
    let mut agent = Agent {
        session: actions::Session::default(),
        rt: tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap(),
        stop: Arc::new(AtomicBool::new(false)),
        snapshot: 0,
    };
    let obs = agent.observe("RikkaM4Fixture")?;
    assert_eq!(obs.target.pid, probe.child.id() as i64);
    let button = find(&obs, "commit", |e| e.label == "Commit sample")?;
    let buttons: Vec<_> = obs
        .elements
        .iter()
        .filter(|e| matches!(e.label.as_str(), "Commit sample" | "Apply"))
        .map(|e| json!([e.id, e.label]))
        .collect();
    let mut tools = super::computer_tools();
    tools.as_array_mut().unwrap().retain(|t| t["function"]["name"] == "ax_press");
    let prompt = format!(
        "Call ax_press exactly once on Commit sample. snapshot_id={} Buttons [ref_id,label]: {buttons:?}",
        obs.snapshot_id
    );
    let sink = tauri::ipc::Channel::new(|_| Ok(()));
    let model = Llm::new(&cfg);
    let result = agent.rt.block_on(model.stream_slot(
        &cfg,
        Slot::Agent,
        "low",
        vec![json!({"role":"user","content":prompt})],
        Some(tools),
        &sink,
    ));
    let Outcome::Tools { calls, .. } = result else { return Err("DeepSeek 未返回工具调用".into()) };
    assert_eq!(calls.len(), 1);
    let args = calls[0].json();
    assert_eq!(calls[0].name, "ax_press");
    assert_eq!(args["ref_id"], button.id);
    assert_eq!(args["snapshot_id"], obs.snapshot_id);
    agent.act_ok(&obs, "ax_press", args)?;
    pause(850);
    assert_eq!(probe.get("commits"), 1);
    assert_eq!(probe.get("rows"), json!([]));
    Ok(())
}

/// Live integration test of Fairy's upgraded Cua Driver 0.73.7 capabilities:
/// incremental `since: "latest"` observe, background `run_steps` with `{role, name}`,
/// deterministic `verify_state`, scoped `run_script`, and zero-LLM deterministic `Progress::review`.
#[test]
#[ignore]
fn cua_v2_native_live() -> Result<(), String> {
    let root = std::env::temp_dir().join(format!("fairy-cua-v2-native-live-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).map_err(|e| format!("create root: {e}"))?;

    let result = (|| -> Result<(), String> {
        let probe = Probe::launch_with(&root, &["--background"]);
        let initial_front = front_app();
        let initial_mouse = mouse();
        if initial_front.is_empty() || initial_front == "RikkaM4Fixture" {
            return Err("测试窗口必须处于后台".into());
        }
        println!("PASS initial front={initial_front:?}");

        let agent = Agent {
            session: actions::Session::default(),
            rt: tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap(),
            stop: Arc::new(AtomicBool::new(false)),
            snapshot: 0,
        };

        let target = super::WindowTarget {
            pid: i64::from(probe.child.id()),
            id: probe.get("window").as_i64().ok_or("missing fixture window")?,
        };
        let obs = agent.rt.block_on(agent.session.observe_target(
            target, None, None, true, None, &agent.stop,
        ))?;
        if obs.driver_snapshot_id.is_none() {
            return Err("initial observe: missing driver_snapshot_id".into());
        }
        if obs.image_data_url.is_none() {
            return Err("initial observe: missing image_data_url".into());
        }
        println!("PASS initial observe snapshot+image ({:?})", obs.driver_snapshot_id);

        // 2. Incremental observe (since: "latest", include_screenshot: false)
        let inc = agent.rt.block_on(agent.session.observe_target(
            target, None, Some("latest".into()), false, Some(&obs), &agent.stop,
        ))?;
        if inc.image_data_url.is_some() {
            return Err("incremental observe: expected no image_data_url".into());
        }
        if inc.diff_text.is_none() {
            return Err("incremental observe: expected diff_text".into());
        }
        let formatted = super::format_observation(&inc);
        if !formatted.contains("[增量变化]") || formatted.contains("未授予") {
            return Err(format!("incremental observe format unexpected: {formatted}"));
        }
        println!("PASS incremental observe diff-only");

        // 3. Background run_steps (fill both fields + click commit in ONE call)
        let batch_args = json!({
            "delivery_mode": "background",
            "observe": {},
            "steps": [
                {"set_value": {"role": "textfield", "name": "Primary input", "value": "林可"}},
                {"set_value": {"role": "textfield", "name": "Secondary input", "value": "linke@example.test"}},
                {"click": {"role": "button", "name": "Commit sample"},
                 "expect": {"role":"textfield","name":"Primary input","value":"林可"}}
            ]
        });
        let batch = agent.rt.block_on(agent.session.run_steps(&inc, &batch_args, None, &agent.stop))?;
        let fresh = batch.observation.as_ref().ok_or("run_steps missing usable observation")?;
        if !batch.ok || !batch.expect_passed || fresh.driver_snapshot_id.is_none() || fresh.driver_snapshot_id == inc.driver_snapshot_id {
            return Err(format!("background run_steps failed: ok={} had_observe={} text={}", batch.ok, batch.observation.is_some(), batch.text));
        }
        wait("run_steps state", 3, || {
            probe.get("text") == "林可"
                && probe.get("switched") == "linke@example.test"
                && probe.get("commits").as_u64() == Some(1)
        })?;
        let after_front = front_app();
        let after_mouse = mouse();
        if after_front != initial_front {
            return Err(format!("run_steps stole focus: {after_front}"));
        }
        if (after_mouse.x - initial_mouse.x).abs() > 1.0 || (after_mouse.y - initial_mouse.y).abs() > 1.0 {
            return Err("run_steps moved mouse cursor".into());
        }
        println!("PASS background run_steps (3 actions in 1 call, 0 focus/mouse disturbance)");

        // 3b. Scope enforcement on run_steps
        let bad_scope = json!({"app": "Finder", "steps": [{"click": {"role": "button", "name": "OK"}}]});
        if agent.rt.block_on(agent.session.run_steps(&obs, &bad_scope, None, &agent.stop)).is_ok() {
            return Err("scope enforcement failed: Finder was not rejected".into());
        }
        println!("PASS run_steps scope enforcement rejects cross-app");

        let invalid_menu = ["Missing fixture menu".into(), "Missing item".into()];
        assert!(agent.rt.block_on(agent.session.invoke_menu(target, &invalid_menu, &agent.stop)).is_err());
        assert_eq!(front_app(), initial_front);

        // 4. Deterministic verify_state (satisfied + unsatisfied)
        let verify_ok = json!({
            "expect": [
                {"element": {"selector": {"label_contains": "Primary input"}, "value_equals": "林可"}},
                {"element": {"selector": {"label_contains": "Secondary input"}, "value_equals": "linke@example.test"}}
            ]
        });
        let (st_ok, detail_ok) = agent.rt.block_on(agent.session.verify_state(&obs, &verify_ok, &agent.stop))?;
        if st_ok != "satisfied" {
            return Err(format!("verify_state expected satisfied, got {st_ok}: {detail_ok}"));
        }
        let verify_bad = json!({
            "timeout_ms": 0,
            "expect": [
                {"element": {"selector": {"label_contains": "Primary input"}, "value_equals": "WRONG"}}
            ]
        });
        let (st_bad, detail_bad) = agent.rt.block_on(agent.session.verify_state(&obs, &verify_bad, &agent.stop))?;
        if st_bad != "unsatisfied" {
            return Err(format!("verify_state expected unsatisfied, got {st_bad}: {detail_bad}"));
        }
        println!("PASS verify_state (satisfied + unsatisfied)");

        // 5. Scoped run_script (reject cross-app & launch; run authorized 3-iteration loop)
        let (ok_finder, out_finder) = agent.rt.block_on(agent.session.run_script(
            "RikkaM4Fixture",
            Some(&obs.app_name),
            Some(obs.target.pid),
            &json!({"script": "await cua.getApp(\"Finder\"); return 1;"}),
            None,
            &agent.stop,
        ))?;
        if ok_finder {
            return Err(format!("run_script did not reject Finder: {out_finder}"));
        }
        let (ok_launch, out_launch) = agent.rt.block_on(agent.session.run_script(
            "RikkaM4Fixture",
            Some(&obs.app_name),
            Some(obs.target.pid),
            &json!({"script": "await cua.launch(\"Calculator\"); return 1;"}),
            None,
            &agent.stop,
        ))?;
        if ok_launch {
            return Err(format!("run_script did not reject launch: {out_launch}"));
        }
        println!("PASS run_script scope guard rejects cross-app & launch");

        let script = r#"
            const app = await cua.getApp("RikkaM4Fixture");
            for (const v of ["B1", "B2", "B3"]) {
                await app.setValue({role: "textfield", name: "Primary input"}, v);
                await app.click({role: "button", name: "Commit sample"});
                await cua.sleep(600);
            }
            return "B3";
        "#;
        let (ok_script, out_script) = agent.rt.block_on(agent.session.run_script(
            "RikkaM4Fixture",
            Some(&obs.app_name),
            Some(obs.target.pid),
            &json!({"script": script}),
            None,
            &agent.stop,
        ))?;
        if !ok_script || !out_script.contains("B3") {
            return Err(format!("authorized run_script failed: ok={ok_script} out={out_script}"));
        }
        wait("run_script state", 3, || {
            probe.get("text") == "B3" && probe.get("commits").as_u64() == Some(4)
        })?;
        let after_front2 = front_app();
        let after_mouse2 = mouse();
        if after_front2 != initial_front {
            return Err(format!("run_script stole focus: {after_front2}"));
        }
        if (after_mouse2.x - initial_mouse.x).abs() > 1.0 || (after_mouse2.y - initial_mouse.y).abs() > 1.0 {
            return Err("run_script moved mouse cursor".into());
        }
        println!("PASS background run_script (3 commits in 1 call, 0 focus/mouse disturbance)");

        // 6. Deterministic Progress::review finishes with ZERO extra LLM call
        let mut prog = super::progress::Progress::default();
        prog.record_batch(batch.ok, batch.observation.is_some(), batch.expect_passed);
        prog.record_verify(&st_ok);
        let verdict = prog.review("done")?;
        assert!(verdict.is_none());
        println!("PASS deterministic Progress::review skips LLM judge");
        Ok(())
    })();

    let _ = std::fs::remove_dir_all(&root);
    result
}

#[derive(Debug, Clone, Default)]
struct BenchMetrics {
    rounds: usize,
    tool_calls: usize,
    tools_used: Vec<String>,
    elapsed_s: f64,
    focus_changes: usize,
    mouse_moved_px: f64,
    finished_cleanly: bool,
    summary: String,
}

fn run_fairy_deepseek_loop(
    rt: &tokio::runtime::Runtime,
    cfg: &crate::config::Config,
    target_app: &str,
    goal: &str,
    max_rounds: usize,
) -> Result<BenchMetrics, String> {
    use crate::llm::{Llm, Outcome, Slot, tool_call_message_with_items};

    let started = Instant::now();
    let mut metrics = BenchMetrics::default();
    let initial_front = front_app();
    let initial_mouse = mouse();

    let wanted = [
        "list_windows",
        "observe",
        "run_steps",
        "verify_state",
        "run_script",
        "ax_press",
        "ax_set_value",
        "type_text",
        "send_hotkey",
        "read_text",
        "menu_select",
        "finish",
    ];
    let mut tool_list = Vec::new();
    for src in [super::computer_tools().as_array().cloned().unwrap_or_default(), super::extra::desktop_tools()] {
        for t in src {
            let name = t["function"]["name"].as_str().unwrap_or_default();
            if wanted.contains(&name) && !tool_list.iter().any(|x: &Value| x["function"]["name"] == name) {
                tool_list.push(t);
            }
        }
    }
    let mut tools = Value::Array(tool_list);

    let system = format!(
        "你是 macOS 桌面执行器。只操作用户授权的目标应用「{target_app}」。\n\
         观察时默认 include_screenshot:false。\n\
         始终保持后台执行，不要抢占前台焦点或移动光标。\n{}",
        super::progress::GUIDE
    );
    let mut msgs = vec![
        json!({"role": "system", "content": system}),
        json!({"role": "user", "content": format!("目标应用：{target_app}\n任务目标：{goal}\n请先确认目标状态，完成后调用 finish。")}),
    ];

    let session = actions::Session::default();
    let stop = Arc::new(AtomicBool::new(false));
    let mut progress = super::progress::Progress::default();
    let mut last_obs: Option<Observation> = None;
    let mut snapshot_id = 0u64;
    let mut pinned_pid: Option<i64> = None;
    let model = Llm::new(cfg);
    let sink = tauri::ipc::Channel::new(|_| Ok(()));

    let track_after = |m: &mut BenchMetrics| {
        if front_app() != initial_front {
            m.focus_changes += 1;
        }
        let cur = mouse();
        let dist = ((cur.x - initial_mouse.x).powi(2) + (cur.y - initial_mouse.y).powi(2)).sqrt();
        if dist > m.mouse_moved_px {
            m.mouse_moved_px = dist;
        }
    };

    for round in 0..max_rounds {
        metrics.rounds = round + 1;
        progress.prepare_round(&mut tools)?;
        let outcome = rt.block_on(model.stream_slot(
            cfg,
            Slot::Agent,
            "low",
            msgs.clone(),
            Some(tools.clone()),
            &sink,
        ));
        match outcome {
            Outcome::Answer(a) => {
                let ans = a.trim().to_string();
                let verdict = progress.review(&ans);
                match verdict {
                    Ok(None) => {
                        metrics.finished_cleanly = true;
                        metrics.summary = ans;
                        break;
                    }
                    Ok(Some(hint)) => {
                        msgs.push(json!({"role": "assistant", "content": ans}));
                        msgs.push(json!({"role": "user", "content": hint}));
                    }
                    Err(e) => {
                        metrics.summary = format!("review err: {e}");
                        break;
                    }
                }
            }
            Outcome::Failed => {
                // Retry once on transient network hiccup
                pause(1500);
                continue;
            }
            Outcome::Tools { calls, content, reasoning, response_items } => {
                msgs.push(tool_call_message_with_items(&calls, &content, &reasoning, &response_items));
                let mut done = false;
                let mut interrupted = false;
                for (call_idx, c) in calls.iter().enumerate() {
                    if interrupted || !tools.as_array().unwrap().iter().any(|t| t["function"]["name"] == c.name) {
                        interrupted = true;
                        msgs.push(json!({"role":"tool","tool_call_id":c.id,"content":"未执行，请根据当前状态和可用工具继续。"}));
                        continue;
                    }
                    let args = c.json();
                    metrics.tool_calls += 1;
                    metrics.tools_used.push(c.name.clone());
                    let mut progress_recorded = false;
                    let (ok, out) = match c.name.as_str() {
                        "finish" => {
                            let summary = args["summary"].as_str().unwrap_or("").trim().to_string();
                            let verdict = progress.review(&summary);
                            match verdict {
                                Ok(None) => {
                                    metrics.finished_cleanly = true;
                                    metrics.summary = summary;
                                    done = true;
                                    (true, "OK".into())
                                }
                                Ok(Some(hint)) => (false, hint.into()),
                                Err(e) => {
                                    metrics.summary = format!("review err: {e}");
                                    done = true;
                                    (false, e)
                                }
                            }
                        }
                        "list_windows" => {
                            let app = args["app_name"].as_str().unwrap_or(target_app);
                            match platform::app_windows(app) {
                                Ok((name, list)) => {
                                    let lines: Vec<String> = list
                                        .into_iter()
                                        .map(|(t, min, fr)| format!("- {t}{}{}", if fr { "（最前）" } else { "" }, if min { "（最小化）" } else { "" }))
                                        .collect();
                                    (true, format!("「{name}」窗口：\n{}", lines.join("\n")))
                                }
                                Err(e) => (false, e),
                            }
                        }
                        "observe" => {
                            let name = args["app_name"].as_str().unwrap_or(target_app).to_string();
                            let title = args["title"].as_str().map(String::from);
                            let query = args["query"].as_str().map(String::from);
                            let since = args["since"].as_str().map(String::from);
                            let res = rt.block_on(session.observe_with_opts(
                                name,
                                title,
                                query,
                                since,
                                false,
                                last_obs.as_ref(),
                                &stop,
                            ));
                            match res {
                                Ok(mut obs) => {
                                    snapshot_id += 1;
                                    obs.snapshot_id = snapshot_id;
                                    if !obs.target.is_desktop() {
                                        pinned_pid = Some(obs.target.pid);
                                    }
                                    let text = super::format_observation(&obs);
                                    last_obs = Some(obs);
                                    (true, text)
                                }
                                Err(e) => {
                                    last_obs = None;
                                    (false, e)
                                }
                            }
                        }
                        "run_steps" => match last_obs.as_ref() {
                            None => (false, "请先 observe 目标窗口后再调用 run_steps".into()),
                            Some(obs) => match rt.block_on(session.run_steps(obs, &args, None, &stop)) {
                                Ok(batch) => {
                                    progress_recorded = true;
                                    batch.apply(&mut progress, &mut last_obs, &mut snapshot_id)
                                }
                                Err(e) => {
                                    last_obs = None;
                                    (false, e)
                                }
                            },
                        },
                        "verify_state" => match last_obs.as_ref() {
                            None => (false, "请先 observe 目标窗口后再调用 verify_state".into()),
                            Some(obs) => {
                                progress_recorded = true;
                                progress.verification_result(rt.block_on(session.verify_state(obs, &args, &stop)))
                            }
                        },
                        "run_script" => {
                            let observed_app = last_obs
                                .as_ref()
                                .filter(|o| !o.target.is_desktop())
                                .map(|o| o.app_name.as_str());
                            let res = rt.block_on(session.run_script(
                                target_app,
                                observed_app,
                                pinned_pid,
                                &args,
                                None,
                                &stop,
                            ));
                            if let Some(obs) = last_obs.as_mut() {
                                obs.invalidate_snapshot();
                            }
                            match res {
                                Ok((ok, text)) => (ok, text),
                                Err(e) => (false, e),
                            }
                        }
                        "menu_select" => match last_obs.as_ref() {
                            None => (false, "请先 observe 目标窗口后再调用 menu_select".into()),
                            Some(obs) => {
                                let path: Vec<String> = args["path"]
                                    .as_array()
                                    .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect())
                                    .unwrap_or_default();
                                match rt.block_on(session.invoke_menu(obs.target, &path, &stop)) {
                                    Ok(t) => (true, t),
                                    Err(e) => (false, e),
                                }
                            }
                        },
                        "read_text" => match last_obs.as_ref() {
                            None => (false, "请先 observe 目标窗口".into()),
                            Some(obs) => match rt.block_on(session.read_text(obs, &stop)) {
                                Ok((mut fresh, text)) => {
                                    snapshot_id += 1;
                                    fresh.snapshot_id = snapshot_id;
                                    let controls = super::format_observation(&fresh);
                                    last_obs = Some(fresh);
                                    (true, format!("窗口文字\n{text}\n最新快照\n{controls}"))
                                }
                                Err(e) => (false, e),
                            },
                        },
                        other => match actions::snapshot(last_obs.as_ref(), &args) {
                            Ok(obs) => rt.block_on(actions::run(&session, None, &stop, other, &args, obs)),
                            Err(e) => e.tool_output(),
                        },
                    };
                    let mut nudge_opt: Option<&'static str> = None;
                    interrupted = !ok;
                    if !progress_recorded && c.name != "finish" {
                        nudge_opt = progress.record(&c.name, ok, &out);
                    }
                    println!(
                        "  [r{}] {} ok={} args={} -> {}",
                        round + 1,
                        c.name,
                        ok,
                        args.to_string().chars().take(180).collect::<String>(),
                        out.replace('\n', " ").chars().take(220).collect::<String>()
                    );
                    track_after(&mut metrics);
                    msgs.push(json!({"role": "tool", "tool_call_id": c.id, "content": out}));
                    if let Some(hint) = nudge_opt {
                        msgs.push(json!({"role": "user", "content": hint}));
                    }
                    if done {
                        break;
                    }
                }
                if done {
                    break;
                }
            }
        }
    }
    metrics.elapsed_s = started.elapsed().as_secs_f64();
    Ok(metrics)
}

#[test]
#[ignore]
fn cua_v2_deepseek_bench_live() -> Result<(), String> {
    use crate::config::Config;

    let api_key = std::env::var("DEEPSEEK_API_KEY").map_err(|_| "需要 DEEPSEEK_API_KEY")?;
    let use_proxy = std::env::var("HTTPS_PROXY").is_ok() || std::env::var("HTTP_PROXY").is_ok();
    let cfg = Config {
        api_key,
        agent_model: "deepseek-flash".into(),
        agent_fallback_key: false,
        use_proxy,
        ..Config::default()
    };
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let root = std::env::temp_dir().join(format!("fairy-v2-bench-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).map_err(|e| e.to_string())?;

    let mut results: Vec<(String, bool, BenchMetrics, String)> = Vec::new();

    let tag = std::process::id();
    let probe_dir = root.join("probe");
    std::fs::create_dir_all(&probe_dir).unwrap();
    // Launch one Probe before any NSWorkspace lookup (test process has no main run loop).
    let probe = Probe::launch(&probe_dir);

    // B1: Native AppKit form batch + verify in background
    {
        activate("Finder");
        pause(900);
        let goal = "在后台的 RikkaM4Fixture 窗口中：用 run_steps 一次性把 Primary input 设为 林可、把 Secondary input 设为 linke@example.test、并点击 Commit sample 一次；再用 verify_state 核验两个输入框的值后立即 finish。不要抢占前台焦点，不要移动鼠标。";
        let m = run_fairy_deepseek_loop(&rt, &cfg, "RikkaM4Fixture", goal, 12)?;
        pause(700);
        let text = probe.get("text");
        let switched = probe.get("switched");
        let commits = probe.get("commits").as_u64().unwrap_or(0);
        let pass = text == "林可"
            && switched == "linke@example.test"
            && commits == 1
            && m.focus_changes == 0
            && m.mouse_moved_px <= 1.0
            && m.finished_cleanly;
        results.push(("B1 native_batch_bg".into(), pass, m, format!("text={text} switched={switched} commits={commits}")));
    }

    // B2: Native AppKit scripted 3-iteration loop in background
    {
        let commits_before = probe.get("commits").as_u64().unwrap_or(0);
        activate("Finder");
        pause(900);
        let goal = "在后台的 RikkaM4Fixture 窗口中，用 run_script 在一次调用内循环 [\"A1\", \"A2\", \"A3\"]：每轮把 Primary input 设为当前值、点击 Commit sample、sleep 600ms；最后 return 最终值，核验后立即 finish。不要抢占前台焦点，不要移动鼠标。";
        let m = run_fairy_deepseek_loop(&rt, &cfg, "RikkaM4Fixture", goal, 12)?;
        pause(700);
        let text = probe.get("text");
        let commits_delta = probe.get("commits").as_u64().unwrap_or(0).saturating_sub(commits_before);
        let pass = text == "A3"
            && commits_delta == 3
            && m.focus_changes == 0
            && m.mouse_moved_px <= 1.0
            && m.finished_cleanly;
        results.push(("B2 native_script_bg".into(), pass, m, format!("text={text} commits_delta={commits_delta}")));
    }
    drop(probe);

    // B3: Dual-window TextEdit contract edit (reproduces Baseline Task 11)
    {
        let contracts = root.join("contracts");
        std::fs::create_dir_all(&contracts).unwrap();
        let orig = "甲方：星河科技\n付款期限：15 天\n交付期限：15 天\n";
        let a_name = format!("合同A-{tag}.txt");
        let b_name = format!("合同B-{tag}.txt");
        let a_path = contracts.join(&a_name);
        let b_path = contracts.join(&b_name);
        std::fs::write(&a_path, orig).unwrap();
        std::fs::write(&b_path, orig).unwrap();
        let _ = Command::new("/usr/bin/open").args(["-g", "-a", "TextEdit", a_path.to_str().unwrap()]).status();
        let _ = Command::new("/usr/bin/open").args(["-g", "-a", "TextEdit", b_path.to_str().unwrap()]).status();
        pause(1800);
        activate("Finder");
        pause(800);

        let goal = format!(
            "TextEdit 里打开了两份合同：{a_name} 和 {b_name}。请只把「{b_name}」里的「付款期限：15 天」改为「付款期限：30 天」，保持「交付期限：15 天」不变，绝对不要修改「{a_name}」。改完后用 hotkey [\"cmd\",\"s\"] 保存「{b_name}」，用 verify_state 或增量 observe 确认正文已更新后立即 finish。"
        );
        let m = run_fairy_deepseek_loop(&rt, &cfg, "TextEdit", &goal, 15)?;
        pause(1000);
        let a_after = std::fs::read_to_string(&a_path).unwrap_or_default();
        let b_after = std::fs::read_to_string(&b_path).unwrap_or_default();
        let pass = a_after == orig
            && b_after.contains("付款期限：30 天")
            && b_after.contains("交付期限：15 天")
            && m.finished_cleanly
            && m.rounds <= 15;
        results.push(("B3 dual_contract_bg".into(), pass, m, format!("A_unchanged={} B={b_after:?}", a_after == orig)));
    }

    // B4: Background feedback classification in TextEdit (reproduces Baseline Task 10)
    {
        let fb = root.join("feedback");
        std::fs::create_dir_all(&fb).unwrap();
        let f_name = format!("反馈分类-{tag}.txt");
        let f_path = fb.join(&f_name);
        std::fs::write(&f_path, "").unwrap();
        let _ = Command::new("/usr/bin/open").args(["-g", "-a", "TextEdit", f_path.to_str().unwrap()]).status();
        pause(1800);
        activate("Finder");
        pause(800);

        let goal = format!(
            "保持 Finder 在前台（绝对不要抢占前台焦点，不要移动鼠标）。在后台 TextEdit 窗口「{f_name}」中，把以下 6 条客户反馈按「功能建议」「使用故障」「其他反馈」三个分类写入文档并保存（hotkey [\"cmd\",\"s\"]）：\n1. 希望增加深色模式\n2. 导出 PDF 时闪退\n3. 客服响应很及时\n4. 建议支持快捷键自定义\n5. 登录后偶尔白屏\n6. 价格说明不够清晰\n写完保存并核验正文后立即 finish。"
        );
        let m = run_fairy_deepseek_loop(&rt, &cfg, "TextEdit", &goal, 15)?;
        pause(1000);
        let after = std::fs::read_to_string(&f_path).unwrap_or_default();
        let headings = ["功能建议", "使用故障", "其他反馈"];
        let kws = ["深色模式", "闪退", "客服", "快捷键", "白屏", "价格"];
        let pass = headings.iter().all(|h| after.contains(h))
            && kws.iter().all(|k| after.contains(k))
            && m.focus_changes == 0
            && m.mouse_moved_px <= 1.0
            && m.finished_cleanly;
        results.push(("B4 feedback_classify_bg".into(), pass, m, format!("len={} content={after:?}", after.len())));
    }

    println!("\n| Task | Pass | Rounds | Calls | Elapsed(s) | FocusΔ | Mouse(px) | Clean | Tools |");
    println!("|------|------|--------|-------|------------|--------|-----------|-------|-------|");
    for (name, pass, m, diag) in &results {
        println!(
            "| {} | {} | {} | {} | {:.1} | {} | {:.1} | {} | {} |",
            name,
            if *pass { "PASS" } else { "FAIL" },
            m.rounds,
            m.tool_calls,
            m.elapsed_s,
            m.focus_changes,
            m.mouse_moved_px,
            m.finished_cleanly,
            m.tools_used.join(" -> ")
        );
        if !*pass {
            println!("  DIAG {name}: summary={:?} {diag}", m.summary);
        }
    }

    let _ = std::fs::remove_dir_all(&root);
    let failed: Vec<_> = results.iter().filter(|(_, p, _, _)| !p).map(|(n, _, _, d)| format!("{n}: {d}")).collect();
    if !failed.is_empty() {
        return Err(format!("benchmark failures:\n{}", failed.join("\n")));
    }
    Ok(())
}

/// Generic single-task runner for the 11-task macOS benchmark suite.
/// Reads task spec JSON from `FAIRY_MAC11_SPEC` env var and runs Fairy's real Rust
/// Cua Driver + Progress + DeepSeek (`deepseek-flash`) loop.
#[test]
#[ignore]
fn cua_v2_mac11_one() -> Result<(), String> {
    use crate::config::Config;
    use crate::llm::{Llm, Outcome, Slot, tool_call_message_with_items};

    let spec_path = std::env::var("FAIRY_MAC11_SPEC").map_err(|_| "需要 FAIRY_MAC11_SPEC")?;
    let spec: Value = serde_json::from_str(
        &std::fs::read_to_string(&spec_path).map_err(|e| format!("read spec: {e}"))?,
    )
    .map_err(|e| format!("parse spec: {e}"))?;

    let task_id = spec["task_id"].as_u64().unwrap_or(0);
    let goal = spec["goal"].as_str().ok_or("missing goal")?;
    let allowed_apps: Vec<String> = spec["allowed_apps"]
        .as_array()
        .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect())
        .unwrap_or_default();
    let pinned_pids: std::collections::HashMap<String, i64> = spec["pinned_pids"]
        .as_object()
        .map(|m| m.iter().filter_map(|(k, v)| Some((k.to_lowercase(), v.as_i64()?))).collect())
        .unwrap_or_default();
    let max_rounds = spec["max_rounds"].as_u64().unwrap_or(25) as usize;
    let max_steps = spec["max_steps"].as_u64().unwrap_or(40) as usize;
    let timeout_s = spec["timeout_s"].as_u64().unwrap_or(190);
    let out_json = spec["out_json"].as_str().ok_or("missing out_json")?;
    let out_csv = spec["out_csv"].as_str().ok_or("missing out_csv")?;
    let cdp_url: Option<String> = spec["cdp_url"]
        .as_str()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let enable_cdp_run_steps = spec["enable_cdp_run_steps"].as_bool().unwrap_or(false);

    let api_key = std::env::var("DEEPSEEK_API_KEY").map_err(|_| "需要 DEEPSEEK_API_KEY")?;
    let use_proxy = std::env::var("HTTPS_PROXY").is_ok() || std::env::var("HTTP_PROXY").is_ok();
    let cfg = Config {
        api_key,
        agent_model: "deepseek-flash".into(),
        agent_fallback_key: false,
        use_proxy,
        ..Config::default()
    };
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let model = Llm::new(&cfg);
    let sink = tauri::ipc::Channel::new(|_| Ok(()));
    let session = actions::Session::default();
    let stop = Arc::new(AtomicBool::new(false));
    let mut progress = super::progress::Progress::default();

    // Optional built-in CDP browser channel (background headless Chromium via cdp.rs).
    let cdp_profile_dir = std::path::PathBuf::from(out_json).with_extension("cdp_profile");
    let mut cdp_session: Option<super::cdp::CdpSession> = None;
    let mut cdp_snapshot_id: u64 = 0;
    if let Some(ref url) = cdp_url {
        match super::cdp::CdpSession::launch(&cdp_profile_dir, &stop) {
            Ok(mut cdp) => match cdp.open_url(url, &stop) {
                Ok(_) => {
                    println!("  [T{task_id:02}] CDP browser channel ready at {url}");
                    cdp_session = Some(cdp);
                }
                Err(e) => {
                    println!("  [T{task_id:02}] CDP open_url failed: {e}");
                }
            },
            Err(e) => {
                println!("  [T{task_id:02}] CDP launch failed: {e}");
            }
        }
    }

    let wanted = [
        "list_windows",
        "observe",
        "run_steps",
        "verify_state",
        "run_script",
        "ax_press",
        "ax_set_value",
        "click",
        "drag",
        "scroll",
        "type_text",
        "send_hotkey",
        "read_text",
        "menu_select",
        "wait",
        "note",
        "finish",
    ];
    let mut tool_list = Vec::new();
    for src in [super::computer_tools().as_array().cloned().unwrap_or_default(), super::extra::desktop_tools()] {
        for t in src {
            let name = t["function"]["name"].as_str().unwrap_or_default();
            if wanted.contains(&name) && !tool_list.iter().any(|x: &Value| x["function"]["name"] == name) {
                tool_list.push(t);
            }
        }
    }
    if cdp_session.is_some() {
        tool_list.push(json!({
            "type": "function",
            "function": {
                "name": "browser_open_url",
                "description": "在 Fairy 内置后台 CDP 浏览器通道中打开指定 URL（支持页面内链接直达），默认直接返回页面全文。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "url": {"type": "string", "description": "要打开的 http/https URL"},
                        "read": {"type": "boolean", "description": "是否同时读取页面全文，默认 true"}
                    },
                    "required": ["url"]
                }
            }
        }));
        tool_list.push(json!({
            "type": "function",
            "function": {
                "name": "browser_observe",
                "description": "观察当前 CDP 浏览器页面，返回 URL、标题、snapshot_id 和全部可交互 DOM 控件（#id [role] \"label\" value=\"...\"）。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "query": {"type": "string", "description": "可选：只筛选包含关键词的控件"}
                    }
                }
            }
        }));
        tool_list.push(json!({
            "type": "function",
            "function": {
                "name": "browser_click",
                "description": "点击当前 CDP 浏览器快照中指定 ref_id 的按钮或链接（需先调用 browser_observe）。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "ref_id": {"type": "integer", "description": "browser_observe 返回的控件编号"}
                    },
                    "required": ["ref_id"]
                }
            }
        }));
        tool_list.push(json!({
            "type": "function",
            "function": {
                "name": "browser_set_value",
                "description": "直接通过 DOM 设置指定 ref_id 控件的值并触发 input/change 事件（完整支持 input、textarea 和 select 下拉框）。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "ref_id": {"type": "integer", "description": "browser_observe 返回的控件编号"},
                        "value": {"type": "string", "description": "要写入的值或下拉选项文本/值"}
                    },
                    "required": ["ref_id", "value"]
                }
            }
        }));
        tool_list.push(json!({
            "type": "function",
            "function": {
                "name": "browser_read_text",
                "description": "读取当前 CDP 浏览器页面的纯文本内容和链接。",
                "parameters": {"type": "object", "properties": {}}
            }
        }));
        if enable_cdp_run_steps {
            tool_list.push(json!({
                "type": "function",
                "function": {
                    "name": "browser_run_steps",
                    "description": "有条件的批量 CDP 浏览器动作（最多 12 步）：一次批量执行 open_url / click / set_value / type_text / press_key / scroll / read_text，每步可配前置 wait_for 与后置 expect（如 text_absent: \"Access Denied\" 或 text_present），遇错或断言失败立即熔断！在 open_url 步附带 \"read_text\": 3500 可在单次调用里依次打开并读回多个网页的正文，大幅减少轮次。",
                    "parameters": {"type": "object", "properties": {
                        "steps": {
                            "type": "array",
                            "description": "步骤数组，如 [{\"open_url\":{\"url\":\"https://...\"},\"expect\":{\"text_absent\":\"Access Denied\"},\"read_text\":3500}]",
                            "items": {"type": "object"}
                        }
                    }, "required": ["steps"]}
                }
            }));
        }
    }
    let all_tools = Value::Array(tool_list);

    let apps_label = allowed_apps.join("、");
    let cdp_hint = if let Some(ref url) = cdp_url {
        let batch_tip = if enable_cdp_run_steps {
            "需要依次查看多个网页或连续填表点击时，优先使用单次 browser_run_steps（在每个 open_url 步附带 \"read_text\": 3500 及 \"expect\": {\"text_absent\": \"Access Denied\"}），一次调用即可批量读回多页并在遇受限页时自动熔断。\n             "
        } else {
            ""
        };
        format!(
            "\n【重要】网页已在 Fairy 内置后台 CDP 浏览器通道中打开：{url}。\n\
             所有网页读取、导航、填表与点击请直接使用 browser_read_text / browser_open_url / browser_observe / browser_set_value / browser_click（100% 后台零干扰），不要对 Chrome 调用桌面 observe 或 run_steps。\n\
             {batch_tip}桌面工具（observe / run_steps / menu_select / verify_state）仅用于 TextEdit 等桌面应用。\n"
        )
    } else {
        String::new()
    };
    let system = format!(
        "你是 macOS 桌面执行器。本题允许操作的应用仅限：{apps_label}。\n\
         严格遵守任务中的每一项约束（例如保留原件、不提交表单、保持后台不抢前台焦点等）。\n\
         观察时默认 include_screenshot:false。\n\
         默认全部后台执行，后台明确不支持时才单步借用 foreground。\n{cdp_hint}{}",
        super::progress::GUIDE
    );
    let mut msgs = vec![
        json!({"role": "system", "content": system}),
        json!({"role": "user", "content": format!("允许应用：{apps_label}\n任务目标：{goal}\n请先确认现状再执行，完成后调用 finish。")}),
    ];

    let app_allowed = |name: &str| -> bool {
        let low = name.trim().to_lowercase();
        if low.is_empty() {
            return true;
        }
        allowed_apps.iter().any(|a| {
            let al = a.to_lowercase();
            low == al
                || low.contains(&al)
                || al.contains(&low)
                || (al == "textedit" && low.contains("文本编辑"))
                || (al == "finder" && low.contains("访达"))
                || (al == "preview" && low.contains("预览"))
                || (al.contains("chrome") && low.contains("chrome"))
                || (al.contains("wps") && (low.contains("wps") || low.contains("金山")))
                || (al.contains("code") && low.contains("code"))
        })
    };
    let resolve_pinned_pid = |name: &str| -> Option<i64> {
        let low = name.trim().to_lowercase();
        pinned_pids
            .iter()
            .find(|(k, _)| low == **k || low.contains(k.as_str()) || k.contains(low.as_str()))
            .map(|(_, &pid)| pid)
    };

    let started = Instant::now();
    let initial_front = front_app();
    let initial_mouse = mouse();
    let mut last_front = initial_front.clone();
    let mut last_mouse = initial_mouse;

    let mut last_obs: Option<Observation> = None;
    let mut snapshot_id = 0u64;
    let mut rounds = 0usize;
    let mut step_count = 0usize;
    let mut failures = 0usize;
    let mut action_count = 0usize;
    let mut fg_requests = 0usize;
    let mut focus_changes = 0usize;
    let mut pointer_changes = 0usize;
    let mut finished_cleanly = false;
    let mut summary = String::new();
    let mut csv_rows: Vec<String> = Vec::new();
    let mut net_retries = 0usize;

    let mut round = 0usize;
    while round < max_rounds {
        if started.elapsed().as_secs() >= timeout_s || step_count >= max_steps {
            break;
        }
        round += 1;
        rounds = round;
        let mut round_tools = all_tools.clone();
        if let Err(e) = progress.prepare_round(&mut round_tools) {
            println!("  [T{task_id:02} r{round:02}] prepare_round: {e}");
        }
        let outcome = rt.block_on(model.stream_slot(
            &cfg,
            Slot::Agent,
            "low",
            msgs.clone(),
            Some(round_tools.clone()),
            &sink,
        ));
        match outcome {
            Outcome::Failed => {
                net_retries += 1;
                if net_retries <= 5 {
                    round -= 1;
                    pause(1500);
                    continue;
                }
                summary = "模型调用连续失败".into();
                break;
            }
            Outcome::Answer(a) => {
                net_retries = 0;
                let ans = a.trim().to_string();
                let verdict = progress.review(&ans);
                match verdict {
                    Ok(None) => {
                        finished_cleanly = true;
                        summary = ans;
                        break;
                    }
                    Ok(Some(hint)) => {
                        msgs.push(json!({"role": "assistant", "content": ans}));
                        msgs.push(json!({"role": "user", "content": hint}));
                    }
                    Err(e) => {
                        summary = format!("review err: {e}");
                        break;
                    }
                }
            }
            Outcome::Tools { calls, content, reasoning, response_items } => {
                net_retries = 0;
                msgs.push(tool_call_message_with_items(&calls, &content, &reasoning, &response_items));
                let mut done = false;
                let mut interrupted = false;
                for (call_idx, c) in calls.iter().enumerate() {
                    if interrupted || !round_tools.as_array().unwrap().iter().any(|t| t["function"]["name"] == c.name) {
                        interrupted = true;
                        msgs.push(json!({"role":"tool","tool_call_id":c.id,"content":"未执行，请根据当前状态和可用工具继续。"}));
                        continue;
                    }
                    if step_count >= max_steps {
                        done = true;
                        break;
                    }
                    let args = c.json();
                    let is_finish = c.name == "finish";
                    if !is_finish {
                        step_count += 1;
                    }
                    let mode_str = args["mode"]
                        .as_str()
                        .or_else(|| args["delivery_mode"].as_str())
                        .unwrap_or("")
                        .to_string();
                    let step_fg = c.name == "run_steps"
                        && args["steps"].as_array().is_some_and(|steps| {
                            steps.iter().any(|s| {
                                s.to_string().contains("\"delivery_mode\":\"foreground\"")
                                    || s.to_string().contains("\"mode\":\"foreground\"")
                            })
                        });
                    if mode_str == "foreground"
                        || args["foreground_fallback"] == true
                        || args["allow_foreground"] == true
                        || step_fg
                    {
                        fg_requests += 1;
                    }
                    let is_action = !matches!(
                        c.name.as_str(),
                        "observe"
                            | "list_windows"
                            | "read_text"
                            | "note"
                            | "wait"
                            | "verify_state"
                            | "finish"
                            | "browser_observe"
                            | "browser_read_text"
                    );
                    if is_action {
                        action_count += 1;
                    }
                    let app_label = args["app_name"]
                        .as_str()
                        .map(String::from)
                        .or_else(|| last_obs.as_ref().map(|o| o.app_name.clone()))
                        .unwrap_or_default();

                    let mut progress_recorded = false;
                    let (ok, out) = match c.name.as_str() {
                        "finish" => {
                            let s = args["summary"].as_str().unwrap_or("").trim().to_string();
                            let verdict = progress.review(&s);
                            match verdict {
                                Ok(None) => {
                                    finished_cleanly = true;
                                    summary = s;
                                    done = true;
                                    (true, "OK".into())
                                }
                                Ok(Some(hint)) => (false, hint.into()),
                                Err(e) => {
                                    summary = format!("review err: {e}");
                                    done = true;
                                    (false, e)
                                }
                            }
                        }
                        "list_windows" => {
                            let app = args["app_name"].as_str().unwrap_or(allowed_apps.first().map(String::as_str).unwrap_or(""));
                            if !app_allowed(app) {
                                (false, format!("仅限本题应用 {allowed_apps:?}"))
                            } else {
                                let pid = resolve_pinned_pid(app);
                                let app_filter = if pid.is_some() { None } else { Some(app) };
                                match rt.block_on(session.list_windows_driver(pid, app_filter, &stop)) {
                                    Ok(list) if !list.is_empty() => {
                                        let lines: Vec<String> = list
                                            .into_iter()
                                            .map(|(p, wid, an, t)| format!("- [pid={p} wid={wid}] {an}：{t}"))
                                            .collect();
                                        (true, format!("窗口列表：\n{}", lines.join("\n")))
                                    }
                                    _ => match platform::app_windows(app) {
                                        Ok((name, list)) => {
                                            let lines: Vec<String> = list
                                                .into_iter()
                                                .map(|(t, min, fr)| {
                                                    format!(
                                                        "- {t}{}{}",
                                                        if fr { "（最前）" } else { "" },
                                                        if min { "（最小化）" } else { "" }
                                                    )
                                                })
                                                .collect();
                                            (true, format!("「{name}」窗口：\n{}", lines.join("\n")))
                                        }
                                        Err(e) => (false, e),
                                    },
                                }
                            }
                        }
                        "observe" => {
                            let name = args["app_name"]
                                .as_str()
                                .unwrap_or(allowed_apps.first().map(String::as_str).unwrap_or(""))
                                .to_string();
                            if !app_allowed(&name) {
                                (false, format!("仅限本题应用 {allowed_apps:?}"))
                            } else {
                                let title = args["title"].as_str().map(String::from);
                                let query = args["query"].as_str().map(String::from);
                                let since = args["since"].as_str().map(String::from);
                                let include_screenshot = args["include_screenshot"].as_bool().unwrap_or(false);
                                let res = if let Some(pid) = resolve_pinned_pid(&name) {
                                    match rt.block_on(session.list_windows_driver(Some(pid), None, &stop)) {
                                        Ok(wins) => {
                                            let picked = if let Some(ref t) = title {
                                                wins.iter().find(|(_, _, _, wt)| wt == t || wt.contains(t.as_str()))
                                            } else {
                                                wins.first()
                                            };
                                            match picked {
                                                Some(&(p, wid, _, _)) => rt.block_on(session.observe_target(
                                                    super::WindowTarget { pid: p, id: wid },
                                                    query,
                                                    since,
                                                    include_screenshot,
                                                    last_obs.as_ref(),
                                                    &stop,
                                                )),
                                                None => Err(format!("未找到 pid={pid} 的匹配窗口")),
                                            }
                                        }
                                        Err(e) => Err(e),
                                    }
                                } else {
                                    let first_try = rt.block_on(session.observe_with_opts(
                                        name.clone(),
                                        title.clone(),
                                        query.clone(),
                                        since.clone(),
                                        include_screenshot,
                                        last_obs.as_ref(),
                                        &stop,
                                    ));
                                    match first_try {
                                        Ok(obs) => Ok(obs),
                                        Err(err) => {
                                            // Fallback to driver window lookup (helps WPS / multi-window apps)
                                            match rt.block_on(session.list_windows_driver(None, Some(&name), &stop)) {
                                                Ok(wins) if !wins.is_empty() => {
                                                    let picked = if let Some(ref t) = title {
                                                        wins.iter().find(|(_, _, _, wt)| wt == t || wt.contains(t.as_str()))
                                                    } else {
                                                        wins.first()
                                                    };
                                                    if let Some(&(p, wid, _, _)) = picked {
                                                        rt.block_on(session.observe_target(
                                                            super::WindowTarget { pid: p, id: wid },
                                                            query,
                                                            since,
                                                            include_screenshot,
                                                            last_obs.as_ref(),
                                                            &stop,
                                                        ))
                                                    } else {
                                                        Err(err)
                                                    }
                                                }
                                                _ => Err(err),
                                            }
                                        }
                                    }
                                };
                                match res {
                                    Ok(mut obs) => {
                                        snapshot_id += 1;
                                        obs.snapshot_id = snapshot_id;
                                        let text = super::format_observation(&obs);
                                        last_obs = Some(obs);
                                        (true, text)
                                    }
                                    Err(e) => (false, e),
                                }
                            }
                        }
                        "run_steps" => match last_obs.as_ref() {
                            None => (false, "请先 observe 目标窗口后再调用 run_steps".into()),
                            Some(obs) => match rt.block_on(session.run_steps(obs, &args, None, &stop)) {
                                Ok(batch) => {
                                    progress_recorded = true;
                                    batch.apply(&mut progress, &mut last_obs, &mut snapshot_id)
                                }
                                Err(e) => {
                                    last_obs = None;
                                    (false, e)
                                }
                            },
                        },
                        "verify_state" => match last_obs.as_ref() {
                            None => (false, "请先 observe 目标窗口后再调用 verify_state".into()),
                            Some(obs) => {
                                progress_recorded = true;
                                progress.verification_result(rt.block_on(session.verify_state(obs, &args, &stop)))
                            }
                        },
                        "run_script" => {
                            let active_app = last_obs
                                .as_ref()
                                .map(|o| o.app_name.clone())
                                .unwrap_or_else(|| allowed_apps.first().cloned().unwrap_or_default());
                            let active_pid = last_obs.as_ref().map(|o| o.target.pid).filter(|&p| p > 0);
                            let primary = allowed_apps.first().map(String::as_str).unwrap_or("");
                            let res = rt.block_on(session.run_script(
                                primary,
                                Some(active_app.as_str()),
                                active_pid,
                                &args,
                                None,
                                &stop,
                            ));
                            if let Some(obs) = last_obs.as_mut() {
                                obs.invalidate_snapshot();
                            }
                            match res {
                                Ok((ok, text)) => (ok, text),
                                Err(e) => (false, e),
                            }
                        }
                        "menu_select" => match last_obs.as_ref() {
                            None => (false, "请先 observe 目标窗口后再调用 menu_select".into()),
                            Some(obs) => {
                                let path: Vec<String> = args["path"]
                                    .as_array()
                                    .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect())
                                    .unwrap_or_default();
                                match rt.block_on(session.invoke_menu(obs.target, &path, &stop)) {
                                    Ok(t) => (true, t),
                                    Err(e) => (false, e),
                                }
                            }
                        },
                        "read_text" => match last_obs.as_ref() {
                            None => (false, "请先 observe 目标窗口".into()),
                            Some(obs) => match rt.block_on(session.read_text(obs, &stop)) {
                                Ok((mut fresh, text)) => {
                                    snapshot_id += 1;
                                    fresh.snapshot_id = snapshot_id;
                                    let controls = super::format_observation(&fresh);
                                    last_obs = Some(fresh);
                                    (true, format!("窗口文字\n{text}\n最新快照\n{controls}"))
                                }
                                Err(e) => (false, e),
                            },
                        },
                        "browser_open_url" => match cdp_session.as_mut() {
                            None => (false, "CDP 浏览器通道未启用".into()),
                            Some(cdp) => {
                                let url = args["url"].as_str().unwrap_or("").trim().to_string();
                                if url.is_empty() {
                                    (false, "url 为空".into())
                                } else {
                                    let read = args["read"].as_bool().unwrap_or(true);
                                    match cdp.open_url(&url, &stop) {
                                        Ok(msg) => {
                                            if read {
                                                match cdp.read_text(14000) {
                                                    Ok(text) => (true, format!("{msg}\n页面文本：\n{text}")),
                                                    Err(e) => (true, format!("{msg}\n读取文本失败：{e}")),
                                                }
                                            } else {
                                                (true, msg)
                                            }
                                        }
                                        Err(e) => (false, e),
                                    }
                                }
                            }
                        },
                        "browser_observe" => match cdp_session.as_mut() {
                            None => (false, "CDP 浏览器通道未启用".into()),
                            Some(cdp) => {
                                let query = args["query"].as_str().map(String::from);
                                cdp_snapshot_id += 1;
                                match cdp.observe(cdp_snapshot_id, query.as_deref()) {
                                    Ok(obs) => {
                                        let mut lines = vec![
                                            format!("url: {}", obs.url),
                                            format!("title: {}", obs.title),
                                            format!("snapshot_id: {}", obs.snapshot_id),
                                        ];
                                        for el in &obs.elements {
                                            lines.push(format!(
                                                "#{} [{}] \"{}\" value=\"{}\"",
                                                el.id, el.role, el.label, el.value
                                            ));
                                        }
                                        (true, lines.join("\n"))
                                    }
                                    Err(e) => (false, e),
                                }
                            }
                        },
                        "browser_click" => match cdp_session.as_mut() {
                            None => (false, "CDP 浏览器通道未启用".into()),
                            Some(cdp) => {
                                if cdp_snapshot_id == 0 {
                                    (false, "请先调用 browser_observe 获取快照".into())
                                } else {
                                    let ref_id = args["ref_id"].as_u64().unwrap_or(0) as usize;
                                    match cdp.ax_press(cdp_snapshot_id, ref_id) {
                                        Ok(t) => (true, t),
                                        Err(e) => (false, e),
                                    }
                                }
                            }
                        },
                        "browser_set_value" => match cdp_session.as_mut() {
                            None => (false, "CDP 浏览器通道未启用".into()),
                            Some(cdp) => {
                                if cdp_snapshot_id == 0 {
                                    (false, "请先调用 browser_observe 获取快照".into())
                                } else {
                                    let ref_id = args["ref_id"].as_u64().unwrap_or(0) as usize;
                                    let value = args["value"].as_str().unwrap_or("");
                                    match cdp.ax_set_value(cdp_snapshot_id, ref_id, value) {
                                        Ok(t) => (true, t),
                                        Err(e) => (false, e),
                                    }
                                }
                            }
                        },
                        "browser_run_steps" => match cdp_session.as_mut() {
                            None => (false, "CDP 浏览器通道未启用".into()),
                            Some(cdp) => {
                                let steps = args["steps"].as_array().cloned().unwrap_or_default();
                                match cdp.run_steps(&mut cdp_snapshot_id, &steps, &stop) {
                                    Ok((step_ok, msg, _obs)) => {
                                        if step_ok {
                                            let _ = progress.record("browser_observe", true, &msg);
                                        }
                                        (step_ok, msg)
                                    }
                                    Err(e) => (false, e),
                                }
                            }
                        },
                        "browser_read_text" => match cdp_session.as_mut() {
                            None => (false, "CDP 浏览器通道未启用".into()),
                            Some(cdp) => match cdp.read_text(16000) {
                                Ok(t) => (true, t),
                                Err(e) => (false, e),
                            },
                        },
                        "wait" => {
                            let ms = args["ms"].as_u64().unwrap_or(500).clamp(100, 5000);
                            pause(ms);
                            (true, format!("已等待 {ms} ms"))
                        }
                        "note" => {
                            let text = args["text"].as_str().unwrap_or("").trim();
                            if text.is_empty() { (false, "note 为空".into()) } else { (true, format!("已记下：{text}")) }
                        }
                        other => match actions::snapshot(last_obs.as_ref(), &args) {
                            Ok(obs) => rt.block_on(actions::run(&session, None, &stop, other, &args, obs)),
                            Err(e) => e.tool_output(),
                        },
                    };

                    if !ok && !is_finish {
                        failures += 1;
                    }
                    let mut out = out;
                    let mut nudge_opt: Option<&'static str> = None;
                    interrupted = !ok;
                    if !progress_recorded && !is_finish {
                        nudge_opt = progress.record(&c.name, ok, &out);
                    }
                    // Mirror production CDP post-action lightweight text observe (DOM already
                    // settled by wait_settled). Desktop Cua Driver uses native run_steps instead.
                    if c.name.starts_with("browser_") && super::should_auto_observe(&calls, call_idx, ok) {
                        if let Some(cdp) = cdp_session.as_mut() {
                            cdp_snapshot_id += 1;
                            if let Ok(obs) = cdp.observe_text(cdp_snapshot_id, None) {
                                let mut obs_text = super::format_cdp_observation(&obs);
                                if !obs.text_digest.is_empty() {
                                    let excerpt: String = obs.text_digest.chars().take(600).collect();
                                    obs_text.push_str("\n页面文本摘要：");
                                    obs_text.push_str(&excerpt);
                                }
                                let _ = progress.record("browser_observe", true, &obs_text);
                                out.push_str("\n\n[自动观察]\n");
                                out.push_str(&obs_text);
                            }
                        }
                    }

                    let cur_front = front_app();
                    let cur_mouse = mouse();
                    let front_changed = cur_front != last_front;
                    let mouse_changed = (cur_mouse.x - last_mouse.x).abs() > 1.0
                        || (cur_mouse.y - last_mouse.y).abs() > 1.0;
                    if front_changed {
                        focus_changes += 1;
                        last_front = cur_front.clone();
                    }
                    if mouse_changed {
                        pointer_changes += 1;
                        last_mouse = cur_mouse;
                    }
                    let still_initial = cur_front == initial_front;
                    let target_in_front = app_allowed(&cur_front);
                    let fail_summary = if ok {
                        String::new()
                    } else {
                        out.replace([',', '\n', '\r'], " ").chars().take(60).collect()
                    };
                    if !is_finish {
                        csv_rows.push(format!(
                            "{task_id},{step_count},{round},{},{},{},{},{},{},{},{},{:.1},{fail_summary}",
                            c.name,
                            app_label.replace(',', " "),
                            mode_str,
                            ok,
                            front_changed,
                            mouse_changed,
                            still_initial,
                            target_in_front,
                            started.elapsed().as_secs_f64()
                        ));
                    }

                    println!(
                        "  [T{:02} r{:02}] {} ok={} -> {}",
                        task_id,
                        round,
                        c.name,
                        ok,
                        out.replace('\n', " ").chars().take(160).collect::<String>()
                    );
                    msgs.push(json!({"role": "tool", "tool_call_id": c.id, "content": out}));
                    if let Some(hint) = nudge_opt {
                        msgs.push(json!({"role": "user", "content": hint}));
                    }
                    if done {
                        break;
                    }
                }
                if done {
                    break;
                }
            }
        }
    }

    drop(cdp_session);
    if cdp_url.is_some() {
        let _ = std::fs::remove_dir_all(&cdp_profile_dir);
    }

    let report = json!({
        "task_id": task_id,
        "rounds": rounds,
        "steps": step_count,
        "failures": failures,
        "actions": action_count,
        "fg_requests": fg_requests,
        "focus_changes": focus_changes,
        "pointer_changes": pointer_changes,
        "finished_cleanly": finished_cleanly,
        "elapsed_s": (started.elapsed().as_secs_f64() * 10.0).round() / 10.0,
        "summary": summary,
    });
    std::fs::write(out_json, serde_json::to_string_pretty(&report).unwrap()).map_err(|e| e.to_string())?;
    std::fs::write(out_csv, csv_rows.join("\n") + if csv_rows.is_empty() { "" } else { "\n" })
        .map_err(|e| e.to_string())?;
    println!("DONE T{task_id:02}: {}", report);
    Ok(())
}
