//! Windows foreground clicks and strokes borrow the system pointer for one gesture.
//! The original cursor image is a click-through window, never a second input device.
use super::{
    ForegroundInput, InputUnion, MouseInput, WinInput, WindowTarget, check_pointer, key_event,
    modifier_keys, send_inputs, KEYEVENTF_KEYUP, MIN_HOLD,
};
use crate::computer::actions::ClickTiming;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::sync::{Mutex, MutexGuard, Notify};
use windows::Win32::{
    Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM},
    Graphics::Gdi::*,
    System::Threading::GetCurrentThreadId,
    UI::WindowsAndMessaging::*,
};

#[link(name = "user32")]
unsafe extern "system" {
    fn GetAsyncKeyState(key: i32) -> i16;
}

static OWNER: Mutex<()> = Mutex::const_new(());
static TAKEN: AtomicBool = AtomicBool::new(false);
static INTERRUPT: Notify = Notify::const_new();
const HANDOFF: &str = "检测到其他鼠标输入，本次操作已中断，鼠标已交还用户";
const MOVE: u32 = 0x0001;
const VIRTUAL_DESK: u32 = 0x4000;
const ABSOLUTE: u32 = 0x8000;

fn tag() -> usize {
    // WH_MOUSE_LL can truncate dwExtraInfo to 32 bits, including on x64.
    (0x4641_4952_u32 ^ std::process::id()) as usize
}

fn our_input(event: &MSLLHOOKSTRUCT) -> bool {
    event.flags & LLMHF_INJECTED != 0 && event.dwExtraInfo == tag()
}

fn active() -> Result<(), String> {
    if TAKEN.load(Ordering::SeqCst) { Err(HANDOFF.into()) } else { Ok(()) }
}

// The callback runs on the thread pumping the hook, independent of driver RPCs.
// Never swallow someone else's input. Drop only our own late moves and downs.
unsafe extern "system" fn on_mouse(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    if code == 0 {
        let event = unsafe { &*(l.0 as *const MSLLHOOKSTRUCT) };
        if !our_input(event) {
            if !TAKEN.swap(true, Ordering::SeqCst) {
                INTERRUPT.notify_one();
            }
        } else if TAKEN.load(Ordering::SeqCst)
            && matches!(w.0 as u32, WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_MBUTTONDOWN | WM_RBUTTONDOWN)
        {
            return LRESULT(1);
        }
    }
    unsafe { CallNextHookEx(None, code, w, l) }
}

// Draw the current cursor at its hotspot. No global cursor replacement, clipping
// or ShowCursor calls. The creating thread also owns the window's lifetime.
fn origin_image(info: &CURSORINFO) -> windows::core::Result<HWND> {
    unsafe {
        let icon = HICON(info.hCursor.0);
        let mut ii = ICONINFO::default();
        GetIconInfo(icon, &mut ii)?;
        let mut bitmap = BITMAP::default();
        GetObjectW(ii.hbmMask.into(), size_of::<BITMAP>() as i32, Some((&mut bitmap as *mut BITMAP).cast()));
        let mono = ii.hbmColor.0.is_null();
        let _ = DeleteObject(ii.hbmMask.into());
        if !mono {
            let _ = DeleteObject(ii.hbmColor.into());
        }
        let size = SIZE { cx: bitmap.bmWidth, cy: if mono { bitmap.bmHeight / 2 } else { bitmap.bmHeight } };
        let pos = POINT { x: info.ptScreenPos.x - ii.xHotspot as i32, y: info.ptScreenPos.y - ii.yHotspot as i32 };
        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            windows::core::w!("STATIC"),
            windows::core::w!(""),
            WS_POPUP,
            pos.x,
            pos.y,
            size.cx,
            size.cy,
            None,
            None,
            None,
            None,
        )?;
        let result = paint_cursor(hwnd, icon, pos, size);
        if let Err(e) = result {
            let _ = DestroyWindow(hwnd);
            return Err(e);
        }
        Ok(hwnd)
    }
}

// Rendering over black gives premultiplied RGB. The extra light over white
// is 255 - alpha, independent of the background the user is pointing at.
fn restore_alpha(pixels: &mut [[u8; 4]]) {
    let (black, white) = pixels.split_at_mut(pixels.len() / 2);
    for (pixel, light) in black.iter_mut().zip(white) {
        pixel[3] = 255 - light[0].saturating_sub(pixel[0]);
    }
}

