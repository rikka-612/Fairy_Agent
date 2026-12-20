//! The clipboard: a short history of what the user copied (memory only; images are
//! kept as files in the app's cache until they fall out of it), writing text or an
//! image to it, and pasting back into the window the user summoned Fairy from.
//!
//! Content a password manager marks as concealed / not for clipboard history is skipped.

use crate::App;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager};

const KEEP: usize = 20;
const KEEP_IMAGES: usize = 5;
const MAX_TEXT: usize = 20_000;

#[derive(Clone)]
pub enum Item {
    Text(String),
    Files(Vec<String>),
    Image { path: PathBuf, w: u32, h: u32 },
}

struct Entry {
    at_ms: u64,
    item: Item,
}

static HISTORY: Mutex<VecDeque<Entry>> = Mutex::new(VecDeque::new());
static QUIET_UNTIL: Mutex<Option<Instant>> = Mutex::new(None);

/// Changes in the next `d` are Fairy's own (copying a selection, pasting back): not
/// the user's copies.
pub fn quiet_for(d: Duration) {
    *QUIET_UNTIL.lock().unwrap() = Some(Instant::now() + d);
}

fn quiet() -> bool {
    QUIET_UNTIL.lock().unwrap().is_some_and(|t| Instant::now() < t)
}

fn images_dir(app: &AppHandle) -> PathBuf {
    app.path().app_cache_dir().unwrap_or_else(|_| std::env::temp_dir()).join("clip-images")
}

/// Watch the clipboard for the user's copies.
pub fn start(app: &AppHandle) {
    let dir = images_dir(app);
    let _ = std::fs::remove_dir_all(&dir);
    std::thread::spawn(move || {
        let mut last = platform::change_count();
        loop {
            std::thread::sleep(Duration::from_millis(700));
            let now = platform::change_count();
            if now == last {
                continue;
            }
            last = now;
            if quiet() || platform::concealed() {
                continue;
            }
            if let Some(item) = read_item(&dir) {
                remember(item);
            }
        }
    });
}

fn read_item(dir: &std::path::Path) -> Option<Item> {
    let files = platform::read_files();
    if !files.is_empty() {
        return Some(Item::Files(files));
    }
    if let Some(text) = platform::read_text().filter(|t| !t.trim().is_empty()) {
        let text = if text.chars().count() > MAX_TEXT { text.chars().take(MAX_TEXT).collect() } else { text };
        return Some(Item::Text(text));
    }
    let img = platform::read_image()?;
    std::fs::create_dir_all(dir).ok()?;
    let path = dir.join(format!("剪贴板图片-{}.png", chrono::Local::now().format("%H%M%S")));
    img.save(&path).ok()?;
    Some(Item::Image { w: img.width(), h: img.height(), path })
}

fn same(a: &Item, b: &Item) -> bool {
    match (a, b) {
        (Item::Text(x), Item::Text(y)) => x == y,
        (Item::Files(x), Item::Files(y)) => x == y,
        _ => false,
    }
}

fn remember(item: Item) {
    let mut h = HISTORY.lock().unwrap();
    if h.front().is_some_and(|e| same(&e.item, &item)) {
        return;
    }
    h.retain(|e| !same(&e.item, &item));
    h.push_front(Entry { at_ms: crate::tasks::now_ms(), item });
    while h.len() > KEEP {
        if let Some(Entry { item: Item::Image { path, .. }, .. }) = h.pop_back() {
            let _ = std::fs::remove_file(path);
        }
    }
    let mut images = 0;
    h.retain(|e| match &e.item {
        Item::Image { path, .. } => {
            images += 1;
            if images > KEEP_IMAGES {
                let _ = std::fs::remove_file(path);
                false
            } else {
                true
            }
        }
        _ => true,
    });
}

pub fn history(limit: usize, full: bool) -> String {
    // What is on the clipboard right now counts even if the watcher has not seen it yet.
    let h = HISTORY.lock().unwrap();
    if h.is_empty() {
        return "剪贴板历史是空的（只记 Fairy 启动后复制的内容）。".into();
    }
    let now = crate::tasks::now_ms();
    let mut out = String::from("最近复制的内容（1 是最新的）：\n");
    for (i, e) in h.iter().take(limit).enumerate() {
        let ago = (now.saturating_sub(e.at_ms) / 1000) as i64;
        let ago = if ago < 60 { format!("{ago} 秒前") } else if ago < 3600 { format!("{} 分钟前", ago / 60) } else { format!("{} 小时前", ago / 3600) };
        let body = match &e.item {
            Item::Text(t) => {
                let n = t.chars().count();
                let cap = if full || i == 0 { 4000 } else { 300 };
                if n > cap { format!("文字（{n} 字，节选）：{}…", t.chars().take(cap).collect::<String>()) } else { format!("文字：{t}") }
            }
            Item::Files(f) => format!("文件：{}", f.join("、")),
            Item::Image { path, w, h } => format!("图片 {w}×{h}，已存为 {}", path.display()),
        };
        out += &format!("{}. {ago}｜{body}\n", i + 1);
    }
    out
}

