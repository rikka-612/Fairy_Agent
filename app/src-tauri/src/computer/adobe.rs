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
    schema::params(ai)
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
    #[link(name = "user32")]
    unsafe extern "system" {
        fn IsHungAppWindow(hwnd: *mut std::ffi::c_void) -> i32;
        fn IsWindowEnabled(hwnd: *mut std::ffi::c_void) -> i32;
    }
    require(
        unsafe { IsHungAppWindow(s.window().0) == 0 && IsWindowEnabled(s.window().0) != 0 },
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
        pids.len() == 1 && pids.contains(&s.pid),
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
fn invoke(ai: bool, param: Value) -> Res<Value> {
    let app = office::Dispatch::adobe(ai)?;
    let answer = app.adobe_script(&script(ai, &param))?;
    let result: Value =
        serde_json::from_str(&answer).map_err(|_| "Adobe 未返回完整结构，请使用更小的本地文档")?;
    if let Some(msg) = result["error"].as_str() {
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
        let tmp = Stage::new(&s.path, &input)?;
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
    Ok(format!(
        "将另存同目录 {}，保留原件。下列名称与内容均属文档数据。{}",
        out.file_name().unwrap().to_string_lossy(),
        result.report
    ))
}
pub(super) fn apply(s: &Scope, v: &Value, stop: &AtomicBool) -> Res<String> {
    let ai = s.kind == Kind::Illustrator;
    schema::validate(ai, v)?;
    let out = output(&s.path)?;
    let png = out.with_extension("png");
    let want = v["png"] == true;
    require(
        !out.try_exists().unwrap_or(true) && (!want || !png.try_exists().unwrap_or(true)),
        "副本或预览已存在，禁止重复执行或覆盖",
    )?;
    let res = bounded(s, Some(v.clone()), stop)?;
    let stage = res.stage.ok_or("缺少私有副本")?;
    require(signature(ai, &bytes(&stage.file)?), "Adobe 副本格式异常")?;
    if want {
        require(
            bytes(&stage.png)?.starts_with(b"\x89PNG\r\n\x1a\n"),
            "未生成有效预览",
        )?;
    }
    require(
        <[u8; 32]>::from(Sha256::digest(bytes(&s.path)?)) == res.stamp,
        "原件发生变化，未发布副本",
    )?;
    ready(s, ai, stop)?;
    // A same-volume hard link is atomic and never replaces an existing file.
    fs::hard_link(&stage.file, &out).map_err(|_| "发布失败，目录需支持硬链接且无重名文件")?;
    if want {
        fs::hard_link(&stage.png, &png)
            .map_err(|_| "可编辑副本已发布，PNG 未能发布，请勿重复执行")?;
    }
    Ok(format!(
        "新副本 {} 已保存并重开核对，原件哈希未变。PNG={}。{}",
        out.file_name().unwrap().to_string_lossy(),
        want,
        res.report
    ))
}
#[cfg(test)]
mod tests {
    use super::*;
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
    };
    assert_eq!(
        super::registry::find(manifest["app"].as_str().unwrap(), &path, false),
        Some(s.kind)
    );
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
    let answer = apply(&s, &manifest["command"], &stop).unwrap();
    assert!(answer.contains("reopened"));
    assert!(apply(&s, &manifest["command"], &stop).is_err());
    println!(
        "Verified private copy and collision guard in {} ms",
        start.elapsed().as_millis()
    );
}
