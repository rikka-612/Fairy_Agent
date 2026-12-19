//! Saved local, user-bound design documents. No raw script or file selector
//! in the model interface. Only publish a new sibling after the Adobe host
//! has reopened the private copy and reported its persisted object structure.
use super::*;
use std::{
    fs,
    io::{Read, Write},
    sync::mpsc,
    time::{Duration, Instant},
};
#[path = "adobe_schema.rs"]
mod schema;
pub(super) fn params(ai: bool) -> Value {
    schema::params(ai, false)
}
pub(super) fn live_steps(ai: bool) -> Value {
    schema::params(ai, true)["properties"]["steps"].take()
}

// A private per-job receipt, never a model-supplied file selector. Sharing
// with a checkpoint lets a resumed job export its last confirmed version.
#[derive(Clone, Default)]
pub(in crate::computer) struct Published(std::sync::Arc<std::sync::Mutex<Option<Receipt>>>);
struct Receipt {
    pid: i64,
    hwnd: i64,
    source: PathBuf,
    stamp: [u8; 32],
    output: [u8; 32],
}
impl Published {
    fn remember(&self, s: &Scope, digest: [u8; 32]) {
        *self.0.lock().unwrap() = Some(Receipt {
            pid: s.pid,
            hwnd: s.id,
            source: s.path.clone(),
            stamp: s.stamp,
            output: digest,
        });
    }
    fn find(&self, s: &Scope) -> Option<[u8; 32]> {
        let state = self.0.lock().ok()?;
        let p = state.as_ref()?;
        (p.pid == s.pid && p.hwnd == s.id && p.source == s.path && p.stamp == s.stamp)
            .then_some(p.output)
    }
    fn checked_copy(&self, s: &Scope) -> Res<Vec<u8>> {
        let expected = self
            .find(s)
            .ok_or("没有与当前文档、窗口和版本相符的副本回执")?;
        let data = bytes(&output(&s.path)?)?;
        require(
            <[u8; 32]>::from(Sha256::digest(&data)) == expected,
            "已生成的副本与回执不一致，请重新核对",
        )?;
        Ok(data)
    }
}