fn paint_cursor(hwnd: HWND, icon: HICON, pos: POINT, size: SIZE) -> windows::core::Result<()> {
    let (w, h) = (size.cx, size.cy);
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -2 * h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    unsafe {
        let mut bits = std::ptr::null_mut();
        let image = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0)?;
        let dc = CreateCompatibleDC(None);
        let old = SelectObject(dc, image.into());
        let result = (|| {
            let len = w as usize * h as usize;
            let pixels = bits.cast::<[u8; 4]>();
            pixels.write_bytes(0, len);
            pixels.add(len).write_bytes(255, len);
            for y in [0, h] {
                DrawIconEx(dc, 0, y, icon, w, h, 0, None, DI_NORMAL)?;
            }
            GdiFlush().ok()?;
            restore_alpha(std::slice::from_raw_parts_mut(pixels, len * 2));
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            UpdateLayeredWindow(
                hwnd,
                None,
                Some(&pos),
                Some(&size),
                Some(dc),
                Some(&POINT::default()),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            )
        })();
        SelectObject(dc, old);
        let _ = DeleteObject(image.into());
        let _ = DeleteDC(dc);
        result
    }
}

fn watch(ready: std::sync::mpsc::Sender<Result<(u32, POINT, Option<isize>), String>>) {
    unsafe {
        let hook = match SetWindowsHookExW(WH_MOUSE_LL, Some(on_mouse), None, 0) {
            Ok(h) => h,
            Err(e) => {
                let _ = ready.send(Err(format!("无法监听鼠标接管：{e}")));
                return;
            }
        };
        let mut msg = MSG::default();
        let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
        let mut info = CURSORINFO { cbSize: size_of::<CURSORINFO>() as u32, ..Default::default() };
        let mut overlay = None;
        let start = GetCursorInfo(&mut info).map_err(|e| e.to_string()).and_then(|_| {
            if [1, 2, 4, 5, 6].into_iter().any(|vk| GetAsyncKeyState(vk) < 0) {
                return Err("鼠标按键已被占用，操作未发送".into());
            }
            if info.flags == CURSOR_SHOWING {
                overlay = Some(origin_image(&info).map_err(|e| format!("无法显示原位光标：{e}"))?);
            }
            Ok((GetCurrentThreadId(), info.ptScreenPos, overlay.map(|w| w.0 as isize)))
        });
        let listening = start.is_ok();
        if ready.send(start).is_ok() && listening {
            while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                DispatchMessageW(&msg);
            }
        }
        let _ = UnhookWindowsHookEx(hook);
        if let Some(hwnd) = overlay {
            let _ = DestroyWindow(hwnd);
        }
    }
}

fn axis(pixel: i32, origin: i32, length: i32) -> Result<i32, String> {
    // Aim inside the pixel, including on displays to the left of the primary.
    let pixel = pixel - origin;
    if !(0..length).contains(&pixel) {
        return Err("鼠标位置超出虚拟桌面".into());
    }
    Ok((((pixel as i64 * 2 + 1) * 32768) / length as i64) as i32)
}

fn inject(flags: u32, dx: i32, dy: i32) -> Result<(), String> {
    send_inputs(&[WinInput {
        r#type: 0,
        u: InputUnion { mi: MouseInput { dx, dy, mouse_data: 0, dw_flags: flags, time: 0, dw_extra_info: tag() } },
    }])
}

fn clip_rect() -> Option<RECT> {
    let mut rect = RECT::default();
    unsafe { GetClipCursor(&mut rect) }.ok()?;
    Some(rect)
}

fn desktop_rect() -> RECT {
    unsafe {
        let left = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let top = GetSystemMetrics(SM_YVIRTUALSCREEN);
        RECT { left, top, right: left + GetSystemMetrics(SM_CXVIRTUALSCREEN), bottom: top + GetSystemMetrics(SM_CYVIRTUALSCREEN) }
    }
}

pub(crate) fn cursor_constraint() -> Option<String> {
    let r = clip_rect()?;
    (r != desktop_rect()).then(|| format!(
        "Windows 系统鼠标限制范围（屏幕像素）({}, {})–({}, {})", r.left, r.top, r.right, r.bottom
    ))
}

