//! One-use, executor-owned undo. There is deliberately no global hotkey fallback.
use super::{Observation, Value, WindowGeometry, WindowTarget, actions, observer};
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Default)]
pub(super) struct Undo {
    #[cfg(windows)]
    receipt: Option<native::Receipt>,
}
#[derive(PartialEq, Eq, Debug)]
pub(super) enum Effect {
    Restored,
    Refused,
}
impl Effect {
    pub(super) fn message(&self) -> &'static str {
        match self {
            Self::Refused => "无法证明最近编辑归属，未执行撤销。请根据实际读回重新定位。",
            Self::Restored => {
                "已对本次编辑执行一次定向撤销，并读回原值。旧快照失效，重新观察后再规划。"
            }
        }
    }
}
impl Undo {
    pub(super) fn prepare(&mut self, name: &str, args: &Value, before: Option<&Observation>) {
        if matches!(name, "observe" | "read_text") {
            return;
        }
        self.clear();
        #[cfg(windows)]
        if name == "ax_set_value"
            && let Some(obs) = before
        {
            self.receipt = native::Receipt::new(obs, args);
        }
    }
    pub(super) fn clear(&mut self) {
        #[cfg(windows)]
        {
            self.receipt = None;
        }
    }
    pub(super) async fn apply(
        &mut self,
        requested: usize,
        session: &actions::Session,
        obs: &mut Option<Observation>,
        sid: &mut u64,
        stop: &AtomicBool,
    ) -> Result<Effect, String> {
        #[cfg(windows)]
        if let Some(receipt) = self.receipt.take()
            && let Some(current) = obs.as_ref()
        {
            if !receipt.permits(current, requested) || stop.load(Ordering::SeqCst) {
                return Ok(Effect::Refused);
            }
            // Invalidate the address space before a possibly partial delivery.
            *obs = None;
            if !receipt.undo(stop) {
                return Err("撤销未能确认，已中止。请检查原窗口，勿重复撤销。".into());
            }
            let fresh = session
                .observe_target(receipt.target, None, None, false, None, stop)
                .await
                .map_err(|_| "撤销后无法读回原窗口，已停止，请核实。".to_owned())?;
            if !receipt.restored(&fresh) {
                return Err("撤销后的值未能与原值核对，已停止。".into());
            }
            *sid += 1;
            // Do not hand out new handles until Planner requests a fresh observation.
            return Ok(Effect::Restored);
        }
        Ok(Effect::Refused)
    }
}

