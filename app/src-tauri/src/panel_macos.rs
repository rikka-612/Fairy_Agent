//! macOS: turn the Tauri window into a non-activating floating NSPanel (the Spotlight /
//! Raycast technique). Showing it never activates our app, so the user's app — even a
//! full-screen one — stays frontmost and no Space switch happens.

use objc2::runtime::{AnyClass, AnyObject, NSObject};
use objc2::{define_class, msg_send, sel, ClassType, MainThreadOnly};
use objc2_app_kit::{
    NSPanel, NSResponder, NSWindow, NSWindowCollectionBehavior, NSWindowStyleMask,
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

define_class!(
    // SAFETY: as above. The dock (the eye parked at the screen edge) is clickable but
    // must never take keyboard focus away from the app the user is working in.
    #[unsafe(super(NSPanel, NSWindow, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "RikkaAgentDockPanel"]
    struct RikkaDockPanel;

    impl RikkaDockPanel {
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key_window(&self) -> bool {
            false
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
    // No system fade when ordered in or out: every transition is drawn by the web
    // content, and a fading window showed the card see-through while it unfolded.
    win.setAnimationBehavior(objc2_app_kit::NSWindowAnimationBehavior::None);
    // Input-method candidate windows sit at the Dock level (kCGDockWindowLevel = 20);
    // stay just below them so the IME candidate bar is not hidden behind the panel.
    win.setLevel(19);
    win.setCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::FullScreenAuxiliary
            | NSWindowCollectionBehavior::IgnoresCycle,
    );
}

/// One-time conversion, call on the main thread right after the window is created.
pub fn convert(ns_window: *mut c_void) {
    convert_as(ns_window, RikkaPanel::class());
}

/// The same conversion for the dock window, whose panel never becomes key.
pub fn convert_dock(ns_window: *mut c_void) {
    convert_as(ns_window, RikkaDockPanel::class());
}

fn convert_as(ns_window: *mut c_void, class: &AnyClass) {
    let Some(win) = window(ns_window) else { return };
    unsafe {
        objc2::ffi::object_setClass(win as *const NSWindow as *mut AnyObject, class as *const AnyClass);
    }
    win.setStyleMask(win.styleMask() | NSWindowStyleMask::NonactivatingPanel);
    // Changing the style mask after creation does not update the window server's
    // "prevents activation" flag on its own; this private setter does (guarded).
    let responds: bool = unsafe { msg_send![win, respondsToSelector: sel!(_setPreventsActivation:)] };
    if responds {
        let _: () = unsafe { msg_send![win, _setPreventsActivation: true] };
    }
    win.setHidesOnDeactivate(false);
    win.setAcceptsMouseMovedEvents(true);
    let panel: &NSPanel = unsafe { &*(win as *const NSWindow as *const NSPanel) };
    panel.setFloatingPanel(true);
    panel.setBecomesKeyOnlyIfNeeded(false);
    apply_floating(win);
}

/// Bring the panel up as the key window without activating the app.
pub fn set_alpha(ns_window: *mut c_void, alpha: f64) {
    if let Some(win) = window(ns_window) {
        win.setAlphaValue(alpha);
    }
}

pub fn show(ns_window: *mut c_void) {
    let Some(win) = window(ns_window) else { return };
    apply_floating(win);
    win.orderFrontRegardless();
    win.makeKeyWindow();
}

/// Move and resize in one `setFrame:` so no frame is ever drawn with the new size at
/// the old position (two Tauri calls showed the content jumping sideways for a frame).
/// `x`/`y` are Tauri's physical top-left coordinates, `w`/`h` are points.
pub fn set_frame(ns_window: *mut c_void, x: i32, y: i32, w: f64, h: f64) {
    let (Some(win), Some(mtm)) = (window(ns_window), MainThreadMarker::new()) else { return };
    let scale = win.backingScaleFactor();
    // Cocoa's global origin is the primary screen's bottom-left corner, y up.
    let primary_h = objc2_app_kit::NSScreen::screens(mtm).firstObject().map(|s| s.frame().size.height);
    let Some(primary_h) = primary_h else { return };
    let (left, top) = (x as f64 / scale, y as f64 / scale);
    let rect = NSRect::new(NSPoint::new(left, primary_h - top - h), NSSize::new(w, h));
    win.setFrame_display(rect, true);
}

/// Move, resize, and immediately sync the primary blur view in one main-thread turn so
/// `NSWindow` and `NSVisualEffectView` never paint out of sync while dragging to resize.
pub fn set_frame_and_blur(ns_window: *mut c_void, x: i32, y: i32, w: f64, h: f64, region: Region) {
    let (Some(win), Some(mtm)) = (window(ns_window), MainThreadMarker::new()) else { return };
    let scale = win.backingScaleFactor();
    let Some(primary_h) = objc2_app_kit::NSScreen::screens(mtm).firstObject().map(|s| s.frame().size.height) else {
        return;
    };
    let (left, top) = (x as f64 / scale, y as f64 / scale);
    let rect = NSRect::new(NSPoint::new(left, primary_h - top - h), NSSize::new(w, h));
    win.setFrame_display(rect, false);
    set_regions(ns_window, &[region], 0.0);
    win.displayIfNeeded();
}

/// Move a window so its top-left corner is at Tauri's physical (x, y); size unchanged.
pub fn set_top_left(ns_window: *mut c_void, x: i32, y: i32) {
    let (Some(win), Some(mtm)) = (window(ns_window), MainThreadMarker::new()) else { return };
    let scale = win.backingScaleFactor();
    let Some(primary_h) = objc2_app_kit::NSScreen::screens(mtm).firstObject().map(|s| s.frame().size.height) else {
        return;
    };
    win.setFrameTopLeftPoint(NSPoint::new(x as f64 / scale, primary_h - y as f64 / scale));
}

/// Bring a panel up without making it key (the dock).
pub fn show_passive(ns_window: *mut c_void) {
    let Some(win) = window(ns_window) else { return };
    apply_floating(win);
    win.orderFrontRegardless();
}

pub fn hide(ns_window: *mut c_void) {
    if let Some(win) = window(ns_window) {
        win.orderOut(None);
    }
}


// ---------- native blur ("vibrancy") under the translucent web surfaces ----------

use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2_app_kit::{
    NSAnimatablePropertyContainer, NSAnimationContext, NSAutoresizingMaskOptions, NSVisualEffectBlendingMode,
    NSVisualEffectMaterial, NSVisualEffectState, NSVisualEffectView, NSWindowOrderingMode,
};
use objc2_foundation::{NSPoint, NSRect, NSSize};
use objc2_quartz_core::{kCACornerCurveContinuous, CAMediaTimingFunction};
use std::cell::RefCell;

/// A rounded rectangle in window points, origin top-left (web coordinates).
#[derive(Clone, Copy, PartialEq)]
pub struct Region {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub r: f64,
}

thread_local! {
    // Main-thread only: AppKit views plus the region each currently shows.
    static BLURS: RefCell<Vec<(Retained<NSVisualEffectView>, Option<Region>)>> = const { RefCell::new(Vec::new()) };
}

fn new_blur(mtm: MainThreadMarker) -> Retained<NSVisualEffectView> {
    let v = NSVisualEffectView::initWithFrame(NSVisualEffectView::alloc(mtm), NSRect::ZERO);
    v.setMaterial(NSVisualEffectMaterial::Popover);
    v.setBlendingMode(NSVisualEffectBlendingMode::BehindWindow);
    // Our app is never active (non-activating panel), so force the active look.
    v.setState(NSVisualEffectState::Active);
    v.setWantsLayer(true);
    // Keep top-anchored when the window grows or shrinks downward (e.g. ↓ history drawer),
    // since unflipped Cocoa coordinates measure origin.y from the bottom edge.
    v.setAutoresizingMask(NSAutoresizingMaskOptions::ViewMinYMargin);
    if let Some(layer) = v.layer() {
        layer.setMasksToBounds(true);
        layer.setCornerCurve(unsafe { kCACornerCurveContinuous }); // Apple's squircle corners
    }
    v.setAlphaValue(0.0);
    v
}

/// Show native blur exactly under `regions`, fading views in/out over `fade_ms`.
/// Must run on the main thread.
pub fn set_regions(ns_window: *mut c_void, regions: &[Region], fade_ms: f64) {
    let (Some(win), Some(mtm)) = (window(ns_window), MainThreadMarker::new()) else { return };
    let Some(content) = win.contentView() else { return };
    let height = content.bounds().size.height;
    let flipped = content.isFlipped();
    BLURS.with(|cell| {
        let mut blurs = cell.borrow_mut();
        while blurs.len() < regions.len() {
            let v = new_blur(mtm);
            // Below every existing subview, i.e. underneath the transparent webview.
            content.addSubview_positioned_relativeTo(&v, NSWindowOrderingMode::Below, None);
            blurs.push((v, None));
        }
        // Reposition outside the animation group so frames jump instead of sliding.
        // Only restart the fade from transparent when a view appears from hidden or jumps
        // to a different origin (e.g. pill → card); in-place resizes (same x/y) and
        // instant updates (fade_ms <= 0) keep their current alpha so dragging never flashes.
        for (i, (view, current)) in blurs.iter_mut().enumerate() {
            if let Some(r) = regions.get(i).copied() {
                let y = if flipped { r.y } else { height - r.y - r.h };
                let target = NSRect::new(NSPoint::new(r.x, y), NSSize::new(r.w, r.h));
                if *current != Some(r) {
                    let same_origin = current.is_some_and(|p| p.x == r.x && p.y == r.y);
                    if fade_ms > 0.0 && !same_origin {
                        view.setAlphaValue(0.0);
                    }
                    view.setFrame(target);
                    if let Some(layer) = view.layer() {
                        layer.setCornerRadius(r.r);
                    }
                } else if view.frame() != target {
                    view.setFrame(target);
                }
            }
        }
        if fade_ms <= 0.0 {
            for (i, (view, current)) in blurs.iter_mut().enumerate() {
                let region = regions.get(i).copied();
                view.setAlphaValue(if region.is_some() { 1.0 } else { 0.0 });
                *current = region;
            }
            return;
        }
        NSAnimationContext::beginGrouping();
        let ctx = NSAnimationContext::currentContext();
        ctx.setDuration(fade_ms / 1000.0);
        ctx.setTimingFunction(Some(&CAMediaTimingFunction::functionWithControlPoints(0.32, 0.72, 0.0, 1.0)));
        for (i, (view, current)) in blurs.iter_mut().enumerate() {
            let region = regions.get(i).copied();
            view.animator().setAlphaValue(if region.is_some() { 1.0 } else { 0.0 });
            *current = region;
        }
        NSAnimationContext::endGrouping();
    });
}