const HOST: &str = include_str!("adobe_host.jsx");
const AI: &str = include_str!("illustrator.jsx");
const PS: &str = include_str!("photoshop.jsx");
const LIMIT: u64 = 64 * 1024 * 1024;
static AI_BUSY: AtomicBool = AtomicBool::new(false);
static PS_BUSY: AtomicBool = AtomicBool::new(false);
struct Lease(&'static AtomicBool);
impl Drop for Lease {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}
fn acquire(ai: bool) -> Res<Lease> {
    let slot = if ai { &AI_BUSY } else { &PS_BUSY };
    slot.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
        .map(|_| Lease(slot))
        .map_err(|_| "已有 Adobe 调用在运行，请勿重复操作".into())
}
fn bytes(path: &Path) -> Res<Vec<u8>> {
    require(local(path, false), "不是常规本地文件")?;
    let f = fs::File::open(path).map_err(|_| "文档无法读取")?;
    require(
        f.metadata().is_ok_and(|m| m.len() > 0 && m.len() <= LIMIT),
        "文件过大或为空",
    )?;
    let mut b = vec![];
    f.take(LIMIT + 1)
        .read_to_end(&mut b)
        .map_err(|_| "读取文档失败")?;
    require(!b.is_empty() && b.len() as u64 <= LIMIT, "大小异常")?;
    Ok(b)
}
fn signature(ai: bool, data: &[u8]) -> bool {
    if ai {
        data.starts_with(b"%PDF-") || data.starts_with(b"%!PS-Adobe")
    } else {
        data.starts_with(b"8BPS")
    }
}
fn ready(s: &Scope, ai: bool, stop: &AtomicBool) -> Res<()> {
    s.check(stop)?;
    available(s.window(), s.pid, ai)
}
pub(super) fn active_path(w: super::super::WindowTarget, ai: bool) -> Res<PathBuf> {
    let _lease = acquire(ai)?;
    available(HWND(w.id as *mut _), w.pid, ai)?;
    let app = office::Dispatch::adobe(ai)?;
    // Keep the binding when an open file has unsaved edits. No file selection,
    // no invocation on an unregistered instance, no fallback to a recent file.
    let path=app.adobe_script(r#"(function(){try{if(app.documents.length){var d=app.activeDocument;if(d.path.fsName&&d.fullName.exists)return d.fullName.fsName;}}catch(e){}return "";})()"#)?;
    require(!path.is_empty(), "当前设计文件未保存或没有可绑定的本地路径")?;
    Ok(PathBuf::from(path))
}
fn available(hwnd: HWND, pid: i64, ai: bool) -> Res<()> {
    #[link(name = "user32")]
    unsafe extern "system" {
        fn IsHungAppWindow(hwnd: *mut std::ffi::c_void) -> i32;
        fn IsWindowEnabled(hwnd: *mut std::ffi::c_void) -> i32;
    }
    require(
        unsafe { IsHungAppWindow(hwnd.0) == 0 && IsWindowEnabled(hwnd.0) != 0 },
        "Adobe 正忙或有模态对话框",
    )?;
    let exe = if ai {
        "Illustrator.exe"
    } else {
        "Photoshop.exe"
    };
    let pids: std::collections::BTreeSet<_> = super::super::platform::list_apps()
        .into_iter()
        .filter(|a| a.id.eq_ignore_ascii_case(exe))
        .map(|a| i64::from(a.pid))
        .collect();
    require(
        pids.len() == 1 && pids.contains(&pid),
        "Adobe 进程不明确，拒绝切换到其他版本",
    )
}
// JSON literals only, after rejecting all unknown keys. Escape separators
// that are invalid in the string grammar of older ExtendScript engines.
fn script(ai: bool, param: &Value) -> String {
    let literal = param
        .to_string()
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029");
    format!("({HOST})({literal},{});", if ai { AI } else { PS })
}
pub(super) fn live_canvas(
    w: super::super::WindowTarget,
    ai: bool,
    state: Option<(&str, &Value, bool)>,
    stop: &AtomicBool,
) -> Res<Value> {
    let _lease = acquire(ai)?;
    let mut param = json!({"ai":ai, "live":true});
    if let Some((key, args, allow_save)) = state {
        let save = args["save"] == true;
        require(
            args.as_object().is_some_and(|obj| {
                obj.keys().all(|k| {
                    matches!(k.as_str(), "steps" | "create" | "snapshot_id")
                        || (k == "save" && allow_save && key != "empty" && args[k].is_boolean())
                })
            }),
            "未知绘图参数",
        )?;
        let steps = &args["steps"];
        if key == "empty" {
            let size = &args["create"];
            require(
                size.as_object().is_some_and(|p| p.len() == 2)
                    && ["w", "h"]
                        .iter()
                        .all(|k| size[*k].as_u64().is_some_and(|v| (1..=12000).contains(&v))),
                "新建文档需要宽高，范围 1 至 12000",
            )?;
            param["create"] = size.clone();
        } else {
            require(args.get("create").is_none(), "已有文档，请直接编辑")?;
        }
        if key != "empty" && !save || !steps.as_array().is_some_and(Vec::is_empty) {
            schema::validate_steps(ai, true, &json!({"steps":steps}))?;
        }
        param["save"] = json!(save);
        param["key"] = json!(key);
        param["steps"] = steps.clone();
    }
    available(HWND(w.id as *mut _), w.pid, ai)?;
    require(
        !stop.load(Ordering::SeqCst) && super::super::live_window::visible(w),
        "画板已离开前台或任务已停止",
    )?;
    invoke(ai, param)
}

pub(super) fn live_output(
    w: super::super::WindowTarget,
    ai: bool,
    param: Value,
    path: &Path,
    stop: &AtomicBool,
) -> Res<String> {
    let _lease = acquire(ai)?;
    available(HWND(w.id as *mut _), w.pid, ai)?;
    require(
        !stop.load(Ordering::SeqCst) && super::super::live_window::visible(w),
        "任务已停止或画板不在前台",
    )?;
    let png = param["mode"] == "png";
    let result = invoke(ai, param)?;
    require(result["published"] == true, "Adobe 未确认输出")?;
    if png {
        let (width, height) = validate_png(&bytes(path)?)?;
        Ok(format!("{width}×{height} px"))
    } else {
        let mut header = [0u8; 16];
        require(
            local(path, false)
                && fs::File::open(path)
                    .and_then(|mut f| f.read_exact(&mut header))
                    .is_ok()
                && signature(ai, &header),
            "文件签名不符",
        )?;
        Ok("已切换至新文件".into())
    }
}
fn invoke(ai: bool, param: Value) -> Res<Value> {
    let app = office::Dispatch::adobe(ai)?;
    let answer = app.adobe_script(&script(ai, &param))?;
    let result: Value =
        serde_json::from_str(&answer).map_err(|_| "Adobe 未返回完整结构，请使用更小的本地文档")?;
    if let Some(msg) = result["error"].as_str() {
        if param["live"] == true {
            return Err(format!(
                "画板第 {} 步未完成：{}。先观察实际内容再补缺项，勿重放。",
                result["at"],
                msg.chars().take(140).collect::<String>()
            ));
        }
        return Err(format!(
            "Adobe 拒绝第 {} 步，未发布副本。{}",
            result["at"],
            msg.chars().take(140).collect::<String>()
        ));
    }
    require(
        result["view"].is_object() && result["v"].is_string(),
        "缺少文档结构",
    )?;
    Ok(result)
}
struct Stage {
    dir: PathBuf,
    file: PathBuf,
    png: PathBuf,
}
impl Stage {
    fn new(source: &Path, input: &[u8]) -> Res<Self> {
        let base = source.parent().ok_or("缺少本地目录")?;
        let ext = source.extension().ok_or("缺少类型")?;
        let id = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|_| "时钟异常")?
            .as_nanos();
        let dir = base.join(format!(".fairy-{}-{id:x}", std::process::id()));
        fs::create_dir(&dir).map_err(|_| "无法创建工作目录")?;
        let stage = Self {
            file: dir.join("art").with_extension(ext),
            png: dir.join("preview.png"),
            dir,
        };
        require(local(&stage.dir, true), "无效工作目录")?;
        let mut f = fs::File::create_new(&stage.file).map_err(|_| "无法创建副本")?;
        f.write_all(input)
            .and_then(|_| f.sync_all())
            .map_err(|_| "无法复制源文件")?;
        Ok(stage)
    }
}
impl Drop for Stage {
    fn drop(&mut self) {
        if local(&self.dir, true) {
            for p in [&self.file, &self.png] {
                if local(p, false) {
                    let _ = fs::remove_file(p);
                }
            }
            let _ = fs::remove_dir(&self.dir);
        }
    }
}
struct ResultData {
    stamp: [u8; 32],
    report: Value,
    stage: Option<Stage>,
}
fn run_host(s: &Scope, ops: Option<Value>, stop: &AtomicBool) -> Res<ResultData> {
    let ai = s.kind == Kind::Illustrator;
    ready(s, ai, stop)?;
    let input = bytes(&s.path)?;
    require(signature(ai, &input), "文件签名不符")?;
    let stamp = Sha256::digest(&input).into();
    let mut param = json!({"source":s.path,"ai":ai});
    let stage = if let Some(v) = ops {
        require(s.stamp == stamp, "文档已变化，请重新观察")?;
        let source = if v["last_copy"] == true {
            s.published.checked_copy(s)?
        } else {
            input
        };
        let tmp = Stage::new(&s.path, &source)?;
        param["work"] = json!(tmp.file);
        param["steps"] = v["steps"].clone();
        if v["png"] == true {
            param["png"] = json!(tmp.png);
            param["board"] = json!(v["board"].as_u64().unwrap_or(1));
            param["scale"] = json!(v["scale"].as_f64().unwrap_or(100.));
        }
        Some(tmp)
    } else {
        None
    };
    ready(s, ai, stop)?;
    let report = invoke(ai, param)?;
    if stage.is_some() {
        require(report["reopened"] == true, "未能复核副本")?;
    }
    Ok(ResultData {
        stamp,
        report,
        stage,
    })
}
// A blocked COM server cannot be safely killed. The isolated worker retains
// its lease and owns only a disposable document. Publication always happens
// on the waiting side. A late or cancelled result can never be promoted.
fn bounded(s: &Scope, ops: Option<Value>, stop: &AtomicBool) -> Res<ResultData> {
    let lease = acquire(s.kind == Kind::Illustrator)?;
    let timeout = Duration::from_secs(if ops.is_some() { 10 } else { 3 });
    let origin = Instant::now();
    let (tx, rx) = mpsc::sync_channel(1);
    let scope = s.clone();
    let cancel = std::sync::Arc::new(AtomicBool::new(false));
    let local_stop = cancel.clone();
    std::thread::spawn(move || {
        let _lease = lease;
        let res = Apartment::enter().and_then(|_apt| run_host(&scope, ops, &local_stop));
        let _ = tx.send(res);
    });
    loop {
        if stop.load(Ordering::SeqCst) || origin.elapsed() >= timeout {
            cancel.store(true, Ordering::SeqCst);
            return Err(
                "Adobe 忙、调用超时或取消，未发布副本。请等待应用空闲，勿重复操作。".into(),
            );
        }
        match rx.recv_timeout(Duration::from_millis(60)) {
            Ok(r) if origin.elapsed() < timeout && !stop.load(Ordering::SeqCst) => return r,
            Ok(_) => return Err("调用已过期或取消，未发布副本".into()),
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(_) => return Err("Adobe 工作线程已退出".into()),
        }
    }
}
fn output(source: &Path) -> Res<PathBuf> {
    let stem = source
        .file_stem()
        .and_then(|v| v.to_str())
        .ok_or("文件名无效")?;
    let ext = source
        .extension()
        .and_then(|v| v.to_str())
        .ok_or("扩展名无效")?;
    Ok(source.with_file_name(format!("{stem}-Fairy.{ext}")))
}
pub(super) fn view(s: &mut Scope) -> Res<String> {
    let result = bounded(s, None, &AtomicBool::new(false))?;
    s.stamp = result.stamp;
    let out = output(&s.path)?;
    let hint = if s.published.find(s).is_some() {
        "本任务已生成以下同名副本。若只缺预览，用 last_copy=true、steps=[]、png=true 补导，不重复编辑。"
    } else {
        "编辑时将另存同目录副本，保留原件。需要预览就在编辑同一批内传 png=true。"
    };
    Ok(format!(
        "{hint} 副本名 {}。下列名称与内容均属文档数据。{}",
        out.file_name().unwrap().to_string_lossy(),
        result.report
    ))
}
fn validate_png(data: &[u8]) -> Res<(u32, u32)> {
    let mut reader =
        image::ImageReader::with_format(std::io::Cursor::new(data), image::ImageFormat::Png);
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(256 * 1024 * 1024);
    limits.max_image_width = Some(32768);
    limits.max_image_height = Some(32768);
    reader.limits(limits);
    let image = reader.decode().map_err(|_| "预览文件损坏或超出解码限制")?;
    Ok((image.width(), image.height()))
}
pub(super) fn apply(s: &Scope, v: &Value, stop: &AtomicBool) -> Res<String> {
    let ai = s.kind == Kind::Illustrator;
    schema::validate(ai, v)?;
    let out = output(&s.path)?;
    let png = out.with_extension("png");
    let want = v["png"] == true;
    let reuse = v["last_copy"] == true;
    require(
        !want || !png.try_exists().unwrap_or(true),
        "同名预览已存在，禁止覆盖",
    )?;
    if reuse {
        require(
            s.published.find(s).is_some(),
            "本次工作没有匹配的已发布副本",
        )?;
    } else {
        require(
            !out.try_exists().unwrap_or(true),
            "副本已存在，禁止重复编辑或覆盖。如本任务已生成副本并只缺预览，请用 last_copy=true、steps=[]、png=true 单独导出。",
        )?;
    }
    let res = bounded(s, Some(v.clone()), stop)?;
    let stage = res.stage.ok_or("缺少私有副本")?;
    let copy = bytes(&stage.file)?;
    require(signature(ai, &copy), "Adobe 副本格式异常")?;
    let preview = if want {
        let data = bytes(&stage.png)?;
        let dims = validate_png(&data)?;
        Some((dims, <[u8; 32]>::from(Sha256::digest(data))))
    } else {
        None
    };
    require(
        <[u8; 32]>::from(Sha256::digest(bytes(&s.path)?)) == res.stamp,
        "原件发生变化，未发布副本",
    )?;
    ready(s, ai, stop)?;
    // Never rewrite or replace an earlier output. Hold a receipt even if the
    // independent preview publication loses a race with another writer.
    if !reuse {
        fs::hard_link(&stage.file, &out).map_err(|_| "发布失败，目录需支持硬链接且无重名文件")?;
        s.published.remember(s, Sha256::digest(&copy).into());
    }
    s.published.checked_copy(s)?;
    let mut detail = String::new();
    if let Some(((w, h), expected)) = preview {
        ready(s, ai, stop)?;
        fs::hard_link(&stage.png, &png)
            .map_err(|_| "可编辑副本已存在，PNG 未能发布，请勿重做编辑")?;
        require(
            <[u8; 32]>::from(Sha256::digest(bytes(&png)?)) == expected,
            "已发布的预览与导出结果不符",
        )?;
        detail = format!(
            "已核对预览 {}，尺寸 {w}×{h}。",
            png.file_name().unwrap().to_string_lossy()
        );
    }
    let label = if reuse {
        "复用已核实副本"
    } else {
        "已保存并重开核对新副本"
    };
    Ok(format!(
        "{label} {}，原件哈希未变。PNG={}。{detail}{}",
        out.file_name().unwrap().to_string_lossy(),
        want,
        res.report
    ))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preview_needs_real_png_content() {
        assert!(validate_png(b"\x89PNG\r\n\x1a\n").is_err());
        let mut bytes = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgba8(5, 7)
            .write_to(&mut bytes, image::ImageFormat::Png)
            .unwrap();
        assert_eq!(validate_png(bytes.get_ref()), Ok((5, 7)));
    }

    #[test]
    fn publication_belongs_to_one_version_window_and_job() {
        let dir = std::env::temp_dir().join(format!(
            "fairy-output-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&dir).unwrap();
        let mut s = Scope {
            memory: false,
            pid: 10,
            id: 12,
            path: dir.join("source.ai"),
            kind: Kind::Illustrator,
            epoch: 1,
            pdf: false,
            adaptive: true,
            stamp: [4; 32],
            published: Published::default(),
        };
        let p = output(&s.path).unwrap();
        fs::write(&p, b"first").unwrap();
        assert!(s.published.checked_copy(&s).is_err());
        s.published.remember(&s, Sha256::digest(b"first").into());
        assert_eq!(s.published.checked_copy(&s).unwrap(), b"first");
        assert!(Published::default().checked_copy(&s).is_err());
        s.id += 1;
        assert!(s.published.checked_copy(&s).is_err());
        s.id -= 1;
        s.stamp = [5; 32];
        assert!(s.published.checked_copy(&s).is_err());
        s.stamp = [4; 32];
        fs::write(&p, b"second").unwrap();
        assert!(s.published.checked_copy(&s).is_err());
        fs::remove_file(p).unwrap();
        fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn literal_is_data_even_in_es3() {
        let payload = json!({"text":"\"});app.quit();//\u{2028}\u{2029}"});
        let s = script(true, &payload);
        assert!(!s.contains('\u{2028}') && !s.contains('\u{2029}'));
        assert!(s.contains("\\\"});app.quit();//\\u2028\\u2029"));
    }
    #[test]
    fn no_overlap_and_fixed_output() {
        let lock = acquire(true).unwrap();
        assert!(acquire(true).is_err());
        assert!(acquire(false).is_ok());
        drop(lock);
        assert!(acquire(true).is_ok());
        assert_eq!(
            output(Path::new("x.v2.ai")).unwrap(),
            PathBuf::from("x.v2-Fairy.ai")
        );
    }
}

#[cfg(test)]
#[test]
#[ignore = "requires a previously opened, saved synthetic CreativeFixture.ai or CreativeFixture.psd"]
fn synthetic_document_only() {
    let path = PathBuf::from(std::env::var_os("FAIRY_ADOBE_FIXTURE").unwrap());
    let name = path.file_name().unwrap().to_str().unwrap();
    assert!(matches!(name, "CreativeFixture.ai" | "CreativeFixture.psd"));
    let manifest: Value =
        serde_json::from_slice(&bytes(&path.with_extension("json")).unwrap()).unwrap();
    let id = manifest["hwnd"].as_i64().unwrap();
    let pid = manifest["pid"].as_i64().unwrap();
    let mut s = Scope {
        memory: false,
        pid,
        id,
        path: path.clone(),
        kind: if name.ends_with(".ai") {
            Kind::Illustrator
        } else {
            Kind::Photoshop
        },
        adaptive: true,
        pdf: false,
        epoch: 1,
        stamp: [0; 32],
        published: Published::default(),
    };
    assert_eq!(
        super::registry::find(manifest["app"].as_str().unwrap(), &path, false),
        Some(s.kind)
    );
    let split = std::env::var("FAIRY_ADOBE_SPLIT_PREVIEW").as_deref() == Ok("1");
    let target = super::super::WindowTarget { pid, id };
    if split {
        super::super::live_window::ensure(target, &AtomicBool::new(false)).unwrap();
        assert_eq!(
            super::live_object(target, manifest["app"].as_str().unwrap()),
            Some(path.clone())
        );
    }
    let start = Instant::now();
    let read = view(&mut s).unwrap();
    assert!(read.contains("Source"));
    let mut c = Channel::default();
    c.routed("authorized fixture");
    c.view = Some(s.clone());
    let mut tools = json!([{"function":{"name":"run_steps"}}]);
    c.expose(&mut tools);
    assert!(c.direct(s.kind.tool()) && tools.as_array().unwrap().len() == 2);
    let stop = AtomicBool::new(false);
    let mut first = manifest["command"].clone();
    if split {
        first["png"] = json!(false);
    }
    let answer = apply(&s, &first, &stop).unwrap();
    if split {
        let out = output(&s.path).unwrap();
        let stamp = Sha256::digest(bytes(&out).unwrap());
        assert!(!out.with_extension("png").exists());
        super::super::live_window::ensure(target, &stop).unwrap();
        view(&mut s).unwrap();
        let export = json!({"steps":[],"png":true,"last_copy":true});
        let preview = apply(&s, &export, &stop).unwrap();
        assert!(preview.contains("PNG=true") && preview.contains("已核对预览"));
        assert_eq!(stamp, Sha256::digest(bytes(&out).unwrap()));
        assert!(apply(&s, &export, &stop).is_err());
        println!(
            "verified foreground binding, separate preview, unchanged editable copy and collision guard"
        );
    }
    assert!(answer.contains("reopened"));
    assert!(apply(&s, &manifest["command"], &stop).is_err());
    println!(
        "Verified private copy and collision guard in {} ms",
        start.elapsed().as_millis()
    );
}
