//! Match only the two configured chords. RegisterHotKey stays installed as a
//! fallback if Windows refuses or removes the hook. No input history is kept.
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
    enum Trigger { Panel(bool), LiveEscape }
    struct Handler {
        keys: Vec<Binding>,
        tx: SyncSender<Trigger>,
        escape_down:bool,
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
            // During Director-only work no foreground execution lease has
            // registered Escape yet. Forward physical presses, never repeats.
            if ev.vkCode==27 {
                if h.escape_down {h.escape_down=!up;return Some(false)}
                if !up && crate::live::shell::BUSY.load(std::sync::atomic::Ordering::Acquire)
                    && modifiers().is_empty() && h.tx.try_send(Trigger::LiveEscape).is_ok() {
                    h.escape_down=true;
                    return Some(false)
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
                    if h.tx.try_send(Trigger::Panel(main)).is_err() {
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
        let keys: Vec<_> = short.into_iter().chain(main).collect();
        if keys.is_empty() {
            return (false, false);
        }
        let (tx, rx) = sync_channel(4);
        let (ready, wait) = sync_channel(1);
        if std::thread::Builder::new()
            .name("fairy-shortcuts".into())
            .spawn(move || unsafe {
                HANDLER.with(|s| *s.borrow_mut() = Some(Handler { keys, tx, escape_down:false }));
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
                        let Trigger::Panel(main)=trigger else {crate::live::shell::escape(&handle);return;};
                        crate::log!("hotkey: exclusive {}", if main { "main" } else { "quick" });
                        if main {
                            crate::on_main_hotkey(&handle)
                        } else {
                            crate::on_hotkey(&handle)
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
