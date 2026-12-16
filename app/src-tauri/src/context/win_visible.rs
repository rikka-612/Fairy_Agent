//! Find render surfaces through Win32 relationships, never by process name,
//! title or proximity to unrelated windows.
use image::{DynamicImage, GenericImageView};

#[derive(Clone, Copy)]
enum Link {
    Contained,
    Native,
    Paired,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Viewport {
    pub raw: isize,
    pid: u32,
    frame: (u32, u32),
    pub offset: Option<(i64, i64)>,
    width: u32,
    height: u32,
}

impl Viewport {
    fn new(raw: isize, pid: u32, surface_pid: u32, frame: [i32; 4], surface: [i32; 4], link: Link) -> Option<Self> {
        if raw == 0 || pid == 0 || surface_pid != pid { return None; }
        let [l, t, r, b] = frame;
        let [left, top, right, bottom] = surface;
        if l >= r || t >= b || left >= right || top >= bottom { return None; }
        let (fw, fh) = (r.checked_sub(l)? as u32, b.checked_sub(t)? as u32);
        let width = right.checked_sub(left)? as u32;
        let height = bottom.checked_sub(top)? as u32;
        let contained = left >= l && top >= t && right <= r && bottom <= b;
        let dominant = u64::from(width) * u64::from(height) * 2 >= u64::from(fw) * u64::from(fh);
        // Restoring can leave a native renderer at its old size. Maximizing
        // straight from minimized can leave a tightly paired view off-screen.
        let aligned = contained && dominant;
        if !aligned {
            match link {
                Link::Contained => return None,
                Link::Native => {
                    let w = r.min(right).saturating_sub(l.max(left)).max(0) as u32;
                    let h = b.min(bottom).saturating_sub(t.max(top)).max(0) as u32;
                    if w < fw.max(width).div_ceil(4) || h < fh.max(height).div_ceil(4) { return None; }
                }
                Link::Paired => {}
            }
        }
        let offset = aligned.then(|| (i64::from(left - l), i64::from(top - t)));
        Some(Self { raw, pid, frame: (fw, fh), offset, width, height })
    }

    /// Native child views can extend a few pixels past the parent. Keep the
    /// true origin so imageops clips the overhang without shifting the image.
    fn child(raw: isize, pid: u32, child_pid: u32, frame: [i32; 4], rect: [i32; 4]) -> Option<Self> {
        let [l, t, r, b] = frame;
        let [x, y, right, bottom] = rect;
        let clipped = [l.max(x), t.max(y), r.min(right), b.min(bottom)];
        if !covers_surface(clipped, rect) { return None; }
        let mut view = Self::new(raw, pid, child_pid, frame, clipped, Link::Contained)?;
        view.offset = Some((i64::from(x) - i64::from(l), i64::from(y) - i64::from(t)));
        view.width = x.abs_diff(right);
        view.height = y.abs_diff(bottom);
        Some(view)
    }

    /// Check the hole inside the frame, not the center of the entire window:
    /// a small window can have enough toolbar pixels to pass a whole-frame test.
    pub fn missing(self, frame: &DynamicImage) -> bool {
        if super::screen::blank_viewport(frame) { return true; }
        if frame.dimensions() != self.frame { return false; }
        let Some((x, y)) = self.offset else { return false };
        let width = (x + i64::from(self.width)).min(i64::from(frame.width())) - x.max(0);
        let height = (y + i64::from(self.height)).min(i64::from(frame.height())) - y.max(0);
        super::screen::blank_viewport(&*frame.view(x.max(0) as u32, y.max(0) as u32, width as u32, height as u32))
    }

