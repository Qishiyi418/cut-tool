//! DWM-accurate top-level window enumeration for hover window snapping.
//!
//! Snapshots the desktop Z-order **before** the capture overlay window is
//! created so the overlay itself is never included. Uses
//! `DWMWA_EXTENDED_FRAME_BOUNDS` (strictly excluding Win11's 7px invisible drop
//! shadows) and skips cloaked UWP/background windows via `DWMWA_CLOAKED`.

use std::ffi::c_void;
use std::mem::size_of;

use windows::core::BOOL;
use windows::Win32::Foundation::{HWND, LPARAM, RECT, TRUE};
use windows::Win32::Graphics::Dwm::{
    DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowLongW, GetWindowRect, IsIconic, IsWindowVisible, GWL_EXSTYLE,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
};

use crate::types::ScreenRect;

/// Snapshot of visible, non-cloaked desktop windows ordered from front (topmost)
/// to back (bottommost) in Z-order.
#[derive(Debug, Clone, Default)]
pub(crate) struct DwmWindowIndex {
    /// Clamped visible window rects in front-to-back Z-order.
    windows: Vec<ScreenRect>,
    /// Virtual desktop bounds used to clamp window rectangles.
    bounds: ScreenRect,
}

impl DwmWindowIndex {
    /// Captures the current Z-ordered list of visible, non-cloaked top-level
    /// windows clamped to `virtual_bounds`.
    pub(crate) fn snapshot(virtual_bounds: ScreenRect) -> Self {
        let mut ctx = EnumContext {
            bounds: virtual_bounds,
            windows: Vec::with_capacity(64),
        };

        unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
            let ctx = &mut *(lparam.0 as *mut EnumContext);

            if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
                return TRUE;
            }

            let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
            if (ex_style & WS_EX_TOOLWINDOW.0) != 0 {
                return TRUE;
            }
            // Skip non-interactive transparent overlay/helper windows (e.g. IME tooltips).
            if (ex_style & WS_EX_NOACTIVATE.0) != 0 && (ex_style & 0x0000_0020) != 0 {
                return TRUE;
            }

            // Skip cloaked UWP/suspended/other-virtual-desktop windows.
            let mut cloaked: u32 = 0;
            if DwmGetWindowAttribute(
                hwnd,
                DWMWA_CLOAKED,
                &mut cloaked as *mut u32 as *mut c_void,
                size_of::<u32>() as u32,
            )
            .is_ok()
                && cloaked != 0
            {
                return TRUE;
            }

            // Query DWMWA_EXTENDED_FRAME_BOUNDS so Win11's 7px invisible drop shadow
            // is excluded; fall back to GetWindowRect only if DWM fails.
            let mut raw_rect = RECT::default();
            let got_bounds = DwmGetWindowAttribute(
                hwnd,
                DWMWA_EXTENDED_FRAME_BOUNDS,
                &mut raw_rect as *mut RECT as *mut c_void,
                size_of::<RECT>() as u32,
            )
            .is_ok()
                || GetWindowRect(hwnd, &mut raw_rect).is_ok();

            if !got_bounds {
                return TRUE;
            }

            let rect =
                ScreenRect::new(raw_rect.left, raw_rect.top, raw_rect.right, raw_rect.bottom)
                    .intersect(ctx.bounds);

            // Ignore degenerate tiny helper windows (< 16×16).
            if rect.width() >= 16 && rect.height() >= 16 {
                ctx.windows.push(rect);
            }

            TRUE
        }

        unsafe {
            let _ = EnumWindows(
                Some(enum_proc),
                LPARAM(&mut ctx as *mut EnumContext as isize),
            );
        }

        Self {
            windows: ctx.windows,
            bounds: virtual_bounds,
        }
    }

    /// Creates an index directly from a list of rects (for deterministic unit tests).
    #[cfg(test)]
    pub(crate) fn from_rects(windows: Vec<ScreenRect>, bounds: ScreenRect) -> Self {
        let clamped = windows
            .into_iter()
            .map(|r| r.intersect(bounds))
            .filter(|r| !r.is_empty())
            .collect();
        Self {
            windows: clamped,
            bounds,
        }
    }

    /// Returns the topmost visible window rectangle containing `(screen_x, screen_y)`,
    /// clamped to virtual desktop bounds.
    #[inline]
    pub(crate) fn hit_test(&self, screen_x: i32, screen_y: i32) -> Option<ScreenRect> {
        if !self.bounds.contains(screen_x, screen_y) {
            return None;
        }
        self.windows
            .iter()
            .copied()
            .find(|rect| rect.contains(screen_x, screen_y))
    }
}

struct EnumContext {
    bounds: ScreenRect,
    windows: Vec<ScreenRect>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dwm_index_respects_z_order_and_bounds() {
        let bounds = ScreenRect::new(0, 0, 2560, 1600);
        let front = ScreenRect::new(200, 200, 600, 500);
        let back = ScreenRect::new(100, 100, 1200, 900);
        let index = DwmWindowIndex::from_rects(vec![front, back], bounds);

        // Point inside both returns the frontmost window.
        assert_eq!(index.hit_test(300, 300), Some(front));
        // Point inside back only returns back.
        assert_eq!(index.hit_test(150, 150), Some(back));
        // Point outside all windows returns None.
        assert_eq!(index.hit_test(2500, 1500), None);
    }
}
