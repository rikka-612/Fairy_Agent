//! Match the configured chords and Live shortcuts. RegisterHotKey stays installed as a
//! fallback if Windows refuses or removes the hook.
use tauri_plugin_global_shortcut::{Code, Modifiers, Shortcut};

#[derive(Clone, Copy)]
struct Binding {
    vk: u32,
    mods: Modifiers,
    main: bool,
    down: bool,
}

fn virtual_key(code: Code) -> Option<u32> {
    use Code::*;
    Some(match code {
        Space => 0x20,
        Tab => 9,
        Enter => 13,
        Escape => 27,
        Backspace => 8,
        PageUp => 33,
        PageDown => 34,
        End => 35,
        Home => 36,
        ArrowLeft => 37,
        ArrowUp => 38,
        ArrowRight => 39,
        ArrowDown => 40,
        Insert => 45,
        Delete => 46,
        PrintScreen => 44,
        Pause => 19,
        Semicolon => 0xba,
        Equal => 0xbb,
        Comma => 0xbc,
        Minus => 0xbd,
        Period => 0xbe,
        Slash => 0xbf,
        Backquote => 0xc0,
        BracketLeft => 0xdb,
        Backslash => 0xdc,
        BracketRight => 0xdd,
        Quote => 0xde,
        NumpadAdd => 107,
        NumpadSubtract => 109,
        NumpadMultiply => 106,
        NumpadDivide => 111,
        NumpadDecimal => 110,
        _ => {
            // Resolve the key once at startup. Do not assume enum discriminants.
            let name = format!("{code:?}");
            match name.as_bytes() {
                [b'K', b'e', b'y', k @ b'A'..=b'Z']
                | [b'D', b'i', b'g', b'i', b't', k @ b'0'..=b'9'] => u32::from(*k),
                [b'N', b'u', b'm', b'p', b'a', b'd', k @ b'0'..=b'9'] => 96 + u32::from(*k - b'0'),
                _ => {
                    111 + name
                        .strip_prefix('F')?
                        .parse::<u32>()
                        .ok()
                        .filter(|n| (1..=24).contains(n))?
                }
            }
        }
    })
}

impl Binding {
    fn new(h: Shortcut, main: bool) -> Option<Self> {
        if h.mods.is_empty() {
            return None;
        }
        Some(Self {
            vk: virtual_key(h.key)?,
            mods: h.mods,
            main,
            down: false,
        })
    }
}

#[derive(Debug, PartialEq)]
enum Action {
    Pass,
    Eat,
    Trigger(bool),
}

fn route(bindings: &mut [Binding], vk: u32, up: bool, mods: Modifiers) -> Action {
    // Key-up and auto-repeat belong to the original chord, even if Alt was
    // released first or Shift changed while Space was down.
    if let Some(b) = bindings.iter_mut().find(|b| b.vk == vk && b.down) {
        b.down = !up;
        return Action::Eat;
    }
    if !up && let Some(b) = bindings.iter_mut().find(|b| b.vk == vk && b.mods == mods) {
        b.down = true;
        return Action::Trigger(b.main);
    }
    Action::Pass
}

#[derive(Default)]
struct LiveEscape {
    #[cfg(windows)]
    down: Option<bool>,
    first: Option<(u64, u32)>,
}

impl LiveEscape {
    fn press(&mut self, session: u64, time: u32) -> bool {
        if let Some((id, at)) = self.first.take()
            && id == session
            && time.wrapping_sub(at) < 550
        {
            return true;
        }
        self.first = Some((session, time));
        false
    }
}

