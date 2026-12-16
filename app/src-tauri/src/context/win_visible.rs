//! Some composited windows have a transparent, activatable frame over a
//! separate non-activating render surface. Use the actual Win32 owner link,
//! never a title match, another process, or a rectangle from the desktop.
use image::{DynamicImage, GenericImageView};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Viewport {
    pub owner: isize,
    pid: u32,
    frame: (u32, u32),
    pub offset: Option<(u32, u32)>,
    width: u32,
    height: u32,
}

impl Viewport {
    fn new(owner: isize, pid: u32, owner_pid: u32, frame: [i32; 4], surface: [i32; 4], native_view: bool) -> Option<Self> {
        if owner == 0 || pid == 0 || owner_pid != pid { return None; }
        let [l, t, r, b] = frame;
        let [left, top, right, bottom] = surface;
        if l >= r || t >= b || left >= right || top >= bottom { return None; }
        let (fw, fh) = (r.checked_sub(l)? as u32, b.checked_sub(t)? as u32);
        let width = right.checked_sub(left)? as u32;
        let height = bottom.checked_sub(top)? as u32;
        let contained = left >= l && top >= t && right <= r && bottom <= b;
        let dominant = u64::from(width) * u64::from(height) * 2 >= u64::from(fw) * u64::from(fh);
        // A maximized frame can keep the renderer at its old coordinates.
        // Require a matching native child before accepting a detached surface.
        // Do not stretch or paste it at a guessed position.
        if !(contained && dominant) && !native_view { return None; }
        let offset = contained.then(|| ((left - l) as u32, (top - t) as u32));
        Some(Self { owner, pid, frame: (fw, fh), offset, width, height })
    }

    /// Check the hole inside the frame, not the center of the entire window:
    /// a small window can have enough toolbar pixels to pass a whole-frame test.
    pub fn missing(self, frame: &DynamicImage) -> bool {
        if frame.dimensions() != self.frame { return false; }
        let Some((x, y)) = self.offset else { return super::screen::blank_viewport(frame) };
        super::screen::blank_viewport(&*frame.view(x, y, self.width, self.height))
    }

    pub fn insert(self, frame: &mut DynamicImage, surface: &DynamicImage) -> bool {
        if frame.dimensions() != self.frame || surface.dimensions() != (self.width, self.height) {
            return false;
        }
        let Some((x, y)) = self.offset else { return false };
        image::imageops::replace(frame, surface, i64::from(x), i64::from(y));
        true
    }
}

#[cfg(windows)]
pub(super) fn renderer(hwnd: windows::Win32::Foundation::HWND) -> Option<Viewport> {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindow, GetWindowInfo, IsIconic, IsWindowVisible, IsZoomed, GW_CHILD, GW_OWNER, WINDOWINFO,
        WS_EX_LAYERED, WS_EX_NOACTIVATE,
    };
    fn info(hwnd: HWND) -> Option<([i32; 4], u32)> {
        let mut info = WINDOWINFO { cbSize: std::mem::size_of::<WINDOWINFO>() as u32, ..Default::default() };
        unsafe {
            if IsIconic(hwnd).as_bool() || !IsWindowVisible(hwnd).as_bool() { return None; }
            GetWindowInfo(hwnd, &mut info).ok()?;
        }
        let r = info.rcWindow;
        Some(([r.left, r.top, r.right, r.bottom], info.dwExStyle.0))
    }
    let owner = unsafe { GetWindow(hwnd, GW_OWNER) }.ok()?;
    let (frame, frame_style) = info(hwnd)?;
    if frame_style & WS_EX_LAYERED.0 == 0 { return None; }
    let (surface, owner_style) = info(owner)?;
    if owner_style & WS_EX_NOACTIVATE.0 == 0 { return None; }
    let pid = super::win::window_pid(hwnd);
    let native_view = unsafe { IsZoomed(hwnd) }.as_bool()
        && unsafe { GetWindow(owner, GW_CHILD) }.ok().is_some_and(|child| {
            super::win::window_pid(child) == pid && info(child).is_some_and(|(r, _)| r == surface)
        });
    Viewport::new(owner.0 as isize, pid, super::win::window_pid(owner), frame, surface, native_view)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgba, RgbaImage};

    #[test]
    fn detects_the_transparent_hole_and_preserves_the_frame() {
        // Offset on a secondary monitor. The ribbon intersects the usual
        // center sample, even though the actual drawing area is entirely black.
        let v = Viewport::new(10, 2, 2, [-700, 50, -300, 350], [-690, 126, -310, 314], false).unwrap();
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
        assert!(Viewport::new(10, 2, 3, frame, frame, true).is_none());
        assert!(Viewport::new(10, 2, 2, frame, [-1, 0, 499, 400], false).is_none());
        assert!(Viewport::new(10, 2, 2, frame, [0, 0, 40, 40], false).is_none());
        let v = Viewport::new(10, 2, 2, frame, [10, 64, 490, 364], false).unwrap();
        assert!(!v.insert(&mut DynamicImage::new_rgba8(500, 400), &DynamicImage::new_rgba8(481, 300)));
        assert!(!v.insert(&mut DynamicImage::new_rgba8(490, 400), &DynamicImage::new_rgba8(480, 300)));
    }

    #[test]
    fn maximized_frame_may_leave_the_native_view_at_its_previous_origin() {
        let chrome = [0, 0, 1920, 1040];
        let surface = [52, 347, 699, 1242];
        assert!(Viewport::new(10, 2, 2, chrome, surface, false).is_none());
        let v = Viewport::new(10, 2, 2, chrome, surface, true).unwrap();
        assert_eq!(v.offset, None);
        assert!(v.missing(&DynamicImage::new_rgba8(1920, 1040)));
        assert!(!v.insert(&mut DynamicImage::new_rgba8(1920, 1040), &DynamicImage::new_rgba8(647, 895)));
    }
}