fn move_to(point: POINT) -> Result<(), String> {
    active()?;
    let r = desktop_rect();
    let x = axis(point.x, r.left, r.right - r.left)?;
    let y = axis(point.y, r.top, r.bottom - r.top)?;
    let sent = inject(MOVE | ABSOLUTE | VIRTUAL_DESK, x, y);
    active()?;
    sent
}

pub(in crate::computer) struct Mouse<'a> {
    timing: Option<&'a mut ClickTiming>,
    _owner: MutexGuard<'static, ()>,
    thread: Option<std::thread::JoinHandle<()>>,
    tid: u32,
    origin: POINT,
    overlay: Option<isize>,
    moved: bool,
    release: Option<u32>,
    held_modifiers: Vec<u16>,
}

impl<'a> Mouse<'a> {
    pub(in crate::computer) async fn begin(mut timing: Option<&'a mut ClickTiming>) -> Result<Self, String> {
        let owner = OWNER.lock().await;
        if let Some(t) = &mut timing { t.mark("mouse_acquired"); }
        TAKEN.store(false, Ordering::SeqCst);
        let (tx, rx) = std::sync::mpsc::channel();
        let thread =
            std::thread::Builder::new().name("fairy-mouse".into()).spawn(move || watch(tx)).map_err(|e| e.to_string())?;
        let (tid, origin, overlay) = rx.recv().map_err(|e| e.to_string())??;
        if let Some(t) = &mut timing {
            t.point("origin", origin.x, origin.y);
            t.clip = clip_rect().map(|r| [r.left, r.top, r.right, r.bottom]);
        }
        Ok(Self { timing, _owner: owner, thread: Some(thread), tid, origin, overlay, moved: false, release: None, held_modifiers: Vec::new() })
    }

    pub(in crate::computer) fn mark(&mut self, stage: &'static str) {
        if let Some(t) = &mut self.timing { t.mark(stage); }
    }

    fn sample(&mut self, stage: &'static str) {
        if let Some(t) = &mut self.timing {
            let mut pos = POINT::default();
            if unsafe { GetCursorPos(&mut pos) }.is_ok() { t.point(stage, pos.x, pos.y); }
        }
    }

    // Only release keys pressed by this gesture, including on cancellation.
    pub(in crate::computer) async fn hold_modifiers(&mut self, input: ForegroundInput<'_>, keys: &[String]) -> Result<(), String> {
        input.check()?;
        active()?;
        for vk in modifier_keys(keys)? {
            if unsafe { GetAsyncKeyState(vk.into()) } < 0 || self.held_modifiers.contains(&vk) { continue; }
            send_inputs(&[key_event(vk, 0)])?;
            self.held_modifiers.push(vk);
        }
        if !self.held_modifiers.is_empty() {
            self.mark("modifiers_down");
            // Let the foreground app process the key before the first pointer move.
            tokio::time::sleep(MIN_HOLD).await;
        }
        Ok(())
    }

    fn release_modifiers(&mut self) -> Result<(), String> {
        if !self.held_modifiers.is_empty() {
            let up: Vec<_> = self.held_modifiers.iter().rev().map(|&vk| key_event(vk, KEYEVENTF_KEYUP)).collect();
            send_inputs(&up)?;
            self.held_modifiers.clear();
            self.mark("modifiers_up");
        }
        Ok(())
    }

    // During the glide the real cursor is still at the origin. Drawing a second
    // copy there would make translucent pixels darker even before the click.
    fn move_pointer(&mut self, point: POINT) -> Result<(), String> {
        let away = point != self.origin;
        if away != self.moved
            && let Some(window) = self.overlay
        {
            unsafe {
                let _ = ShowWindow(HWND(window as _), if away { SW_SHOWNOACTIVATE } else { SW_HIDE });
            }
        }
        self.mark("move_start");
        move_to(point)?;
        self.mark("move_sent");
        self.moved = away;
        Ok(())
    }