    pub fn insert(self, frame: &mut DynamicImage, surface: &DynamicImage) -> bool {
        if frame.dimensions() != self.frame || surface.dimensions() != (self.width, self.height) {
            return false;
        }
        let Some((x, y)) = self.offset else { return false };
        image::imageops::replace(frame, surface, x, y);
        true
    }
}

// A small border or DPI rounding difference does not disqualify a native view.
// This is evidence of a relationship only. Pixel placement still uses exact sizes.
fn covers_surface(surface: [i32; 4], child: [i32; 4]) -> bool {
    let [l, t, r, b] = surface;
    let tolerance = (l.abs_diff(r).min(t.abs_diff(b)) / 50).clamp(2, 16);
    surface.into_iter().zip(child).all(|(a, b)| a.abs_diff(b) <= tolerance)
}

#[cfg(windows)]
pub(super) use discovery::renderers;

#[cfg(windows)]
mod discovery {
    use super::{Link, Viewport, covers_surface};
    use super::super::win::{capture_allowed, window_pid};
    use windows::Win32::Foundation::{HWND, LPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumChildWindows, EnumWindows, GetWindow, GetWindowInfo, IsIconic, IsWindowVisible,
        GetWindowThreadProcessId, IsZoomed, GW_OWNER, WINDOWINFO, WS_CAPTION, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    };

    fn info(hwnd: HWND) -> Option<([i32; 4], u32, u32)> {
        let mut info = WINDOWINFO { cbSize: std::mem::size_of::<WINDOWINFO>() as u32, ..Default::default() };
        unsafe {
            if IsIconic(hwnd).as_bool() || !IsWindowVisible(hwnd).as_bool() { return None; }
            GetWindowInfo(hwnd, &mut info).ok()?;
        }
        let r = info.rcWindow;
        Some(([r.left, r.top, r.right, r.bottom], info.dwExStyle.0, info.dwStyle.0))
    }

    // Both enumeration APIs invoke the callback synchronously. EnumChildWindows
    // walks all descendants, including a native viewport behind a layout wrapper.
    fn enumerate(parent: Option<HWND>) -> Vec<HWND> {
        unsafe extern "system" fn visit(hwnd: HWND, data: LPARAM) -> windows::core::BOOL {
            unsafe { (&mut *(data.0 as *mut Vec<HWND>)).push(hwnd) };
            true.into()
        }
        let mut handles = Vec::new();
        let data = LPARAM((&raw mut handles) as isize);
        unsafe {
            if parent.is_some() {
                let _ = EnumChildWindows(parent, Some(visit), data);
            } else {
                let _ = EnumWindows(Some(visit), data);
            }
        }
        handles
    }