pub fn write_text(text: &str) -> Result<(), String> {
    quiet_for(Duration::from_millis(1500));
    platform::write_text(text)
}

pub fn write_image(img: &image::DynamicImage) -> Result<(), String> {
    quiet_for(Duration::from_millis(1500));
    platform::write_image(img)
}

/// The window the user summoned Fairy from, if it is someone else's.
fn summoned_from(app: &AppHandle) -> Option<crate::context::PrevFocus> {
    let st = app.state::<App>();
    let prev = st.inner.lock().unwrap().prev_focus;
    #[cfg(target_os = "macos")]
    let own = prev.0 as u32 == std::process::id();
    #[cfg(not(target_os = "macos"))]
    let own = false;
    (prev.0 != 0 && !own).then_some(prev)
}

/// Put `text` where the user was working: hide the panel, give that window focus back,
/// paste, and put the clipboard back as it was.
pub async fn paste_back(app: &AppHandle, text: &str) -> Result<String, String> {
    if text.is_empty() {
        return Err("没有要粘贴的内容。".into());
    }
    let prev = summoned_from(app).ok_or("不知道该粘贴到哪个窗口：用户是从应用窗口里叫出 Fairy 时才能写回。")?;
    let app_name = app.state::<App>().inner.lock().unwrap().snapshot.app.clone();
    crate::hide_for_paste(app);
    // The panel folds away in ~400 ms; focus goes back with it on Windows.
    let deadline = Instant::now() + Duration::from_millis(2500);
    loop {
        tokio::time::sleep(Duration::from_millis(120)).await;
        let panel_gone = !crate::panel_visible(app);
        if panel_gone && crate::context::front().0 == prev.0 {
            break;
        }
        if Instant::now() > deadline {
            if panel_gone {
                crate::context::restore_focus(prev);
                tokio::time::sleep(Duration::from_millis(200)).await;
                if crate::context::front().0 == prev.0 {
                    break;
                }
            }
            return Err("原来的窗口没能回到前台，没有粘贴。".into());
        }
    }
    tokio::time::sleep(Duration::from_millis(150)).await;
    let text = text.to_owned();
    let done = tokio::task::spawn_blocking(move || -> Result<(), String> {
        quiet_for(Duration::from_secs(3));
        let saved = platform::save();
        platform::write_text(&text)?;
        std::thread::sleep(Duration::from_millis(60));
        platform::paste()?;
        // Let the app read the clipboard before it is put back.
        std::thread::sleep(Duration::from_millis(450));
        if let Some(saved) = saved {
            platform::restore(&saved);
        }
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())?;
    done?;
    Ok(format!("已粘贴到「{}」{}", if app_name.is_empty() { "原窗口" } else { &app_name }, "（原来的剪贴板内容已恢复）"))
}

#[cfg(target_os = "macos")]
#[allow(clashing_extern_declarations)]
mod platform {
    use crate::context::macos::{file_url_to_path, ns_string};
    use objc2::msg_send;
    use objc2::runtime::{AnyClass, AnyObject};
    use std::ffi::c_void;

    pub type Saved = Vec<(String, Vec<u8>)>;

    fn pb() -> *mut AnyObject {
        let Some(cls) = AnyClass::get(c"NSPasteboard") else { return std::ptr::null_mut() };
        unsafe { msg_send![cls, generalPasteboard] }
    }

    unsafe fn to_string(s: *mut AnyObject) -> Option<String> {
        if s.is_null() {
            return None;
        }
        let c: *const std::ffi::c_char = unsafe { msg_send![s, UTF8String] };
        (!c.is_null()).then(|| unsafe { std::ffi::CStr::from_ptr(c) }.to_string_lossy().into_owned())
    }

    unsafe fn data_bytes(d: *mut AnyObject) -> Option<Vec<u8>> {
        if d.is_null() {
            return None;
        }
        let len: usize = unsafe { msg_send![d, length] };
        let ptr: *const u8 = unsafe { msg_send![d, bytes] };
        (!ptr.is_null() && len > 0).then(|| unsafe { std::slice::from_raw_parts(ptr, len) }.to_vec())
    }

    fn types() -> Vec<String> {
        let pb = pb();
        if pb.is_null() {
            return Vec::new();
        }
        unsafe {
            let types: *mut AnyObject = msg_send![pb, types];
            if types.is_null() {
                return Vec::new();
            }
            let n: usize = msg_send![types, count];
            (0..n).filter_map(|i| to_string(msg_send![types, objectAtIndex: i])).collect()
        }
    }

    pub fn change_count() -> isize {
        let pb = pb();
        if pb.is_null() { 0 } else { unsafe { msg_send![pb, changeCount] } }
    }

    pub fn concealed() -> bool {
        types().iter().any(|t| {
            t.starts_with("org.nspasteboard.") && (t.ends_with("ConcealedType") || t.ends_with("TransientType") || t.ends_with("AutoGeneratedType"))
                || t.starts_with("com.agilebits")
        })
    }

    pub fn read_text() -> Option<String> {
        let pb = pb();
        if pb.is_null() {
            return None;
        }
        unsafe { to_string(msg_send![pb, stringForType: ns_string("public.utf8-plain-text")]) }
    }

    pub fn read_files() -> Vec<String> {
        let pb = pb();
        if pb.is_null() {
            return Vec::new();
        }
        unsafe {
            let items: *mut AnyObject = msg_send![pb, pasteboardItems];
            if items.is_null() {
                return Vec::new();
            }
            let n: usize = msg_send![items, count];
            let kind = ns_string("public.file-url");
            (0..n)
                .filter_map(|i| {
                    let item: *mut AnyObject = msg_send![items, objectAtIndex: i];
                    if item.is_null() {
                        return None;
                    }
                    let url = to_string(msg_send![item, stringForType: kind])?;
                    file_url_to_path(&url).map(|p| p.to_string_lossy().trim_end_matches('/').to_string())
                })
                .collect()
        }
    }

    pub fn read_image() -> Option<image::DynamicImage> {
        let pb = pb();
        if pb.is_null() {
            return None;
        }
        for t in ["public.png", "public.tiff"] {
            let bytes = unsafe { data_bytes(msg_send![pb, dataForType: ns_string(t)]) };
            if let Some(img) = bytes.and_then(|b| image::load_from_memory(&b).ok()) {
                return Some(img);
            }
        }
        None
    }

    pub fn write_text(text: &str) -> Result<(), String> {
        let pb = pb();
        if pb.is_null() {
            return Err("打不开剪贴板".into());
        }
        unsafe {
            let _: isize = msg_send![pb, clearContents];
            let ok: bool = msg_send![pb, setString: ns_string(text), forType: ns_string("public.utf8-plain-text")];
            if ok { Ok(()) } else { Err("写入剪贴板失败".into()) }
        }
    }

    fn set_data(pb: *mut AnyObject, kind: &str, bytes: &[u8]) -> bool {
        let Some(cls) = AnyClass::get(c"NSData") else { return false };
        unsafe {
            let d: *mut AnyObject = msg_send![cls, dataWithBytes: bytes.as_ptr() as *const c_void, length: bytes.len()];
            !d.is_null() && msg_send![pb, setData: d, forType: ns_string(kind)]
        }
    }

    pub(super) fn read_rich(kind: &str) -> Option<String> {
        let pb = pb();
        if pb.is_null() {
            return None;
        }
        let ty = if kind == "html" {
            "public.html"
        } else {
            "public.rtf"
        };
        unsafe { data_bytes(msg_send![pb, dataForType: ns_string(ty)]) }
            .map(|b| String::from_utf8_lossy(&b).into_owned())
    }
    pub(super) fn write_rich(kind: &str, value: &str, plain: Option<&str>) -> Result<(), String> {
        let pb = pb();
        if pb.is_null() {
            return Err("打不开剪贴板".into());
        }
        let ty = if kind == "html" {
            "public.html"
        } else {
            "public.rtf"
        };
        unsafe {
            let _: isize = msg_send![pb, clearContents];
        }
        if !set_data(pb, ty, value.as_bytes())
            || plain.is_some_and(|s| !set_data(pb, "public.utf8-plain-text", s.as_bytes()))
        {
            return Err("写入富文本失败".into());
        }
        Ok(())
    }
    pub(super) fn write_files(files: &[String]) -> Result<(), String> {
        let pb = pb();
        let array = AnyClass::get(c"NSMutableArray").ok_or("无法创建文件列表")?;
        let url = AnyClass::get(c"NSURL").ok_or("无法创建文件 URL")?;
        if pb.is_null() {
            return Err("打不开剪贴板".into());
        }
        unsafe {
            let items: *mut AnyObject = msg_send![array,arrayWithCapacity: files.len()];
            for file in files {
                let item: *mut AnyObject = msg_send![url,fileURLWithPath: ns_string(file)];
                if item.is_null() {
                    return Err("无效文件路径".into());
                }
                let _: () = msg_send![items,addObject:item];
            }
            let _: isize = msg_send![pb, clearContents];
            let ok: bool = msg_send![pb,writeObjects:items];
            if ok {
                Ok(())
            } else {
                Err("复制文件失败".into())
            }
        }
    }

    pub fn write_image(img: &image::DynamicImage) -> Result<(), String> {
        let mut png = std::io::Cursor::new(Vec::new());
        img.write_to(&mut png, image::ImageFormat::Png).map_err(|e| e.to_string())?;
        let pb = pb();
        if pb.is_null() {
            return Err("打不开剪贴板".into());
        }
        unsafe {
            let _: isize = msg_send![pb, clearContents];
        }
        if set_data(pb, "public.png", png.get_ref()) { Ok(()) } else { Err("写入剪贴板失败".into()) }
    }

    pub fn save() -> Option<Saved> {
        let pb = pb();
        if pb.is_null() {
            return None;
        }
        Some(
            types()
                .into_iter()
                .filter_map(|t| {
                    let bytes = unsafe { data_bytes(msg_send![pb, dataForType: ns_string(&t)]) }?;
                    Some((t, bytes))
                })
                .collect(),
        )
    }

    pub fn restore(saved: &Saved) {
        let pb = pb();
        if pb.is_null() {
            return;
        }
        unsafe {
            let _: isize = msg_send![pb, clearContents];
        }
        for (t, bytes) in saved {
            set_data(pb, t, bytes);
        }
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGEventCreateKeyboardEvent(source: *const c_void, virtual_key: u16, key_down: bool) -> *mut c_void;
        fn CGEventSetFlags(event: *mut c_void, flags: u64);
        fn CGEventPost(tap: u32, event: *mut c_void);
    }
    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFRelease(cf: *const c_void);
    }

    pub fn paste() -> Result<(), String> {
        const VK_V: u16 = 9;
        const FLAG_COMMAND: u64 = 0x0010_0000;
        unsafe {
            for down in [true, false] {
                let e = CGEventCreateKeyboardEvent(std::ptr::null(), VK_V, down);
                if e.is_null() {
                    return Err("发送粘贴按键失败".into());
                }
                CGEventSetFlags(e, FLAG_COMMAND);
                CGEventPost(0, e);
                CFRelease(e);
            }
        }
        Ok(())
    }
}