    pub(in crate::computer) fn press(
        &mut self,
        input: ForegroundInput<'_>,
        window: isize,
        at: (f64, f64),
        button: &str,
    ) -> Result<(), String> {
        let (x, y) = at;
        let still_here = || -> Result<(), String> {
            active()?;
            if check_pointer(input, x, y, WindowTarget::DESKTOP)? != window {
                return Err("落点窗口已变化".into());
            }
            Ok(())
        };
        self.mark("check_before_move");
        still_here()?;
        let point = POINT { x: x.round() as i32, y: y.round() as i32 };
        self.move_pointer(point)?;
        self.sample("after_move");
        still_here()?;
        let mut actual = POINT::default();
        unsafe { GetCursorPos(&mut actual) }.map_err(|e| e.to_string())?;
        if let Some(t) = &mut self.timing { t.point("before_down", actual.x, actual.y); }
        if actual != point {
            self.mark("position_mismatch");
            let mut message = format!(
                "系统鼠标未到达落点，未按下。屏幕像素目标 ({}, {})，实际 ({}, {})",
                point.x, point.y, actual.x, actual.y,
            );
            if let Some(limit) = cursor_constraint() { message.push_str(&format!("。{limit}")); }
            return Err(message);
        }
        let (down, up) = match button {
            "middle" => (0x20, 0x40),
            "right" => (0x08, 0x10),
            _ => (0x02, 0x04),
        };
        self.mark("down_start");
        inject(down, 0, 0)?;
        self.mark("down_sent");
        self.release = Some(up);
        active()
    }

    pub(in crate::computer) fn drag(&mut self, input: ForegroundInput<'_>, x: f64, y: f64) -> Result<(), String> {
        active()?;
        check_pointer(input, x, y, input.target)?;
        self.move_pointer(POINT { x: x.round() as i32, y: y.round() as i32 })
    }

    fn release(&mut self) -> Result<(), String> {
        if let Some(up) = self.release {
            self.mark("up_start");
            inject(up, 0, 0)?;
            self.mark("up_sent");
            self.release = None;
        }
        active()
    }

    pub(in crate::computer) fn up(&mut self) -> Result<(), String> {
        self.release()?;
        self.restore()
    }

    fn restore(&mut self) -> Result<(), String> {
        if std::mem::take(&mut self.moved) {
            self.mark("restore_start");
            move_to(self.origin)?;
            self.mark("restore_sent");
            self.sample("after_restore");
        }
        Ok(())
    }

    pub(in crate::computer) async fn click(
        &mut self,
        input: ForegroundInput<'_>,
        window: isize,
        at: (f64, f64),
        button: &str,
        count: u32,
        hold: Duration,
        after_release: Option<Box<dyn FnOnce() + Send + Sync + '_>>,
    ) -> Result<(), String> {
        Self::interruptible(input, async {
            for i in 0..count {
                if i > 0 {
                    tokio::time::sleep(Duration::from_millis(30)).await;
                }
                self.press(input, window, at, button)?;
                tokio::time::sleep(hold).await;
                self.release()?;
            }
            if let Some(released) = after_release { released(); }
            // Applications can query the live cursor when consuming button-up.
            // Keep the hook active so user input during this wait cancels the return.
            tokio::time::sleep(Duration::from_millis(50)).await;
            self.restore()?;
            self.release_modifiers()
        })
        .await
    }

    pub(in crate::computer) async fn interruptible(
        input: ForegroundInput<'_>,
        work: impl Future<Output = Result<(), String>>,
    ) -> Result<(), String> {
        tokio::select! {
            _ = crate::computer::until_stopped(input.stop) => Err("已停止，操作可能已部分生效".into()),
            _ = async { while !TAKEN.load(Ordering::SeqCst) { INTERRUPT.notified().await; } } => Err(HANDOFF.into()),
            result = work => result,
        }
    }
}