    pub(in super::super) fn renderers(hwnd: HWND, expand: bool, log: bool) -> Vec<Viewport> {
        let Some((frame, ex, _)) = info(hwnd) else {
            if log { crate::log!("screenshot: discovery skipped, window hidden or invalid"); }
            return Vec::new();
        };
        let pid = window_pid(hwnd);
        let owner = unsafe { GetWindow(hwnd, GW_OWNER) }.ok();
        let mut views = Vec::new();
        let mut owner_state = "none";
        if let Some(other) = owner {
            owner_state = "hidden, protected or different process";
            if window_pid(other) == pid && capture_allowed(other)
                && let Some((rect, style, flags)) = info(other)
            {
                let layered = ex & WS_EX_LAYERED.0 != 0;
                let passive = style & WS_EX_NOACTIVATE.0 != 0;
                let linked = (layered && passive) || expand;
                let native = linked.then(|| enumerate(Some(other)).into_iter().find_map(|child| {
                    if window_pid(child) != pid { return None; }
                    let (r, _, _) = info(child)?;
                    covers_surface(rect, r).then_some((child, r))
                })).flatten();
                owner_state = "no render surface";
                if linked && (passive || native.is_some()) {
                    let link = match native {
                        Some((child, _)) if layered && passive && unsafe { IsZoomed(hwnd) }.as_bool() && {
                            let thread = |h| unsafe { GetWindowThreadProcessId(h, None) };
                            let tid = thread(hwnd);
                            tid != 0 && tid == thread(other) && tid == thread(child)
                        } => Link::Paired,
                        Some(_) if passive || (layered && flags & WS_CAPTION.0 == 0) => Link::Native,
                        _ => Link::Contained,
                    };
                    owner_state = "geometry";
                    if let Some(v) = Viewport::new(other.0 as isize, pid, window_pid(other), frame, rect, link) {
                        views.push(v);
                        owner_state = "accepted";
                        if expand && let Some((child, r)) = native
                            && let Some(v) = Viewport::new(child.0 as isize, pid, window_pid(child), frame, r, link)
                        {
                            views.push(v);
                        }
                    }
                }
            }
        }

        let (mut children, mut owned) = (0, 0);
        if expand {
            // An owned dialog is not a renderer. Only consider passive,
            // borderless overlays directly attached to this particular frame.
            for other in enumerate(None) {
                if window_pid(other) != pid || unsafe { GetWindow(other, GW_OWNER) }.ok() != Some(hwnd) { continue; }
                owned += 1;
                let Some((rect, style, flags)) = info(other) else { continue };
                if style & WS_EX_NOACTIVATE.0 == 0 || flags & WS_CAPTION.0 != 0 { continue; }
                if let Some(v) = Viewport::new(other.0 as isize, pid, window_pid(other), frame, rect, Link::Contained) {
                    views.push(v);
                }
            }
            for child in enumerate(Some(hwnd)) {
                let child_pid = window_pid(child);
                if child_pid != pid { continue; }
                let Some((rect, _, _)) = info(child) else { continue };
                children += 1;
                if let Some(v) = Viewport::child(child.0 as isize, pid, child_pid, frame, rect) {
                    views.push(v);
                }
            }
        }
        if log {
            crate::log!("screenshot: discovery ex=0x{ex:X} owner={owner_state} owned={owned} visible_children={children} candidates={}", views.len());
        }
        views
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgba, RgbaImage};

    #[test]
    fn native_child_overhang_is_clipped_at_the_parent_edge() {
        let v = Viewport::child(5, 8, 8, [0, 0, 1920, 1040], [-1, 116, 1919, 1023]).unwrap();
        assert_eq!(v.offset, Some((-1, 116)));
        let mut frame = DynamicImage::new_rgba8(1920, 1040);
        let surface = DynamicImage::ImageRgba8(RgbaImage::from_fn(1920, 907, |x, _| {
            Rgba([x as u8, 100, 200, 255])
        }));
        assert!(v.insert(&mut frame, &surface));
        assert_eq!(frame.get_pixel(0, 116), surface.get_pixel(1, 0));
        assert_eq!(frame.get_pixel(1919, 116).0, [0; 4]);
        assert!(!v.missing(&frame));
        assert!(Viewport::child(5, 8, 8, [0, 0, 1920, 1040], [-90, 116, 1919, 1023]).is_none());
    }

    #[test]
    fn high_dpi_viewport_can_be_behind_an_unrelated_first_child() {
        let frame = [-3200, 0, 0, 1908];
        let rect = [-3176, 204, -24, 1798];
        let children = [[-3100, 220, -3000, 280], [-3174, 206, -25, 1797]];
        assert!(!covers_surface(rect, children[0]));
        assert!(children.into_iter().any(|r| covers_surface(rect, r)));
        let v = Viewport::new(5, 8, 8, frame, rect, Link::Contained).unwrap();
        assert_eq!(v.offset, Some((24, 204)));
        assert!(v.missing(&DynamicImage::new_rgba8(3200, 1908)));
    }

    #[test]
    fn toolbar_near_the_viewport_edge_cannot_hide_a_blank_frame() {
        let v = Viewport::new(5, 8, 8, [0, 0, 400, 300], [0, 0, 400, 200], Link::Contained).unwrap();
        let frame = DynamicImage::ImageRgba8(RgbaImage::from_fn(400, 300, |_, y| {
            Rgba([if y < 54 { 120 } else { 0 }, 0, 0, 255])
        }));
        assert!(super::super::screen::blank_viewport(&frame));
        assert!(!super::super::screen::blank_viewport(&*frame.view(0, 0, 400, 200)));
        assert!(v.missing(&frame));
    }