#[cfg(windows)]
mod native {
    use super::*;
    use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::*;
    const EM_CANUNDO: u32 = 0xc6;
    const EM_GETPASSWORDCHAR: u32 = 0xd2;
    #[repr(C)]
    struct LastInput {
        size: u32,
        tick: u32,
    }
    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetLastInputInfo(data: *mut LastInput) -> i32;
    }
    fn input() -> Option<u32> {
        let mut event = LastInput {
            size: std::mem::size_of::<LastInput>() as u32,
            tick: 0,
        };
        (unsafe { GetLastInputInfo(&mut event) } != 0).then_some(event.tick)
    }
    fn send(hwnd: HWND, msg: u32, w: usize, l: isize) -> Option<usize> {
        let mut result = 0;
        let delivered = unsafe {
            SendMessageTimeoutW(
                hwnd,
                msg,
                WPARAM(w),
                LPARAM(l),
                SMTO_ABORTIFHUNG | SMTO_ERRORONEXIT,
                180,
                Some(&mut result),
            )
        };
        (delivered.0 != 0).then_some(result)
    }
    fn content(h: HWND) -> Option<String> {
        let count = send(h, WM_GETTEXTLENGTH, 0, 0)?;
        if count >= 120 {
            return None;
        }
        let mut text = [0u16; 121];
        let len = send(h, WM_GETTEXT, text.len(), text.as_mut_ptr() as isize)?;
        if len != count {
            return None;
        }
        String::from_utf16(text.get(..len)?).ok()
    }
    type Frame = (i32, i32, i32, i32);
    fn focused(target: WindowTarget, geo: WindowGeometry, frame: Frame) -> Option<HWND> {
        if target.is_desktop()
            || !crate::computer::platform::is_foreground(target)
            || crate::computer::platform::window_geometry(target).ok()? != geo
        {
            return None;
        }
        let win = HWND(target.id as *mut _);
        let mut info = GUITHREADINFO {
            cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        unsafe { GetGUIThreadInfo(0, &mut info) }.ok()?;
        let h = info.hwndFocus;
        let mut pid = 0;
        let mut name = [0u16; 80];
        let mut rect = RECT::default();
        unsafe {
            if h.is_invalid()
                || info.hwndActive != win
                || !IsChild(win, h).as_bool()
                || GetAncestor(h, GA_ROOT) != win
                || !IsWindowVisible(h).as_bool()
                || GetWindowThreadProcessId(h, Some(&mut pid)) == 0
                || i64::from(pid) != target.pid
            {
                return None;
            }
            let n = GetClassNameW(h, &mut name);
            if n != 4
                || !String::from_utf16_lossy(&name[..4]).eq_ignore_ascii_case("edit")
                || GetWindowLongW(h, GWL_STYLE) & (ES_PASSWORD | ES_READONLY) != 0
            {
                return None;
            }
            GetWindowRect(h, &mut rect).ok()?;
        }
        if send(h, EM_GETPASSWORDCHAR, 0, 0)? != 0 {
            return None;
        }
        let bounds = (
            f64::from(rect.left),
            f64::from(rect.top),
            f64::from(rect.right - rect.left),
            f64::from(rect.bottom - rect.top),
        );
        (crate::computer::screen_rect_to_norm(geo.rect, bounds)? == frame).then_some(h)
    }
    pub(super) struct Receipt {
        pub(super) target: WindowTarget,
        geom: WindowGeometry,
        child: isize,
        title: String,
        role: String,
        label: String,
        frame: Frame,
        original: String,
        written: String,
        input: u32,
        snapshot: u64,
        time: std::time::Instant,
    }
    impl Receipt {
        pub(super) fn new(o: &Observation, args: &Value) -> Option<Self> {
            let el = o
                .elements
                .iter()
                .find(|e| Some(e.id as u64) == args["ref_id"].as_u64())?;
            let written = args["value"].as_str()?;
            if o.window_title.trim().is_empty()
                || o.window_title.chars().count() >= 160
                || !matches!(
                    el.role.to_ascii_lowercase().as_str(),
                    "edit" | "textbox" | "textfield" | "text field"
                )
                || written == el.value
                || written.encode_utf16().count() >= 120
                || el.value.encode_utf16().count() >= 120
                || observer::sensitive(written)
                || observer::sensitive(&el.label)
                || observer::sensitive(&el.value)
            {
                return None;
            }
            let frame = el.frame?;
            let stamp = input()?;
            let h = focused(o.target, o.geometry, frame)?;
            // An existing undo entry might be coalesced with the next edit.
            if send(h, EM_CANUNDO, 0, 0)? != 0 || content(h)? != el.value || input()? != stamp {
                return None;
            }
            Some(Self {
                target: o.target,
                geom: o.geometry,
                child: h.0 as isize,
                title: o.window_title.clone(),
                role: el.role.clone(),
                label: el.label.clone(),
                frame,
                original: el.value.clone(),
                written: written.into(),
                snapshot: o.snapshot_id,
                input: stamp,
                time: std::time::Instant::now(),
            })
        }
        fn current(&self, o: &Observation, id: Option<usize>, expected: &str) -> bool {
            if self.target != o.target || self.geom != o.geometry || self.title != o.window_title {
                return false;
            }
            let mut rows = o.elements.iter().filter(|e| {
                e.role == self.role && e.label == self.label && e.frame == Some(self.frame)
            });
            rows.next()
                .is_some_and(|e| id.is_none_or(|i| i == e.id) && e.value == expected)
                && rows.next().is_none()
        }
        pub(super) fn permits(&self, o: &Observation, id: usize) -> bool {
            o.snapshot_id > self.snapshot
                && self.current(o, Some(id), &self.written)
                && self.time.elapsed().as_secs() < 15
                && self.owned().is_some()
        }
        fn owned(&self) -> Option<HWND> {
            let h = focused(self.target, self.geom, self.frame)?;
            if h.0 as isize != self.child
                || send(h, EM_CANUNDO, 0, 0)? == 0
                || content(h)? != self.written
                || input()? != self.input
            {
                return None;
            }
            Some(h)
        }
        pub(super) fn undo(&self, stop: &AtomicBool) -> bool {
            let Some(h) = self.owned() else { return false };
            !stop.load(Ordering::SeqCst)
                && send(h, WM_UNDO, 0, 0).is_some_and(|r| r != 0)
                && content(h).as_deref() == Some(self.original.as_str())
        }
        pub(super) fn restored(&self, o: &Observation) -> bool {
            self.current(o, None, &self.original) && input() == Some(self.input)
        }
    }
    #[test]
    fn recovery_never_accepts_a_different_control_or_an_old_snapshot() {
        let geom = WindowGeometry {
            rect: (0., 0., 500., 300.),
            scale: 1.,
        };
        let target = WindowTarget { pid: 123, id: 555 };
        let r = Receipt {
            target,
            geom,
            child: 99,
            title: "Note".into(),
            role: "Edit".into(),
            label: "Message".into(),
            frame: (1, 2, 3, 4),
            original: "old".into(),
            written: "new".into(),
            input: 0,
            snapshot: 3,
            time: std::time::Instant::now(),
        };
        let element = crate::computer::UiElement {
            id: 6,
            role: r.role.clone(),
            label: r.label.clone(),
            value: r.written.clone(),
            frame: Some(r.frame),
            actions: vec![],
            identity: Default::default(),
            path: vec![],
        };
        let mut o = Observation {
            target,
            snapshot_id: 3,
            app_name: "test".into(),
            window_title: r.title.clone(),
            geometry: geom,
            capture: Default::default(),
            elements: vec![element.clone()],
            image_data_url: None,
            driver_snapshot_id: None,
            diff_text: None,
            visible_text: String::new(),
        };
        assert!(r.current(&o, Some(6), "new"));
        assert!(!r.permits(&o, 6));
        o.snapshot_id = 4;
        assert!(!r.current(&o, Some(5), "new"));
        assert!(!r.current(&o, Some(6), "changed"));
        o.target.id += 1;
        assert!(!r.current(&o, Some(6), "new"));
        o.target = target;
        o.elements.push(element);
        assert!(!r.current(&o, Some(6), "new"));
    }
    #[test]
    fn local_edit_native_undo_roundtrip() {
        use windows::core::w;
        // Private hidden Edit created by this test; no user window, focus or keyboard.
        unsafe {
            let h = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("EDIT"),
                w!(""),
                WS_POPUP,
                0,
                0,
                150,
                35,
                None,
                None,
                None,
                None,
            )
            .unwrap();
            let before = send(h, EM_CANUNDO, 0, 0);
            let value = w!("temporary");
            SendMessageW(
                h,
                0xc2,
                Some(WPARAM(1)),
                Some(LPARAM(value.as_ptr() as isize)),
            );
            let changed = content(h);
            let available = send(h, EM_CANUNDO, 0, 0);
            let res = send(h, WM_UNDO, 0, 0);
            let restored = content(h);
            DestroyWindow(h).unwrap();
            assert_eq!(before, Some(0));
            assert_eq!(changed.as_deref(), Some("temporary"));
            assert!(available.is_some_and(|v| v != 0) && res.is_some_and(|v| v != 0));
            assert_eq!(restored.as_deref(), Some(""));
        }
    }
}