impl Drop for Mouse<'_> {
    fn drop(&mut self) {
        self.mark("cleanup");
        let _ = self.up();
        let _ = self.release_modifiers();
        unsafe {
            let _ = PostThreadMessageW(self.tid, WM_QUIT, WPARAM(0), LPARAM(0));
        }
        // The hook must be gone before the next gesture clears TAKEN.
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        self.mark("hook_closed");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_preserves_transparent_edges_and_opaque_pixels() {
        let mut pixels = [
            [0, 0, 0, 0],
            [15, 42, 93, 0],
            [27, 14, 255, 0],
            [255, 255, 255, 255],
            [142, 169, 220, 255],
            [27, 14, 255, 255],
        ];
        restore_alpha(&mut pixels);
        assert_eq!(pixels[..3], [[0, 0, 0, 0], [15, 42, 93, 128], [27, 14, 255, 255]]);
    }

    #[test]
    fn absolute_mouse_coordinates_round_trip_across_monitors() {
        for (origin, length) in [(-1920, 4480), (-120, 1560), (0, 1920), (0, 3840)] {
            for offset in 0..length {
                let n = axis(origin + offset, origin, length).unwrap();
                assert_eq!(n * length / 65536, offset);
            }
            assert!(axis(origin - 1, origin, length).is_err());
            assert!(axis(origin + length, origin, length).is_err());
        }
    }

    #[test]
    fn hook_recognizes_our_32_bit_tag_only_on_injected_events() {
        let mut e = MSLLHOOKSTRUCT { flags: LLMHF_INJECTED, dwExtraInfo: tag() as u32 as usize, ..Default::default() };
        assert!(our_input(&e));
        e.flags = 0;
        assert!(!our_input(&e));
        e.flags = LLMHF_INJECTED;
        e.dwExtraInfo ^= 1;
        assert!(!our_input(&e));
    }

    #[tokio::test]
    #[ignore = "presses modifier keys on an idle interactive Windows desktop"]
    async fn click_modifiers_are_pressed_once_and_released_on_drop() {
        let input = ForegroundInput { target: WindowTarget::DESKTOP, stop: &AtomicBool::new(false) };
        let down = |vk| unsafe { GetAsyncKeyState(vk) } < 0;
        assert!(!down(0x12) && !down(0x10));
        let mut mouse = Mouse::begin(None).await.unwrap();
        mouse.hold_modifiers(input, &["Alt".into()]).await.unwrap();
        assert!(down(0x12));
        mouse.hold_modifiers(input, &["Alt".into(), "Shift".into()]).await.unwrap();
        assert_eq!(mouse.held_modifiers, [0x12, 0x10]);
        assert!(down(0x12) && down(0x10));
        drop(mouse);
        assert!(!down(0x12) && !down(0x10));
    }

    #[tokio::test]
    #[ignore = "moves the system mouse inside a private window on an idle interactive Windows desktop"]
    async fn foreground_stroke_releases_and_restores_the_pointer() {
        let position = || {
            let mut pt = POINT::default();
            unsafe { GetCursorPos(&mut pt) }.unwrap();
            pt
        };
        let origin = position();
        let window = unsafe {
            CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                windows::core::w!("BUTTON"),
                windows::core::w!(""),
                WS_POPUP | WS_VISIBLE,
                origin.x - 40,
                origin.y - 40,
                80,
                80,
                None,
                None,
                None,
                None,
            )
        }
        .unwrap();
        let input = ForegroundInput { target: WindowTarget::DESKTOP, stop: &AtomicBool::new(false) };
        let end = POINT { x: origin.x + 20, y: origin.y };
        let mut mouse = Mouse::begin(None).await.unwrap();
        let overlay = HWND(mouse.overlay.expect("test requires a visible system cursor") as _);
        assert!(!unsafe { IsWindowVisible(overlay) }.as_bool());
        for pt in [origin, end] {
            assert_eq!(unsafe { WindowFromPoint(pt) }, window);
        }
        mouse.press(input, window.0 as isize, (origin.x as f64, origin.y as f64), "left").unwrap();
        assert!(!unsafe { IsWindowVisible(overlay) }.as_bool());
        mouse.drag(input, end.x as f64, end.y as f64).unwrap();
        assert!(unsafe { IsWindowVisible(overlay) }.as_bool());
        assert_eq!(unsafe { WindowFromPoint(origin) }, window);
        assert_eq!(position(), end);
        assert!(unsafe { GetAsyncKeyState(1) } < 0);
        drop(mouse);
        assert!(!unsafe { IsWindowVisible(overlay) }.as_bool());
        assert_eq!(position(), origin);
        assert!(unsafe { GetAsyncKeyState(1) } >= 0);
        unsafe { DestroyWindow(window) }.unwrap();
    }
}