#[cfg(windows)]
#[allow(clashing_extern_declarations)]
mod platform {
    use std::ffi::c_void;
    use std::time::Duration;

    pub type Saved = Vec<(u32, Vec<u8>)>;

    const CF_UNICODETEXT: u32 = 13;
    const CF_DIB: u32 = 8;
    const CF_HDROP: u32 = 15;
    const GMEM_MOVEABLE: u32 = 0x0002;
    /// Formats whose handle is not a memory block (bitmaps, metafiles, palettes…).
    const NON_HGLOBAL: &[u32] = &[2, 3, 9, 14, 0x80, 0x82, 0x83, 0x8E];
    const MAX_SAVE: usize = 64 * 1024 * 1024;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct KeybdInput {
        vk: u16,
        scan: u16,
        flags: u32,
        time: u32,
        extra: usize,
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Input {
        kind: u32,
        ki: KeybdInput,
        _pad: [u8; 8],
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn SendInput(n: u32, inputs: *const Input, size: i32) -> u32;
        fn GetClipboardSequenceNumber() -> u32;
        fn OpenClipboard(hwnd: *mut c_void) -> i32;
        fn CloseClipboard() -> i32;
        fn EmptyClipboard() -> i32;
        fn EnumClipboardFormats(format: u32) -> u32;
        fn GetClipboardData(format: u32) -> *mut c_void;
        fn SetClipboardData(format: u32, mem: *mut c_void) -> *mut c_void;
        fn IsClipboardFormatAvailable(format: u32) -> i32;
        fn RegisterClipboardFormatW(name: *const u16) -> u32;
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GlobalSize(mem: *mut c_void) -> usize;
        fn GlobalLock(mem: *mut c_void) -> *mut c_void;
        fn GlobalUnlock(mem: *mut c_void) -> i32;
        fn GlobalAlloc(flags: u32, bytes: usize) -> *mut c_void;
        fn GlobalFree(mem: *mut c_void) -> *mut c_void;
    }
    #[link(name = "shell32")]
    unsafe extern "system" {
        fn DragQueryFileW(hdrop: *mut c_void, index: u32, buf: *mut u16, len: u32) -> u32;
    }

    fn register(name: &str) -> u32 {
        let w: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe { RegisterClipboardFormatW(w.as_ptr()) }
    }

    fn open() -> bool {
        for _ in 0..20 {
            if unsafe { OpenClipboard(std::ptr::null_mut()) } != 0 {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }

    /// Bytes of one memory-block format; the clipboard must be open.
    unsafe fn bytes_of(format: u32) -> Option<Vec<u8>> {
        let h = unsafe { GetClipboardData(format) };
        if h.is_null() {
            return None;
        }
        let n = unsafe { GlobalSize(h) };
        let p = unsafe { GlobalLock(h) } as *const u8;
        if p.is_null() {
            return None;
        }
        let v = unsafe { std::slice::from_raw_parts(p, n) }.to_vec();
        unsafe { GlobalUnlock(h) };
        Some(v)
    }

    unsafe fn put(format: u32, data: &[u8]) -> bool {
        let h = unsafe { GlobalAlloc(GMEM_MOVEABLE, data.len().max(1)) };
        if h.is_null() {
            return false;
        }
        let p = unsafe { GlobalLock(h) } as *mut u8;
        if p.is_null() {
            unsafe { GlobalFree(h) };
            return false;
        }
        unsafe {
            std::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
            GlobalUnlock(h);
            if SetClipboardData(format, h).is_null() {
                GlobalFree(h);
                return false;
            }
        }
        true
    }

    pub fn change_count() -> u32 {
        unsafe { GetClipboardSequenceNumber() }
    }

    pub fn concealed() -> bool {
        let skip = ["ExcludeClipboardContentFromMonitorProcessing", "Clipboard Viewer Ignore"];
        if skip.iter().any(|n| unsafe { IsClipboardFormatAvailable(register(n)) } != 0) {
            return true;
        }
        // CanIncludeInClipboardHistory = 0: the source asked to stay out of history.
        let f = register("CanIncludeInClipboardHistory");
        if unsafe { IsClipboardFormatAvailable(f) } != 0 && open() {
            let v = unsafe { bytes_of(f) };
            unsafe { CloseClipboard() };
            return v.is_some_and(|b| b.len() >= 4 && b[..4] == [0, 0, 0, 0]);
        }
        false
    }

    pub fn read_text() -> Option<String> {
        if unsafe { IsClipboardFormatAvailable(CF_UNICODETEXT) } == 0 || !open() {
            return None;
        }
        let bytes = unsafe { bytes_of(CF_UNICODETEXT) };
        unsafe { CloseClipboard() };
        let b = bytes?;
        let units: Vec<u16> = b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|&u| u != 0).collect();
        Some(String::from_utf16_lossy(&units))
    }

    pub fn read_files() -> Vec<String> {
        if unsafe { IsClipboardFormatAvailable(CF_HDROP) } == 0 || !open() {
            return Vec::new();
        }
        let mut out = Vec::new();
        unsafe {
            let h = GetClipboardData(CF_HDROP);
            if !h.is_null() {
                let n = DragQueryFileW(h, 0xFFFF_FFFF, std::ptr::null_mut(), 0);
                for i in 0..n.min(200) {
                    let len = DragQueryFileW(h, i, std::ptr::null_mut(), 0);
                    let mut buf = vec![0u16; len as usize + 1];
                    let got = DragQueryFileW(h, i, buf.as_mut_ptr(), buf.len() as u32);
                    out.push(String::from_utf16_lossy(&buf[..got as usize]));
                }
            }
            CloseClipboard();
        }
        out
    }

    fn rich_format(kind: &str) -> u32 {
        register(if kind == "html" {
            "HTML Format"
        } else {
            "Rich Text Format"
        })
    }
    pub(super) fn read_rich(kind: &str) -> Option<String> {
        let id = rich_format(kind);
        if id == 0 || unsafe { IsClipboardFormatAvailable(id) } == 0 || !open() {
            return None;
        }
        let bytes = unsafe { bytes_of(id) };
        unsafe { CloseClipboard() };
        let bytes = bytes?;
        let value = String::from_utf8_lossy(bytes.split(|c| *c == 0).next()?);
        if kind == "html"
            && let Some((_, tail)) = value.split_once("<!--StartFragment-->")
            && let Some((html, _)) = tail.split_once("<!--EndFragment-->")
        {
            return Some(html.to_owned());
        }
        Some(value.into_owned())
    }
    fn publish(format: u32, bytes: &[u8], plain: Option<&str>) -> Result<(), String> {
        if format == 0 || !open() {
            return Err("打不开剪贴板".into());
        }
        let ok = unsafe {
            let ok = EmptyClipboard() != 0
                && put(format, bytes)
                && plain.is_none_or(|text| {
                    let data: Vec<_> = text
                        .encode_utf16()
                        .chain([0])
                        .flat_map(u16::to_le_bytes)
                        .collect();
                    put(CF_UNICODETEXT, &data)
                });
            CloseClipboard();
            ok
        };
        if ok {
            Ok(())
        } else {
            Err("剪贴板写入失败".into())
        }
    }
    pub(super) fn write_rich(kind: &str, value: &str, plain: Option<&str>) -> Result<(), String> {
        let mut data = if kind == "html" {
            super::html_clipboard(value)
        } else {
            value.to_owned()
        };
        data.push(char::from(0));
        publish(rich_format(kind), data.as_bytes(), plain)
    }
    pub(super) fn write_files(files: &[String]) -> Result<(), String> {
        // DROPFILES, pFiles = 20, fWide = TRUE, followed by a double-NUL list.
        let mut data = vec![0; 20];
        data[0] = 20;
        data[16] = 1;
        for file in files {
            data.extend(file.encode_utf16().chain([0]).flat_map(u16::to_le_bytes));
        }
        data.extend([0, 0]);
        publish(CF_HDROP, &data, None)
    }

    pub fn has_image() -> bool {
        // Check formats without fetching the user's pixels.
        [CF_DIB, 17 /* CF_DIBV5 */, 2 /* CF_BITMAP */, register("PNG")]
            .into_iter().any(|f| f != 0 && unsafe { IsClipboardFormatAvailable(f) } != 0)
    }

    pub fn read_image() -> Option<image::DynamicImage> {
        let png = register("PNG");
        let has_png = unsafe { IsClipboardFormatAvailable(png) } != 0;
        let has_dib = unsafe { IsClipboardFormatAvailable(CF_DIB) } != 0;
        if !(has_png || has_dib) || !open() {
            return None;
        }
        let png_bytes = if has_png { unsafe { bytes_of(png) } } else { None };
        let dib = if png_bytes.is_none() && has_dib { unsafe { bytes_of(CF_DIB) } } else { None };
        unsafe { CloseClipboard() };
        if let Some(img) = png_bytes.and_then(|b| image::load_from_memory(&b).ok()) {
            return Some(img);
        }
        dib_to_image(&dib?)
    }

    /// A packed DIB (BITMAPINFOHEADER + pixels), 24 or 32 bits per pixel.
    fn dib_to_image(b: &[u8]) -> Option<image::DynamicImage> {
        let rd = |o: usize| -> Option<i32> { Some(i32::from_le_bytes(b.get(o..o + 4)?.try_into().ok()?)) };
        let header = rd(0)? as usize;
        let (w, h) = (rd(4)?, rd(8)?);
        let bpp = u16::from_le_bytes(b.get(14..16)?.try_into().ok()?);
        let compression = rd(16)?;
        if w <= 0 || h == 0 || !(bpp == 24 || bpp == 32) {
            return None;
        }
        // BI_BITFIELDS keeps three masks after a 40-byte header.
        let offset = header + if compression == 3 && header == 40 { 12 } else { 0 };
        let (w, top_down, h) = (w as u32, h < 0, h.unsigned_abs());
        let stride = (w as usize * bpp as usize / 8).div_ceil(4) * 4;
        let mut out = image::RgbaImage::new(w, h);
        for y in 0..h {
            let row = if top_down { y } else { h - 1 - y } as usize;
            let start = offset + row * stride;
            let line = b.get(start..start + w as usize * bpp as usize / 8)?;
            for x in 0..w as usize {
                let px = &line[x * bpp as usize / 8..];
                let a = if bpp == 32 { px[3] } else { 255 };
                out.put_pixel(x as u32, y, image::Rgba([px[2], px[1], px[0], if bpp == 32 && a == 0 { 255 } else { a }]));
            }
        }
        Some(image::DynamicImage::ImageRgba8(out))
    }

    pub fn write_text(text: &str) -> Result<(), String> {
        let bytes: Vec<u8> = text.encode_utf16().chain(std::iter::once(0)).flat_map(|u| u.to_le_bytes()).collect();
        if !open() {
            return Err("打不开剪贴板".into());
        }
        let ok = unsafe {
            EmptyClipboard();
            let ok = put(CF_UNICODETEXT, &bytes);
            CloseClipboard();
            ok
        };
        if ok { Ok(()) } else { Err("写入剪贴板失败".into()) }
    }

    pub fn write_image(img: &image::DynamicImage) -> Result<(), String> {
        let mut png = std::io::Cursor::new(Vec::new());
        img.write_to(&mut png, image::ImageFormat::Png).map_err(|e| e.to_string())?;
        let rgba = img.to_rgba8();
        let (w, h) = rgba.dimensions();
        let mut dib = Vec::with_capacity(40 + (w * h * 4) as usize);
        for v in [40i32, w as i32, h as i32] {
            dib.extend_from_slice(&v.to_le_bytes());
        }
        dib.extend_from_slice(&1u16.to_le_bytes());
        dib.extend_from_slice(&32u16.to_le_bytes());
        dib.extend_from_slice(&[0u8; 24]);
        for y in (0..h).rev() {
            for x in 0..w {
                let p = rgba.get_pixel(x, y).0;
                dib.extend_from_slice(&[p[2], p[1], p[0], p[3]]);
            }
        }
        if !open() {
            return Err("打不开剪贴板".into());
        }
        let ok = unsafe {
            EmptyClipboard();
            let a = put(register("PNG"), png.get_ref());
            let b = put(CF_DIB, &dib);
            CloseClipboard();
            a || b
        };
        if ok { Ok(()) } else { Err("写入剪贴板失败".into()) }
    }

    pub fn save() -> Option<Saved> {
        if !open() {
            return None;
        }
        let mut out = Vec::new();
        let mut total = 0usize;
        let mut ok = true;
        unsafe {
            let mut f = EnumClipboardFormats(0);
            while f != 0 {
                if !NON_HGLOBAL.contains(&f) {
                    if let Some(b) = bytes_of(f) {
                        total += b.len();
                        if total > MAX_SAVE {
                            ok = false;
                            break;
                        }
                        out.push((f, b));
                    }
                }
                f = EnumClipboardFormats(f);
            }
            CloseClipboard();
        }
        ok.then_some(out)
    }

    pub fn restore(saved: &Saved) {
        if !open() {
            return;
        }
        unsafe {
            EmptyClipboard();
            for (f, data) in saved {
                put(*f, data);
            }
            CloseClipboard();
        }
    }

    pub fn paste() -> Result<(), String> {
        const VK_CONTROL: u16 = 0x11;
        const VK_V: u16 = 0x56;
        let key = |vk: u16, up: bool| Input { kind: 1, ki: KeybdInput { vk, scan: 0, flags: if up { 2 } else { 0 }, time: 0, extra: 0 }, _pad: [0; 8] };
        let seq = [key(VK_CONTROL, false), key(VK_V, false), key(VK_V, true), key(VK_CONTROL, true)];
        let sent = unsafe { SendInput(seq.len() as u32, seq.as_ptr(), std::mem::size_of::<Input>() as i32) };
        if sent == seq.len() as u32 { Ok(()) } else { Err("发送粘贴按键失败".into()) }
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
mod platform {
    pub type Saved = ();
    pub fn change_count() -> u32 { 0 }
    pub fn concealed() -> bool { false }
    pub fn read_text() -> Option<String> { None }
    pub fn read_files() -> Vec<String> { Vec::new() }
    pub fn read_image() -> Option<image::DynamicImage> { None }
    pub fn write_text(_: &str) -> Result<(), String> { Err("当前平台不支持".into()) }
    pub fn write_image(_: &image::DynamicImage) -> Result<(), String> { Err("当前平台不支持".into()) }
    pub fn save() -> Option<Saved> { None }
    pub fn restore(_: &Saved) {}
    pub fn paste() -> Result<(), String> { Err("当前平台不支持".into()) }
}

#[cfg(any(windows, test))]
fn html_clipboard(fragment: &str) -> String {
    let before = "<html><body><!--StartFragment-->";
    let after = "<!--EndFragment--></body></html>";
    let header = |start: usize, end: usize, a: usize, b: usize| {
        format!(
            "Version:1.0\r\nStartHTML:{start:010}\r\nEndHTML:{end:010}\r\nStartFragment:{a:010}\r\nEndFragment:{b:010}\r\n"
        )
    };
    let start = header(0, 0, 0, 0).len();
    let a = start + before.len();
    let b = a + fragment.len();
    format!(
        "{}{before}{fragment}{after}",
        header(start, b + after.len(), a, b)
    )
}
#[test]
fn clipboard_offsets_count_utf8_bytes() {
    let fragment = "<strong>瑞幸☕</strong>";
    let data = html_clipboard(fragment);
    let offsets: Vec<usize> = data
        .lines()
        .skip(1)
        .take(4)
        .map(|l| l.split_once(':').unwrap().1.parse().unwrap())
        .collect();
    assert_eq!(&data[offsets[2]..offsets[3]], fragment);
    assert_eq!(offsets[1], data.len());
}
#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn describe() -> Result<String, String> {
    if platform::concealed() {
        return Err("剪贴板内容已标记为私密".into());
    }
    let mut parts = Vec::new();
    let image = current_image();
    if let Some(img) = &image {
        let hint = crate::computer::transfer::contrast_hint(&img.to_rgba8());
        parts.push(format!(
            "图片 {}×{} 像素，可用 insert_picture(source=clipboard)。{hint}",
            img.width(),
            img.height()
        ));
    }
    #[cfg(windows)]
    if parts.is_empty() && platform::has_image() {
        parts.push("含图片，无法解码，可尝试直接粘贴".into());
    }
    let files = platform::read_files();
    let mut mixed = !files.is_empty();
    if !files.is_empty() {
        parts.push(format!(
            "文件 {}",
            files.join("\n").chars().take(4000).collect::<String>()
        ));
    }
    if let Some(s) = platform::read_text().filter(|s| !s.is_empty()) {
        mixed = true;
        parts.push(s.chars().take(4000).collect());
    }
    for kind in ["html", "rtf"] {
        if let Some(s) = platform::read_rich(kind) {
            mixed = true;
            parts.push(format!(
                "{kind} {}",
                s.chars().take(4000).collect::<String>()
            ));
        }
    }
    if image.is_some() && mixed {
        parts.insert(0, "混合格式。目标应用可能会粘贴链接或网页对象。clipboard_write(image_only=true) 可只保留图片像素。".into());
    }
    Ok(if parts.is_empty() {
        "剪贴板无可读的文字、文件、图片或富文本".into()
    } else {
        parts.join("\n")
    })
}

#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn write_content(args: &serde_json::Value) -> Result<String, String> {
    let values = ["files", "image_path", "html", "rtf", "image_only"]
        .into_iter()
        .filter(|k| !args[*k].is_null() && (*k != "image_only" || args[*k] != false))
        .collect::<Vec<_>>();
    let plain = args["text"].as_str();
    let local = |p: &str| {
        std::path::Path::new(p).is_absolute()
            && !p.contains('\0')
            && std::path::Path::new(p).exists()
    };
    match values.as_slice() {
        [] => {
            let text = plain.filter(|s| !s.is_empty()).ok_or("缺少剪贴板内容")?;
            write_text(text)?;
            if platform::read_text().as_deref() == Some(text) {
                return Ok(format!(
                    "已写入并读回核对剪贴板文字，{} 个字符，内容一致。",
                    text.chars().count()
                ));
            }
            return Err("已写入，但剪贴板读回的文字不一致，请核对，不要盲目重试。".into());
        }
        ["files"] if plain.is_none() => {
            let files: Vec<String> =
                serde_json::from_value(args["files"].clone()).map_err(|_| "需要文件路径数组")?;
            if files.is_empty() || !files.iter().all(|s| local(s)) {
                return Err("需要已存在文件或目录的完整路径".into());
            }
            platform::write_files(&files)?;
            let found = platform::read_files();
            if found != files {
                return Err("已写入，但无法确认文件列表，请核对剪贴板。".into());
            }
            return Ok(format!(
                "已写入并读回核对 {} 个文件：{}",
                files.len(),
                files.join("\n").chars().take(4000).collect::<String>()
            ));
        }
        ["image_only"] if plain.is_none() && args["image_only"] == true => {
            if platform::concealed() {
                return Err("剪贴板内容已标记为私密".into());
            }
            let before = platform::change_count();
            let img = current_image().ok_or("剪贴板没有可读取的图片")?;
            if before != platform::change_count() {
                return Err("读取期间剪贴板已更新，请重新核对".into());
            }
            write_image(&img)?;
            return verify_image(&img);
        }
        ["image_path"] if plain.is_none() => {
            let path = args["image_path"]
                .as_str()
                .filter(|s| local(s))
                .ok_or("需要本地图片完整路径")?;
            let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
            let img = crate::computer::transfer::decode(file)?;
            write_image(&img)?;
            return verify_image(&img);
        }
        [kind @ ("html" | "rtf")] => {
            let value = args[*kind]
                .as_str()
                .filter(|s| !s.is_empty() && !s.contains('\0'))
                .ok_or("缺少富文本内容")?;
            platform::write_rich(kind, value, plain)?;
        }
        _ => return Err("请选择一种剪贴板内容，只有富文本可附带纯文本".into()),
    }
    Ok(format!(
        "已写入剪贴板 {}",
        values.first().unwrap_or(&"text")
    ))
}

pub(crate) fn generation() -> u64 {
    platform::change_count() as u64
}

#[cfg(windows)]
pub(crate) use platform::has_image;

#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn verify_image(img: &image::DynamicImage) -> Result<String, String> {
    if let Some(found) = current_image()
        && found.width() == img.width()
        && found.height() == img.height()
    {
        let pixels = found.into_rgba8();
        let same = match img.as_rgba8() {
            Some(original) => original == &pixels,
            None => img.to_rgba8() == pixels,
        };
        if !same {
            return Err("剪贴板图片尺寸相同，但读回的颜色或透明度有变化。".into());
        }
        let (lo, hi) = pixels.pixels().fold((255u8, 0u8), |(lo, hi), p| {
            (lo.min(p[3]), hi.max(p[3]))
        });
        return Ok(format!(
            "已复制到剪贴板并读回核对图片尺寸 {}×{} 像素。RGBA 像素逐一相同，透明度范围 {lo} 到 {hi}。",
            pixels.width(),
            pixels.height()
        ));
    }
    Err("已写入图片，但未能读回相同尺寸，请检查剪贴板。".into())
}

/// The image on the clipboard right now, for tools that work on "the picture I copied".
pub fn current_image() -> Option<image::DynamicImage> {
    if platform::concealed() { return None }
    platform::read_image()
}

#[cfg(test)]
pub fn platform_save_for_test() -> Option<platform::Saved> {
    platform::save()
}
#[cfg(test)]
pub fn platform_restore_for_test(s: Option<platform::Saved>) {
    if let Some(s) = s {
        platform::restore(&s);
    }
}
#[cfg(test)]
pub fn read_text_for_test() -> Option<String> {
    platform::read_text()
}
