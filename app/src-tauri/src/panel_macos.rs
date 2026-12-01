//! macOS: turn the Tauri window into a non-activating floating NSPanel (the Spotlight /
//! Raycast technique). Showing it never activates our app, so the user's app — even a
//! full-screen one — stays frontmost and no Space switch happens.

use objc2::runtime::{AnyClass, AnyObject, NSObject};
use objc2::{define_class, msg_send, sel, ClassType, MainThreadOnly};
use objc2_app_kit::{
    NSPanel, NSResponder, NSStatusWindowLevel, NSWindow, NSWindowCollectionBehavior, NSWindowStyleMask,
};
use std::ffi::c_void;

define_class!(
    // SAFETY: NSPanel may be subclassed; we only override two BOOL getters.
    #[unsafe(super(NSPanel, NSWindow, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "RikkaAgentPanel"]
    struct RikkaPanel;

    impl RikkaPanel {
        /// Borderless panels refuse key status by default; we need it to type.
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key_window(&self) -> bool {
            true
        }

        #[unsafe(method(canBecomeMainWindow))]
        fn can_become_main_window(&self) -> bool {
            false
        }
    }
);

fn window<'a>(ns_window: *mut c_void) -> Option<&'a NSWindow> {
    (!ns_window.is_null()).then(|| unsafe { &*(ns_window as *const NSWindow) })
}

/// Level and Space behaviour; re-applied before every show because AppKit can reset them.
fn apply_floating(win: &NSWindow) {
    win.setLevel(NSStatusWindowLevel);
    win.setCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::FullScreenAuxiliary
            | NSWindowCollectionBehavior::IgnoresCycle,
    );
}

/// One-time conversion, call on the main thread right after the window is created.
pub fn convert(ns_window: *mut c_void) {
    let Some(win) = window(ns_window) else { return };
    unsafe {
        objc2::ffi::object_setClass(
            win as *const NSWindow as *mut AnyObject,
            RikkaPanel::class() as *const AnyClass,
        );
    }
    win.setStyleMask(win.styleMask() | NSWindowStyleMask::NonactivatingPanel);
    // Changing the style mask after creation does not update the window server's
    // "prevents activation" flag on its own; this private setter does (guarded).
    let responds: bool = unsafe { msg_send![win, respondsToSelector: sel!(_setPreventsActivation:)] };
    if responds {
        let _: () = unsafe { msg_send![win, _setPreventsActivation: true] };
    }
    win.setHidesOnDeactivate(false);
    let panel: &NSPanel = unsafe { &*(win as *const NSWindow as *const NSPanel) };
    panel.setFloatingPanel(true);
    panel.setBecomesKeyOnlyIfNeeded(false);
    apply_floating(win);
}

/// Bring the panel up as the key window without activating the app.
pub fn show(ns_window: *mut c_void) {
    let Some(win) = window(ns_window) else { return };
    apply_floating(win);
    win.orderFrontRegardless();
    win.makeKeyWindow();
}

pub fn hide(ns_window: *mut c_void) {
    if let Some(win) = window(ns_window) {
        win.orderOut(None);
    }
}