    #[test]
    fn detects_the_transparent_hole_and_preserves_the_frame() {
        // Offset on a secondary monitor. The ribbon intersects the usual
        // center sample, even though the actual drawing area is entirely black.
        let v = Viewport::new(10, 2, 2, [-700, 50, -300, 350], [-690, 126, -310, 314], Link::Contained).unwrap();
        let mut frame = DynamicImage::ImageRgba8(RgbaImage::from_fn(400, 300, |x, y| {
            let ink = if (10..390).contains(&x) && (76..264).contains(&y) { 0 } else { 190 };
            Rgba([ink, ink, ink, 255])
        }));
        assert!(!super::super::screen::blank_viewport(&frame));
        assert!(v.missing(&frame));
        let surface = DynamicImage::ImageRgba8(RgbaImage::from_pixel(380, 188, Rgba([30, 70, 90, 255])));
        assert!(v.insert(&mut frame, &surface));
        assert_eq!(frame.get_pixel(10, 76), surface.get_pixel(0, 0));
        assert_eq!(frame.get_pixel(389, 263), surface.get_pixel(379, 187));
        assert_eq!(frame.get_pixel(10, 75).0[0], 190);
        assert_eq!(frame.get_pixel(390, 263).0[0], 190);
        assert!(!v.missing(&frame));
    }

    #[test]
    fn rejects_unrelated_owners_popups_and_resizes() {
        let frame = [0, 0, 500, 400];
        assert!(Viewport::new(10, 2, 3, frame, frame, Link::Native).is_none());
        assert!(Viewport::new(10, 2, 2, frame, [-1, 0, 499, 400], Link::Contained).is_none());
        assert!(Viewport::new(10, 2, 2, frame, [0, 0, 40, 40], Link::Contained).is_none());
        let v = Viewport::new(10, 2, 2, frame, [10, 64, 490, 364], Link::Contained).unwrap();
        assert!(!v.insert(&mut DynamicImage::new_rgba8(500, 400), &DynamicImage::new_rgba8(481, 300)));
        assert!(!v.insert(&mut DynamicImage::new_rgba8(490, 400), &DynamicImage::new_rgba8(480, 300)));
    }

    #[test]
    fn restoring_a_window_can_leave_its_linked_renderer_taller_than_the_frame() {
        let frame = [44, 265, 707, 773];
        let view = [52, 347, 699, 1387];
        assert!(Viewport::new(10, 2, 2, frame, view, Link::Contained).is_none());
        let v = Viewport::new(10, 2, 2, frame, view, Link::Native).unwrap();
        assert_eq!(v.offset, None);
        assert!(Viewport::new(10, 2, 2, frame, [52, 1094, 699, 2134], Link::Native).is_none());
    }

    #[test]
    fn maximize_from_minimized_requires_a_strong_pair_to_use_an_offscreen_surface() {
        let frame = [0, 0, 1920, 1040];
        let view = [8, 1094, 655, 2134];
        assert!(Viewport::new(10, 2, 2, frame, view, Link::Native).is_none());
        assert!(Viewport::new(10, 2, 3, frame, view, Link::Paired).is_none());
        assert_eq!(Viewport::new(10, 2, 2, frame, view, Link::Paired).unwrap().offset, None);
    }

    #[test]
    fn maximized_frame_may_leave_the_native_view_at_its_previous_origin() {
        let chrome = [0, 0, 1920, 1040];
        let surface = [52, 347, 699, 1242];
        assert!(Viewport::new(10, 2, 2, chrome, surface, Link::Contained).is_none());
        let v = Viewport::new(10, 2, 2, chrome, surface, Link::Native).unwrap();
        assert_eq!(v.offset, None);
        assert!(v.missing(&DynamicImage::new_rgba8(1920, 1040)));
        assert!(!v.insert(&mut DynamicImage::new_rgba8(1920, 1040), &DynamicImage::new_rgba8(647, 895)));
    }
}