#[cfg(windows)]
pub use native::install;
#[cfg(windows)]
mod native {
    use super::*;
    use std::cell::RefCell;
    use std::sync::mpsc::{SyncSender, sync_channel};
    use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::*;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetAsyncKeyState(vk: i32) -> i16;
        fn keybd_event(vk: u8, scan: u8, flags: u32, extra: usize);
    }
    enum Trigger {
        Panel(bool),
        AltSpace,
        AltUp,
        LiveEscape,
        ExitLive(u64),
    }
    struct Handler {
        keys: Vec<Binding>,
        tx: SyncSender<Trigger>,
        escape: LiveEscape,
        alt_space: bool,
    }
    thread_local! { static HANDLER:RefCell<Option<Handler>>=const {RefCell::new(None)}; }

    fn modifiers() -> Modifiers {
        let held = |k| unsafe { GetAsyncKeyState(k) < 0 };
        let mut m = Modifiers::empty();
        m.set(Modifiers::ALT, held(0x12));
        m.set(Modifiers::SHIFT, held(0x10));
        m.set(Modifiers::CONTROL, held(0x11));
        m.set(Modifiers::SUPER, held(0x5b) || held(0x5c));
        m
    }

    unsafe extern "system" fn callback(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
        let next = || unsafe { CallNextHookEx(None, code, w, l) };
        if code != 0 {
            return next();
        }
        let ev = unsafe { &*(l.0 as *const KBDLLHOOKSTRUCT) };
        if ev.flags.contains(LLKHF_INJECTED) {
            return next();
        }
        let up = ev.flags.contains(LLKHF_UP);
        let result = HANDLER.with(|state| {
            let mut state = state.try_borrow_mut().ok()?;
            let h = state.as_mut()?;
            if up && matches!(ev.vkCode, 0x12 | 0xa4 | 0xa5) && h.alt_space {
                h.alt_space = false;
                let _ = h.tx.try_send(Trigger::AltUp);
            }
            if ev.vkCode == 27 {
                use crate::live::shell::{ACTIVE_SESSION, BUSY};
                use std::sync::atomic::Ordering;
                let esc = &mut h.escape;
                if let Some(consumed) = esc.down {
                    if up {
                        esc.down = None;
                    }
                    return consumed.then_some(false);
                }
                let session = ACTIVE_SESSION.load(Ordering::Acquire);
                if !up && session != 0 && modifiers().is_empty() {
                    // Leave the first Esc with the foreground app when Live is idle.
                    let consumed = if esc.press(session, ev.time) {
                        h.tx.try_send(Trigger::ExitLive(session)).is_ok()
                    } else {
                        BUSY.load(Ordering::Acquire) && h.tx.try_send(Trigger::LiveEscape).is_ok()
                    };
                    esc.down = Some(consumed);
                    return consumed.then_some(false);
                }
            }
            if !h.keys.iter().any(|b| b.vk == ev.vkCode) {
                return None;
            }
            let mods = modifiers();
            match route(&mut h.keys, ev.vkCode, up, mods) {
                Action::Pass => None,
                Action::Eat => Some(false),
                Action::Trigger(main) => {
                    let trigger = if ev.vkCode == 0x20 && mods == Modifiers::ALT {
                        h.alt_space = true;
                        Trigger::AltSpace
                    } else {
                        Trigger::Panel(main)
                    };
                    if h.tx.try_send(trigger).is_err() {
                        for b in &mut h.keys {
                            if b.vk == ev.vkCode {
                                b.down = false
                            }
                        }
                        return None;
                    }
                    Some(mods.intersects(Modifiers::ALT | Modifiers::SUPER))
                }
            }
        });
        let Some(mask) = result else { return next() };
        if mask {
            // The foreground app already saw Alt-down. A nonprinting unassigned
            // VK marks Alt as used, so releasing it won't activate its menu.
            unsafe {
                keybd_event(0xe8, 0, 0, 0);
                keybd_event(0xe8, 0, 2, 0);
            }
        }
        LRESULT(1)
    }

    pub fn install(
        app: tauri::AppHandle,
        short: Option<Shortcut>,
        main: Option<Shortcut>,
    ) -> (bool, bool) {
        let short = short
            .filter(|h| Some(h.id()) != main.map(|m| m.id()))
            .and_then(|h| Binding::new(h, false));
        let main = main.and_then(|h| Binding::new(h, true));
        let supported = (short.is_some(), main.is_some());
        let mut keys: Vec<_> = short.into_iter().chain(main).collect();
        if !keys
            .iter()
            .any(|b| b.vk == 0x20 && b.mods == Modifiers::ALT)
        {
            keys.push(Binding::new(crate::live::shell::shortcut(), false).unwrap());
        }
        let (tx, rx) = sync_channel(4);
        let (ready, wait) = sync_channel(1);
        if std::thread::Builder::new()
            .name("fairy-shortcuts".into())
            .spawn(move || unsafe {
                HANDLER.with(|s| {
                    *s.borrow_mut() = Some(Handler {
                        keys,
                        tx,
                        escape: LiveEscape::default(),
                        alt_space: false,
                    })
                });
                let hook = match SetWindowsHookExW(WH_KEYBOARD_LL, Some(callback), None, 0) {
                    Ok(h) => h,
                    Err(e) => {
                        crate::log!("hotkey: using standard registration ({e})");
                        return;
                    }
                };
                if ready.send(()).is_ok() {
                    let mut msg = MSG::default();
                    while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                        let _ = DispatchMessageW(&msg);
                    }
                }
                let _ = UnhookWindowsHookEx(hook);
            })
            .is_err()
            || wait
                .recv_timeout(std::time::Duration::from_secs(2))
                .is_err()
        {
            return (false, false);
        }
        std::thread::spawn(move || {
            while let Ok(trigger) = rx.recv() {
                let handle = app.clone();
                if app
                    .run_on_main_thread(move || {
                        use crate::live::shell;
                        match trigger {
                            Trigger::AltSpace => shell::alt_space(&handle),
                            Trigger::AltUp => shell::single_space(&handle, None),
                            Trigger::LiveEscape => {
                                shell::escape(&handle);
                            }
                            Trigger::ExitLive(session) => {
                                let _ = crate::live::live_close(handle, session);
                            }
                            Trigger::Panel(true) => crate::on_main_hotkey(&handle),
                            Trigger::Panel(false) => crate::on_hotkey(&handle),
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        });
        crate::log!(
            "hotkey: exclusive ready quick={} main={}",
            supported.0,
            supported.1
        );
        supported
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn double_escape_needs_two_presses_in_the_same_live_session() {
        let mut esc = LiveEscape::default();
        assert!(!esc.press(1, 100));
        assert!(!esc.press(1, 800));
        assert!(!esc.press(2, 900));
        assert!(esc.press(2, 1010));
        assert!(!esc.press(2, 1100));
    }

    #[test]
    fn holding_alt_space_does_not_count_as_a_second_press() {
        let mut keys = [Binding::new(crate::live::shell::shortcut(), false).unwrap()];
        let alt = Modifiers::ALT;
        assert_eq!(route(&mut keys, 32, false, alt), Action::Trigger(false));
        assert_eq!(route(&mut keys, 32, false, alt), Action::Eat);
        assert_eq!(route(&mut keys, 32, true, alt), Action::Eat);
        assert_eq!(route(&mut keys, 32, false, alt), Action::Trigger(false));
    }

    #[test]
    fn exact_shortcuts_only() {
        let mut keys = [
            Binding::new("Alt+Space".parse().unwrap(), false).unwrap(),
            Binding::new("Shift+Alt+Space".parse().unwrap(), true).unwrap(),
        ];
        let alt = Modifiers::ALT;
        for (vk, m) in [
            (32, Modifiers::empty()),
            (9, alt),
            (0x73, alt),
            (18, alt),
            (32, alt | Modifiers::CONTROL),
        ] {
            assert_eq!(route(&mut keys, vk, false, m), Action::Pass);
        }
        assert_eq!(route(&mut keys, 32, false, alt), Action::Trigger(false));
        assert_eq!(
            route(&mut keys, 32, false, alt | Modifiers::SHIFT),
            Action::Eat
        );
        assert_eq!(route(&mut keys, 32, true, Modifiers::empty()), Action::Eat);
        assert_eq!(
            route(&mut keys, 32, false, alt | Modifiers::SHIFT),
            Action::Trigger(true)
        );
        assert_eq!(route(&mut keys, 32, true, alt), Action::Eat);
        assert_eq!(route(&mut keys, 32, true, alt), Action::Pass);
    }
    #[test]
    fn configured_custom_keys() {
        let mut keys = [Binding::new("Ctrl+Shift+K".parse().unwrap(), false).unwrap()];
        assert_eq!(
            route(&mut keys, 75, false, Modifiers::CONTROL | Modifiers::SHIFT),
            Action::Trigger(false)
        );
        assert_eq!(virtual_key(Code::F12), Some(123));
        assert_eq!(virtual_key(Code::Digit7), Some(55));
    }
}
