//! 165Hz Direct2D + DirectWrite capture overlay with DWM hover window snapping,
//! high-refresh 11×11 GPU pixel magnifier & color picker, and Dark Frosted Glass
//! (Raycast / CleanShot X) floating pill toolbar.

use std::ffi::c_void;
use std::mem::size_of;
use std::sync::Once;
use std::time::{Duration, Instant};

use cuttool_common::settings::AppSettings;
use cuttool_common::theme::{metrics, ColorToken, DARK_FROSTED_GLASS};
use tracing::{debug, warn};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{
    D2DERR_RECREATE_TARGET, HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM,
};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_IGNORE, D2D1_PIXEL_FORMAT, D2D_RECT_F, D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Bitmap, ID2D1Factory, ID2D1HwndRenderTarget, ID2D1SolidColorBrush,
    ID2D1StrokeStyle, D2D1_ANTIALIAS_MODE_ALIASED, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
    D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR, D2D1_BITMAP_PROPERTIES,
    D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_ELLIPSE, D2D1_FACTORY_TYPE_SINGLE_THREADED,
    D2D1_FEATURE_LEVEL_DEFAULT, D2D1_HWND_RENDER_TARGET_PROPERTIES, D2D1_PRESENT_OPTIONS_NONE,
    D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1_RENDER_TARGET_USAGE_NONE,
    D2D1_ROUNDED_RECT,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, DWRITE_FACTORY_TYPE_SHARED,
    DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_MEDIUM,
    DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_MEASURING_MODE_NATURAL,
    DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING,
    DWRITE_TEXT_METRICS, DWRITE_WORD_WRAPPING_NO_WRAP,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_UNKNOWN};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, EndPaint, GetMonitorInfoW, InvalidateRect, MonitorFromPoint, MONITORINFO,
    MONITOR_DEFAULTTONEAREST, PAINTSTRUCT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, SetFocus, VK_C, VK_CONTROL, VK_DOWN, VK_ESCAPE,
    VK_LEFT, VK_O, VK_P, VK_R, VK_RETURN, VK_RIGHT, VK_S, VK_SHIFT, VK_T, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetCursorPos, GetMessageW,
    GetWindowLongPtrW, KillTimer, LoadCursorW, PostMessageW, RegisterClassExW, SetCursor,
    SetForegroundWindow, SetTimer, SetWindowLongPtrW, ShowWindow, TranslateMessage, CREATESTRUCTW,
    CS_DBLCLKS, CS_HREDRAW, CS_VREDRAW, GWLP_USERDATA, HCURSOR, IDC_ARROW, IDC_CROSS, IDC_HAND,
    IDC_SIZEALL, IDC_SIZENESW, IDC_SIZENS, IDC_SIZENWSE, IDC_SIZEWE, MSG, SW_SHOW, WM_DESTROY,
    WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
    WM_NCCREATE, WM_NULL, WM_PAINT, WM_RBUTTONUP, WM_SETCURSOR, WM_TIMER, WNDCLASSEXW,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows_numerics::Vector2;

use crate::clipboard::copy_text_to_clipboard;
use crate::dwm_windows::DwmWindowIndex;
use crate::icons::{create_round_stroke_style, draw_icon, ToolbarIcon};
use crate::screen::{capture_virtual_desktop, DesktopSnapshot};
use crate::types::{
    color_f, ensure_per_monitor_dpi_awareness, to_wide_null, to_wide_slice, CaptureAction,
    CaptureError, CaptureOutcome, ScreenRect,
};

const OVERLAY_CLASS_NAME: PCWSTR = w!("CutToolCaptureOverlayV3");
const TIMER_TOAST_DISMISS: usize = 1;
const TOAST_DURATION: Duration = Duration::from_millis(1500);
const DRAG_THRESHOLD_PX: i32 = 4;
const MAGNIFIER_GRID_CELLS: i32 = 11; // 11×11 physical pixel grid (5px radius around center)

/// Launches the fullscreen 165Hz Direct2D capture overlay and blocks until the
/// user completes an action or cancels (`Esc`).
///
/// All DXGI/D3D11 capture COM interfaces are released before the overlay opens,
/// and all Direct2D GPU bitmaps and render targets are explicitly dropped before
/// this function returns.
pub fn run_capture_overlay(_settings: &AppSettings) -> Result<CaptureOutcome, CaptureError> {
    ensure_per_monitor_dpi_awareness();

    // 1. Capture virtual desktop and DWM window Z-order BEFORE creating the overlay
    //    so the overlay window itself is never captured or hit-tested.
    let desktop = capture_virtual_desktop()?;
    let bounds = desktop.bounds;
    let dwm_windows = DwmWindowIndex::snapshot(bounds);

    register_overlay_window_class()?;

    let mut cursor_pt = POINT::default();
    let _ = unsafe { GetCursorPos(&mut cursor_pt) };
    let initial_cursor = (
        cursor_pt.x.clamp(bounds.left, bounds.right - 1),
        cursor_pt.y.clamp(bounds.top, bounds.bottom - 1),
    );
    let initial_hover = dwm_windows.hit_test(initial_cursor.0, initial_cursor.1);

    let mut state = Box::new(OverlayState {
        hwnd: HWND::default(),
        desktop,
        dwm_windows,
        cursor: initial_cursor,
        hover_window: initial_hover,
        selection: None,
        drag: DragMode::Idle,
        hovered_btn: None,
        pressed_btn: None,
        toast: None,
        renderer: None,
        outcome_action: CaptureAction::Cancel,
        finished: false,
    });

    let hinstance = unsafe { GetModuleHandleW(None)? };
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            OVERLAY_CLASS_NAME,
            w!("CutTool Capture Overlay"),
            WS_POPUP,
            bounds.left,
            bounds.top,
            bounds.width(),
            bounds.height(),
            None,
            None,
            Some(HINSTANCE(hinstance.0)),
            Some(state.as_mut() as *mut OverlayState as *const c_void),
        )?
    };
    state.hwnd = hwnd;

    // Initialize Direct2D + DirectWrite and upload the frozen desktop frame to GPU ONCE.
    match OverlayRenderer::new(hwnd, &state.desktop) {
        Ok(renderer) => state.renderer = Some(renderer),
        Err(err) => {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            return Err(err);
        }
    }

    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(Some(hwnd));
        let _ = InvalidateRect(Some(hwnd), None, false);
    }

    // Local modal message pump (never emits PostQuitMessage so parent UI loops stay intact).
    let mut msg = MSG::default();
    while !state.finished {
        let ret = unsafe { GetMessageW(&mut msg, None, 0, 0) };
        if ret.0 <= 0 {
            break;
        }
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    // Explicitly release all GPU Direct2D resources and destroy the overlay window immediately.
    state.renderer = None;
    if !state.hwnd.0.is_null() {
        unsafe {
            let _ = KillTimer(Some(state.hwnd), TIMER_TOAST_DISMISS);
            let _ = SetWindowLongPtrW(state.hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(state.hwnd);
        }
        state.hwnd = HWND::default();
    }

    let action = state.outcome_action;
    let selection_rect = state
        .selection
        .map(|r| r.normalized().intersect(bounds))
        .unwrap_or_default();

    let image = if action == CaptureAction::Cancel || selection_rect.is_empty() {
        None
    } else {
        Some(
            state
                .desktop
                .image
                .crop(selection_rect, bounds.left, bounds.top)?,
        )
    };

    // Drop the full-screen desktop buffer before returning.
    drop(state);

    debug!(
        ?action,
        ?selection_rect,
        has_image = image.is_some(),
        "capture overlay completed"
    );

    Ok(CaptureOutcome {
        action,
        image,
        selection_rect,
    })
}

fn register_overlay_window_class() -> Result<(), CaptureError> {
    static REGISTER_ONCE: Once = Once::new();
    let mut reg_err: Option<CaptureError> = None;

    REGISTER_ONCE.call_once(|| unsafe {
        let hinstance = match GetModuleHandleW(None) {
            Ok(h) => HINSTANCE(h.0),
            Err(e) => {
                reg_err = Some(e.into());
                return;
            }
        };
        let hcursor = LoadCursorW(None, IDC_CROSS).unwrap_or(HCURSOR::default());
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
            lpfnWndProc: Some(overlay_wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance,
            hIcon: Default::default(),
            hCursor: hcursor,
            hbrBackground: Default::default(),
            lpszMenuName: PCWSTR::null(),
            lpszClassName: OVERLAY_CLASS_NAME,
            hIconSm: Default::default(),
        };
        if RegisterClassExW(&wc) == 0 {
            let err = windows::core::Error::from_win32();
            // ERROR_CLASS_ALREADY_EXISTS (1410) is benign across reloads.
            if err.code().0 as u32 != 0x8007_0582 {
                reg_err = Some(CaptureError::Overlay(format!(
                    "RegisterClassExW failed: {err}"
                )));
            }
        }
    });

    if let Some(err) = reg_err {
        Err(err)
    } else {
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ResizeHandle {
    North,
    South,
    East,
    West,
    NorthWest,
    NorthEast,
    SouthWest,
    SouthEast,
}

impl ResizeHandle {
    const ALL: [ResizeHandle; 8] = [
        Self::NorthWest,
        Self::North,
        Self::NorthEast,
        Self::East,
        Self::SouthEast,
        Self::South,
        Self::SouthWest,
        Self::West,
    ];

    fn position_on(self, rect: ScreenRect) -> (i32, i32) {
        let mid_x = (rect.left + rect.right) / 2;
        let mid_y = (rect.top + rect.bottom) / 2;
        match self {
            Self::NorthWest => (rect.left, rect.top),
            Self::North => (mid_x, rect.top),
            Self::NorthEast => (rect.right, rect.top),
            Self::East => (rect.right, mid_y),
            Self::SouthEast => (rect.right, rect.bottom),
            Self::South => (mid_x, rect.bottom),
            Self::SouthWest => (rect.left, rect.bottom),
            Self::West => (rect.left, mid_y),
        }
    }

    fn cursor_id(self) -> PCWSTR {
        match self {
            Self::North | Self::South => IDC_SIZENS,
            Self::East | Self::West => IDC_SIZEWE,
            Self::NorthWest | Self::SouthEast => IDC_SIZENWSE,
            Self::NorthEast | Self::SouthWest => IDC_SIZENESW,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ToolbarButtonId {
    Copy,
    Pin,
    Ocr,
    Translate,
    Save,
    SaveAs,
    Reselect,
    Cancel,
}

impl ToolbarButtonId {
    const ALL: [ToolbarButtonId; 8] = [
        Self::Copy,
        Self::Pin,
        Self::Ocr,
        Self::Translate,
        Self::Save,
        Self::SaveAs,
        Self::Reselect,
        Self::Cancel,
    ];

    fn icon(self) -> ToolbarIcon {
        match self {
            Self::Copy => ToolbarIcon::Copy,
            Self::Pin => ToolbarIcon::Pin,
            Self::Ocr => ToolbarIcon::Ocr,
            Self::Translate => ToolbarIcon::Translate,
            Self::Save => ToolbarIcon::Save,
            Self::SaveAs => ToolbarIcon::SaveAs,
            Self::Reselect => ToolbarIcon::Reselect,
            Self::Cancel => ToolbarIcon::Cancel,
        }
    }

    fn tooltip(self) -> &'static str {
        match self {
            Self::Copy => "复制  Enter",
            Self::Pin => "贴图  P",
            Self::Ocr => "识别文字  O",
            Self::Translate => "翻译  T",
            Self::Save => "保存  Ctrl+S",
            Self::SaveAs => "另存为",
            Self::Reselect => "重选  R",
            Self::Cancel => "取消  Esc",
        }
    }

    fn is_danger(self) -> bool {
        matches!(self, Self::Cancel)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DragMode {
    Idle,
    PendingClickOrDrag {
        anchor: (i32, i32),
        snap_rect: Option<ScreenRect>,
    },
    DrawingNew {
        anchor: (i32, i32),
    },
    Moving {
        anchor: (i32, i32),
        orig_rect: ScreenRect,
    },
    Resizing {
        handle: ResizeHandle,
        orig_rect: ScreenRect,
    },
}

struct ToastBanner {
    text: String,
    accent: ColorToken,
    expires_at: Instant,
}

#[derive(Debug, Clone)]
pub(crate) struct ToolbarButtonLayout {
    pub id: ToolbarButtonId,
    pub rect: ScreenRect,
}

#[derive(Debug, Clone)]
pub(crate) struct ToolbarLayout {
    pub pill_rect: ScreenRect,
    pub divider_x: i32,
    pub buttons: Vec<ToolbarButtonLayout>,
    pub tooltip_above: bool,
}

struct OverlayState {
    hwnd: HWND,
    desktop: DesktopSnapshot,
    dwm_windows: DwmWindowIndex,
    cursor: (i32, i32),
    hover_window: Option<ScreenRect>,
    selection: Option<ScreenRect>,
    drag: DragMode,
    hovered_btn: Option<ToolbarButtonId>,
    pressed_btn: Option<ToolbarButtonId>,
    toast: Option<ToastBanner>,
    renderer: Option<OverlayRenderer>,
    outcome_action: CaptureAction,
    finished: bool,
}

impl OverlayState {
    fn bounds(&self) -> ScreenRect {
        self.desktop.bounds
    }

    fn to_screen(&self, client_x: i32, client_y: i32) -> (i32, i32) {
        let b = self.bounds();
        (
            (b.left + client_x).clamp(b.left, b.right - 1),
            (b.top + client_y).clamp(b.top, b.bottom - 1),
        )
    }

    fn is_dragging(&self) -> bool {
        matches!(
            self.drag,
            DragMode::DrawingNew { .. } | DragMode::Moving { .. } | DragMode::Resizing { .. }
        )
    }

    fn should_show_toolbar(&self) -> bool {
        self.selection.is_some() && !self.is_dragging()
    }

    fn should_show_magnifier(&self) -> bool {
        match self.drag {
            DragMode::DrawingNew { .. } | DragMode::Resizing { .. } => true,
            DragMode::Moving { .. } => false,
            DragMode::Idle | DragMode::PendingClickOrDrag { .. } => self.selection.is_none(),
        }
    }

    fn current_toolbar_layout(&self) -> Option<ToolbarLayout> {
        if !self.should_show_toolbar() {
            return None;
        }
        let sel = self.selection?;
        let center = ((sel.left + sel.right) / 2, (sel.top + sel.bottom) / 2);
        let (mon_bounds, dpi) = monitor_bounds_and_dpi(center, self.bounds());
        Some(compute_toolbar_layout(sel, mon_bounds, dpi))
    }

    fn finish_with(&mut self, action: CaptureAction) {
        self.outcome_action = action;
        self.finished = true;
        unsafe {
            let _ = PostMessageW(Some(self.hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        }
    }

    fn trigger_toolbar_button(&mut self, id: ToolbarButtonId) {
        match id {
            ToolbarButtonId::Copy => self.finish_with(CaptureAction::Copy),
            ToolbarButtonId::Pin => self.finish_with(CaptureAction::Pin),
            ToolbarButtonId::Ocr => self.finish_with(CaptureAction::Ocr),
            ToolbarButtonId::Translate => self.finish_with(CaptureAction::Translate),
            ToolbarButtonId::Save => self.finish_with(CaptureAction::Save),
            ToolbarButtonId::SaveAs => self.finish_with(CaptureAction::SaveAs),
            ToolbarButtonId::Reselect => {
                self.selection = None;
                self.drag = DragMode::Idle;
                self.hovered_btn = None;
                self.pressed_btn = None;
                self.hover_window = self.dwm_windows.hit_test(self.cursor.0, self.cursor.1);
                self.invalidate();
            }
            ToolbarButtonId::Cancel => self.finish_with(CaptureAction::Cancel),
        }
    }

    fn copy_cursor_color(&mut self) {
        let rel_x = self.cursor.0 - self.bounds().left;
        let rel_y = self.cursor.1 - self.bounds().top;
        let Some((r, g, b)) = self.desktop.image.pixel_rgb(rel_x, rel_y) else {
            return;
        };
        let hex = format!("#{:02X}{:02X}{:02X}", r, g, b);
        match copy_text_to_clipboard(&hex) {
            Ok(()) => {
                self.show_toast(
                    format!("已复制 {hex}"),
                    DARK_FROSTED_GLASS.colors.status_success,
                );
            }
            Err(err) => {
                warn!(error = %err, "failed to copy pixel color hex");
                self.show_toast(
                    "复制色值失败".to_string(),
                    DARK_FROSTED_GLASS.colors.status_danger,
                );
            }
        }
    }

    fn show_toast(&mut self, text: String, accent: ColorToken) {
        self.toast = Some(ToastBanner {
            text,
            accent,
            expires_at: Instant::now() + TOAST_DURATION,
        });
        unsafe {
            let _ = SetTimer(
                Some(self.hwnd),
                TIMER_TOAST_DISMISS,
                TOAST_DURATION.as_millis() as u32,
                None,
            );
        }
        self.invalidate();
    }

    fn invalidate(&self) {
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    fn on_lbutton_down(&mut self, screen_x: i32, screen_y: i32) {
        self.cursor = (screen_x, screen_y);

        // 1. Check floating toolbar buttons first.
        if let Some(tb) = self.current_toolbar_layout() {
            if let Some(btn) = tb
                .buttons
                .iter()
                .find(|b| b.rect.contains(screen_x, screen_y))
            {
                self.pressed_btn = Some(btn.id);
                self.hovered_btn = Some(btn.id);
                unsafe {
                    SetCapture(self.hwnd);
                }
                self.invalidate();
                return;
            }
            // Clicking dead space inside the toolbar pill does not clear selection.
            if tb.pill_rect.contains(screen_x, screen_y) {
                return;
            }
        }

        // 2. If a selection is active, check the 8 resize handles IMMEDIATELY
        //    (works right after locking a DWM-snapped window!).
        if let Some(sel) = self.selection {
            let (_, dpi) = monitor_bounds_and_dpi((screen_x, screen_y), self.bounds());
            if let Some(handle) = hit_test_handle(sel, screen_x, screen_y, dpi) {
                self.drag = DragMode::Resizing {
                    handle,
                    orig_rect: sel,
                };
                self.hovered_btn = None;
                unsafe {
                    SetCapture(self.hwnd);
                }
                self.invalidate();
                return;
            }

            // 3. Clicking inside the selection moves it.
            if sel.contains(screen_x, screen_y) {
                self.drag = DragMode::Moving {
                    anchor: (screen_x, screen_y),
                    orig_rect: sel,
                };
                self.hovered_btn = None;
                unsafe {
                    SetCapture(self.hwnd);
                }
                self.invalidate();
                return;
            }

            // 4. Clicking outside active selection begins a fresh selection drag.
            self.selection = None;
            self.hovered_btn = None;
            self.drag = DragMode::DrawingNew {
                anchor: (screen_x, screen_y),
            };
            unsafe {
                SetCapture(self.hwnd);
            }
            self.invalidate();
            return;
        }

        // 5. Before first selection: single-click locks DWM hover window, drag creates custom selection.
        let snap_rect = self.dwm_windows.hit_test(screen_x, screen_y);
        self.drag = DragMode::PendingClickOrDrag {
            anchor: (screen_x, screen_y),
            snap_rect,
        };
        unsafe {
            SetCapture(self.hwnd);
        }
        self.invalidate();
    }

    fn on_mouse_move(&mut self, screen_x: i32, screen_y: i32) {
        self.cursor = (screen_x, screen_y);

        if let Some(pressed) = self.pressed_btn {
            let still_over = self.current_toolbar_layout().and_then(|tb| {
                tb.buttons
                    .iter()
                    .find(|b| b.id == pressed && b.rect.contains(screen_x, screen_y))
                    .map(|b| b.id)
            });
            self.hovered_btn = still_over;
            self.invalidate();
            return;
        }

        match self.drag {
            DragMode::Idle => {
                if self.selection.is_none() {
                    self.hover_window = self.dwm_windows.hit_test(screen_x, screen_y);
                    self.hovered_btn = None;
                } else {
                    self.hovered_btn = self.current_toolbar_layout().and_then(|tb| {
                        tb.buttons
                            .iter()
                            .find(|b| b.rect.contains(screen_x, screen_y))
                            .map(|b| b.id)
                    });
                }
            }
            DragMode::PendingClickOrDrag { anchor, .. } => {
                if (screen_x - anchor.0).abs() > DRAG_THRESHOLD_PX
                    || (screen_y - anchor.1).abs() > DRAG_THRESHOLD_PX
                {
                    self.drag = DragMode::DrawingNew { anchor };
                    let rect = ScreenRect::new(anchor.0, anchor.1, screen_x, screen_y)
                        .normalized()
                        .intersect(self.bounds());
                    if !rect.is_empty() {
                        self.selection = Some(rect);
                    }
                }
            }
            DragMode::DrawingNew { anchor } => {
                let rect = ScreenRect::new(anchor.0, anchor.1, screen_x, screen_y)
                    .normalized()
                    .intersect(self.bounds());
                self.selection = if rect.is_empty() { None } else { Some(rect) };
            }
            DragMode::Moving { anchor, orig_rect } => {
                let dx = screen_x - anchor.0;
                let dy = screen_y - anchor.1;
                self.selection = Some(orig_rect.offset(dx, dy).clamp_within(self.bounds()));
            }
            DragMode::Resizing { handle, orig_rect } => {
                let updated = apply_resize(orig_rect, handle, screen_x, screen_y, self.bounds());
                if !updated.is_empty() {
                    self.selection = Some(updated);
                }
            }
        }

        self.invalidate();
    }

    fn on_lbutton_up(&mut self, screen_x: i32, screen_y: i32) {
        self.cursor = (screen_x, screen_y);
        unsafe {
            let _ = ReleaseCapture();
        }

        if let Some(pressed) = self.pressed_btn.take() {
            let released_inside = self
                .current_toolbar_layout()
                .map(|tb| {
                    tb.buttons
                        .iter()
                        .any(|b| b.id == pressed && b.rect.contains(screen_x, screen_y))
                })
                .unwrap_or(false);
            if released_inside {
                self.trigger_toolbar_button(pressed);
                return;
            }
            self.invalidate();
            return;
        }

        match self.drag {
            DragMode::PendingClickOrDrag { snap_rect, .. } => {
                self.drag = DragMode::Idle;
                if let Some(rect) = snap_rect {
                    if !rect.is_empty() {
                        self.selection = Some(rect);
                    }
                }
            }
            DragMode::DrawingNew { anchor } => {
                self.drag = DragMode::Idle;
                let rect = ScreenRect::new(anchor.0, anchor.1, screen_x, screen_y)
                    .normalized()
                    .intersect(self.bounds());
                if rect.width() >= 2 && rect.height() >= 2 {
                    self.selection = Some(rect);
                } else {
                    self.selection = None;
                }
            }
            DragMode::Moving { .. } | DragMode::Resizing { .. } => {
                self.drag = DragMode::Idle;
            }
            DragMode::Idle => {}
        }

        // Update hover state immediately after releasing drag.
        self.hovered_btn = self.current_toolbar_layout().and_then(|tb| {
            tb.buttons
                .iter()
                .find(|b| b.rect.contains(screen_x, screen_y))
                .map(|b| b.id)
        });
        self.invalidate();
    }

    fn on_lbutton_dblclk(&mut self, screen_x: i32, screen_y: i32) {
        if let Some(sel) = self.selection {
            if sel.contains(screen_x, screen_y) {
                self.finish_with(CaptureAction::Copy);
            }
        }
    }

    fn on_rbutton_up(&mut self) {
        if self.selection.is_some() {
            self.trigger_toolbar_button(ToolbarButtonId::Reselect);
        } else {
            self.finish_with(CaptureAction::Cancel);
        }
    }

    fn on_key_down(&mut self, vk: u16) {
        let ctrl = unsafe { (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0 };
        let shift = unsafe { (GetKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0 };
        let nudge = if shift { 10 } else { 1 };

        if vk == VK_ESCAPE.0 {
            self.finish_with(CaptureAction::Cancel);
            return;
        }

        if vk == VK_C.0 {
            if ctrl {
                if self.selection.is_some() {
                    self.finish_with(CaptureAction::Copy);
                } else {
                    self.copy_cursor_color();
                }
            } else {
                self.copy_cursor_color();
            }
            return;
        }

        if vk == VK_RETURN.0 {
            if self.selection.is_some() {
                self.finish_with(CaptureAction::Copy);
            }
            return;
        }

        if vk == VK_P.0 && !ctrl {
            if self.selection.is_some() {
                self.finish_with(CaptureAction::Pin);
            }
            return;
        }

        if vk == VK_O.0 && !ctrl {
            if self.selection.is_some() {
                self.finish_with(CaptureAction::Ocr);
            }
            return;
        }

        if vk == VK_T.0 && !ctrl {
            if self.selection.is_some() {
                self.finish_with(CaptureAction::Translate);
            }
            return;
        }

        if vk == VK_S.0 && ctrl {
            if self.selection.is_some() {
                self.finish_with(CaptureAction::Save);
            }
            return;
        }

        if vk == VK_R.0 && !ctrl {
            self.trigger_toolbar_button(ToolbarButtonId::Reselect);
            return;
        }

        if let Some(sel) = self.selection {
            let (dx, dy) = if vk == VK_LEFT.0 {
                (-nudge, 0)
            } else if vk == VK_RIGHT.0 {
                (nudge, 0)
            } else if vk == VK_UP.0 {
                (0, -nudge)
            } else if vk == VK_DOWN.0 {
                (0, nudge)
            } else {
                (0, 0)
            };
            if dx != 0 || dy != 0 {
                self.selection = Some(sel.offset(dx, dy).clamp_within(self.bounds()));
                self.invalidate();
            }
        }
    }

    fn update_cursor(&self) {
        let cursor_id = if let Some(tb) = self.current_toolbar_layout() {
            if tb
                .buttons
                .iter()
                .any(|b| b.rect.contains(self.cursor.0, self.cursor.1))
            {
                IDC_HAND
            } else if tb.pill_rect.contains(self.cursor.0, self.cursor.1) {
                IDC_ARROW
            } else {
                self.selection_cursor_id()
            }
        } else {
            self.selection_cursor_id()
        };

        unsafe {
            if let Ok(hcursor) = LoadCursorW(None, cursor_id) {
                SetCursor(Some(hcursor));
            }
        }
    }

    fn selection_cursor_id(&self) -> PCWSTR {
        match self.drag {
            DragMode::Resizing { handle, .. } => return handle.cursor_id(),
            DragMode::Moving { .. } => return IDC_SIZEALL,
            DragMode::DrawingNew { .. } => return IDC_CROSS,
            _ => {}
        }
        if let Some(sel) = self.selection {
            let (_, dpi) = monitor_bounds_and_dpi(self.cursor, self.bounds());
            if let Some(handle) = hit_test_handle(sel, self.cursor.0, self.cursor.1, dpi) {
                return handle.cursor_id();
            }
            if sel.contains(self.cursor.0, self.cursor.1) {
                return IDC_SIZEALL;
            }
        }
        IDC_CROSS
    }

    fn render(&mut self) {
        if let Some(toast) = &self.toast {
            if Instant::now() >= toast.expires_at {
                self.toast = None;
            }
        }

        let active_rect = self.selection.or(self.hover_window);
        let is_locked_selection = self.selection.is_some();
        let show_handles = is_locked_selection && !matches!(self.drag, DragMode::DrawingNew { .. });
        let toolbar = self.current_toolbar_layout();
        let show_magnifier = self.should_show_magnifier();

        let Some(renderer) = self.renderer.as_ref() else {
            return;
        };

        let render_res = renderer.draw_frame(
            &self.desktop,
            self.cursor,
            active_rect,
            is_locked_selection,
            show_handles,
            toolbar.as_ref(),
            self.hovered_btn,
            self.pressed_btn,
            show_magnifier,
            self.toast.as_ref(),
        );

        if let Err(err) = render_res {
            if err.code() == D2DERR_RECREATE_TARGET {
                warn!("Direct2D device lost in capture overlay; recreating render target");
                if let Ok(new_renderer) = OverlayRenderer::new(self.hwnd, &self.desktop) {
                    self.renderer = Some(new_renderer);
                    self.invalidate();
                }
            }
        }
    }
}

unsafe extern "system" fn overlay_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCCREATE {
        let cs = &*(lparam.0 as *const CREATESTRUCTW);
        if !cs.lpCreateParams.is_null() {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
        }
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }

    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut OverlayState;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let state = &mut *ptr;

    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let _ = BeginPaint(hwnd, &mut ps);
            state.render();
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let (sx, sy) = state.to_screen(lparam_x(lparam), lparam_y(lparam));
            state.on_mouse_move(sx, sy);
            state.update_cursor();
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let (sx, sy) = state.to_screen(lparam_x(lparam), lparam_y(lparam));
            state.on_lbutton_down(sx, sy);
            state.update_cursor();
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let (sx, sy) = state.to_screen(lparam_x(lparam), lparam_y(lparam));
            state.on_lbutton_up(sx, sy);
            state.update_cursor();
            LRESULT(0)
        }
        WM_LBUTTONDBLCLK => {
            let (sx, sy) = state.to_screen(lparam_x(lparam), lparam_y(lparam));
            state.on_lbutton_dblclk(sx, sy);
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            state.on_rbutton_up();
            LRESULT(0)
        }
        WM_KEYDOWN => {
            state.on_key_down((wparam.0 & 0xFFFF) as u16);
            LRESULT(0)
        }
        WM_SETCURSOR => {
            state.update_cursor();
            LRESULT(1)
        }
        WM_TIMER => {
            if wparam.0 == TIMER_TOAST_DISMISS {
                let _ = KillTimer(Some(hwnd), TIMER_TOAST_DISMISS);
                state.toast = None;
                state.invalidate();
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            state.finished = true;
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

struct OverlayRenderer {
    d2d_factory: ID2D1Factory,
    dwrite_factory: IDWriteFactory,
    rt: ID2D1HwndRenderTarget,
    desktop_bitmap: ID2D1Bitmap,
    brush: ID2D1SolidColorBrush,
    round_stroke: ID2D1StrokeStyle,
}

impl OverlayRenderer {
    fn new(hwnd: HWND, desktop: &DesktopSnapshot) -> Result<Self, CaptureError> {
        unsafe {
            let d2d_factory: ID2D1Factory =
                D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let dwrite_factory: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;

            // Force 96.0 DPI on the render target so 1 DIP == 1 physical pixel across
            // mixed-DPI multi-monitor virtual desktops. UI chrome scales per-monitor via
            // `cuttool_common::theme::metrics::scale_dpi`.
            let rt_props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_UNKNOWN,
                    alphaMode: D2D1_ALPHA_MODE_IGNORE,
                },
                dpiX: 96.0,
                dpiY: 96.0,
                usage: D2D1_RENDER_TARGET_USAGE_NONE,
                minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
            };
            let hwnd_props = D2D1_HWND_RENDER_TARGET_PROPERTIES {
                hwnd,
                pixelSize: D2D_SIZE_U {
                    width: desktop.image.width,
                    height: desktop.image.height,
                },
                presentOptions: D2D1_PRESENT_OPTIONS_NONE,
            };

            let rt = d2d_factory.CreateHwndRenderTarget(&rt_props, &hwnd_props)?;
            rt.SetDpi(96.0, 96.0);

            // Upload the captured BGRA8 desktop frame to GPU VRAM ONCE.
            let bmp_props = D2D1_BITMAP_PROPERTIES {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_IGNORE,
                },
                dpiX: 96.0,
                dpiY: 96.0,
            };
            let desktop_bitmap = rt.CreateBitmap(
                D2D_SIZE_U {
                    width: desktop.image.width,
                    height: desktop.image.height,
                },
                Some(desktop.image.bgra.as_ptr() as *const c_void),
                desktop.image.width * 4,
                &bmp_props,
            )?;

            let init_color = color_f(DARK_FROSTED_GLASS.colors.text_primary);
            let brush = rt.CreateSolidColorBrush(&init_color, None)?;
            let round_stroke = create_round_stroke_style(&d2d_factory)?;

            Ok(Self {
                d2d_factory,
                dwrite_factory,
                rt,
                desktop_bitmap,
                brush,
                round_stroke,
            })
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_frame(
        &self,
        desktop: &DesktopSnapshot,
        cursor: (i32, i32),
        active_rect: Option<ScreenRect>,
        is_locked_selection: bool,
        show_handles: bool,
        toolbar: Option<&ToolbarLayout>,
        hovered_btn: Option<ToolbarButtonId>,
        pressed_btn: Option<ToolbarButtonId>,
        show_magnifier: bool,
        toast: Option<&ToastBanner>,
    ) -> windows::core::Result<()> {
        let theme = DARK_FROSTED_GLASS;
        let bounds = desktop.bounds;
        let full_w = bounds.width() as f32;
        let full_h = bounds.height() as f32;

        let rel_rect = |r: ScreenRect| D2D_RECT_F {
            left: (r.left - bounds.left) as f32,
            top: (r.top - bounds.top) as f32,
            right: (r.right - bounds.left) as f32,
            bottom: (r.bottom - bounds.top) as f32,
        };

        unsafe {
            self.rt.BeginDraw();
            self.rt.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);

            // 1. Frozen desktop background (1:1 GPU blit, zero CPU copy).
            let full_dst = D2D_RECT_F {
                left: 0.0,
                top: 0.0,
                right: full_w,
                bottom: full_h,
            };
            self.rt.DrawBitmap(
                &self.desktop_bitmap,
                Some(&full_dst),
                1.0,
                D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                None,
            );

            // 2. Dim mask outside active selection / hovered window (4 crisp GPU rects).
            self.set_color(theme.colors.overlay_dim_mask);
            self.rt.SetAntialiasMode(D2D1_ANTIALIAS_MODE_ALIASED);
            if let Some(sel) = active_rect {
                let r = rel_rect(sel);
                if r.top > 0.0 {
                    let top_r = D2D_RECT_F {
                        left: 0.0,
                        top: 0.0,
                        right: full_w,
                        bottom: r.top,
                    };
                    self.rt.FillRectangle(&top_r, &self.brush);
                }
                if r.bottom < full_h {
                    let bot_r = D2D_RECT_F {
                        left: 0.0,
                        top: r.bottom,
                        right: full_w,
                        bottom: full_h,
                    };
                    self.rt.FillRectangle(&bot_r, &self.brush);
                }
                if r.left > 0.0 {
                    let left_r = D2D_RECT_F {
                        left: 0.0,
                        top: r.top,
                        right: r.left,
                        bottom: r.bottom,
                    };
                    self.rt.FillRectangle(&left_r, &self.brush);
                }
                if r.right < full_w {
                    let right_r = D2D_RECT_F {
                        left: r.right,
                        top: r.top,
                        right: full_w,
                        bottom: r.bottom,
                    };
                    self.rt.FillRectangle(&right_r, &self.brush);
                }
            } else {
                self.rt.FillRectangle(&full_dst, &self.brush);
            }
            self.rt.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);

            // 3. Selection / DWM hover outline (drawn strictly 1px OUTSIDE selection rect
            //    so border pixels never bleed into the captured region!).
            if let Some(sel) = active_rect {
                let sel_center = ((sel.left + sel.right) / 2, (sel.top + sel.bottom) / 2);
                let (mon_bounds, dpi) = monitor_bounds_and_dpi(sel_center, bounds);
                let stroke_w = metrics::scale_dpi(1.5, dpi).max(1.0);
                let half_s = stroke_w * 0.5;
                let r = rel_rect(sel);
                let outside_rect = D2D_RECT_F {
                    left: r.left - 1.0 - half_s,
                    top: r.top - 1.0 - half_s,
                    right: r.right + 1.0 + half_s,
                    bottom: r.bottom + 1.0 + half_s,
                };

                if !is_locked_selection {
                    // Subtle outer ice-teal glow for DWM hover window snapping.
                    let glow_pad = metrics::scale_dpi(2.0, dpi);
                    let glow_rect = D2D_RECT_F {
                        left: outside_rect.left - glow_pad,
                        top: outside_rect.top - glow_pad,
                        right: outside_rect.right + glow_pad,
                        bottom: outside_rect.bottom + glow_pad,
                    };
                    self.set_color(theme.colors.accent_focus.with_alpha(0.28));
                    self.rt
                        .DrawRectangle(&glow_rect, &self.brush, stroke_w * 2.0, None);
                }

                self.set_color(theme.colors.accent_selection);
                self.rt
                    .DrawRectangle(&outside_rect, &self.brush, stroke_w, None);

                // 4. 8 DPI-scaled circular resize handles (white fill + #38BDF8 stroke).
                if show_handles {
                    let handle_r = metrics::scale_dpi(4.5, dpi);
                    let ring_w = metrics::scale_dpi(1.5, dpi);
                    for handle in ResizeHandle::ALL {
                        let (hx, hy) = handle.position_on(sel);
                        let cx = (hx - bounds.left) as f32;
                        let cy = (hy - bounds.top) as f32;

                        // Subtle shadow ring behind handle for legibility over light backgrounds.
                        let shadow = D2D1_ELLIPSE {
                            point: Vector2::new(cx, cy + metrics::scale_dpi(1.0, dpi)),
                            radiusX: handle_r + metrics::scale_dpi(1.0, dpi),
                            radiusY: handle_r + metrics::scale_dpi(1.0, dpi),
                        };
                        self.set_color(ColorToken::rgba_f32(0, 0, 0, 0.35));
                        self.rt.FillEllipse(&shadow, &self.brush);

                        let circle = D2D1_ELLIPSE {
                            point: Vector2::new(cx, cy),
                            radiusX: handle_r,
                            radiusY: handle_r,
                        };
                        self.set_color(ColorToken::rgb(0xFF, 0xFF, 0xFF));
                        self.rt.FillEllipse(&circle, &self.brush);
                        self.set_color(theme.colors.accent_selection);
                        self.rt.DrawEllipse(&circle, &self.brush, ring_w, None);
                    }
                }

                // 5. Floating dimension pill (`W × H`, Cascadia Mono).
                self.draw_dimension_badge(sel, bounds, mon_bounds, dpi);
            }

            // 6. Floating Dark Frosted Glass pill toolbar + hover micro-tooltip.
            if let Some(tb) = toolbar {
                let sel_center = active_rect
                    .map(|s| ((s.left + s.right) / 2, (s.top + s.bottom) / 2))
                    .unwrap_or(cursor);
                let (mon_bounds, dpi) = monitor_bounds_and_dpi(sel_center, bounds);
                self.draw_toolbar(tb, bounds, mon_bounds, dpi, hovered_btn, pressed_btn);
            }

            // 7. High-refresh 11×11 GPU pixel magnifier & color picker card.
            if show_magnifier {
                let (mon_bounds, dpi) = monitor_bounds_and_dpi(cursor, bounds);
                self.draw_magnifier(desktop, cursor, mon_bounds, dpi);
            }

            // 8. Transient color-copied toast pill (`已复制 #RRGGBB`).
            if let Some(toast) = toast {
                let (mon_bounds, dpi) = monitor_bounds_and_dpi(cursor, bounds);
                self.draw_toast(toast, bounds, mon_bounds, dpi);
            }

            self.rt.EndDraw(None, None)
        }
    }

    unsafe fn set_color(&self, token: ColorToken) {
        let c = color_f(token);
        self.brush.SetColor(&c);
    }

    unsafe fn draw_frosted_panel(&self, rect: D2D_RECT_F, radius: f32, bg: ColorToken, dpi: u32) {
        let theme = DARK_FROSTED_GLASS;

        // Soft layered Raycast-style elevation shadow (3 expanding translucent passes).
        for (spread, y_off, alpha) in [(6.0, 4.0, 0.12), (3.0, 2.0, 0.16), (1.0, 1.0, 0.18)] {
            let sp = metrics::scale_dpi(spread, dpi);
            let yo = metrics::scale_dpi(y_off, dpi);
            let sr = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: rect.left - sp,
                    top: rect.top - sp + yo,
                    right: rect.right + sp,
                    bottom: rect.bottom + sp + yo,
                },
                radiusX: radius + sp * 0.5,
                radiusY: radius + sp * 0.5,
            };
            self.set_color(ColorToken::rgba_f32(0, 0, 0, alpha));
            self.rt.FillRoundedRectangle(&sr, &self.brush);
        }

        // Frosted dark graphite fill.
        let panel = D2D1_ROUNDED_RECT {
            rect,
            radiusX: radius,
            radiusY: radius,
        };
        self.set_color(bg);
        self.rt.FillRoundedRectangle(&panel, &self.brush);

        // 1px outer specular hairline rim (#FFFFFF @ 0.12).
        let hairline = metrics::scale_dpi(theme.metrics.hairline_width, dpi).max(1.0);
        let inset = hairline * 0.5;
        let border_rr = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: rect.left + inset,
                top: rect.top + inset,
                right: rect.right - inset,
                bottom: rect.bottom - inset,
            },
            radiusX: (radius - inset).max(0.0),
            radiusY: (radius - inset).max(0.0),
        };
        self.set_color(theme.colors.border_specular.with_alpha(0.12));
        self.rt
            .DrawRoundedRectangle(&border_rr, &self.brush, hairline, None);

        // Crisp subtle top specular sheen line.
        let sheen_inset = radius.max(metrics::scale_dpi(6.0, dpi));
        if rect.right - rect.left > sheen_inset * 2.0 {
            self.set_color(ColorToken::rgba_f32(0xFF, 0xFF, 0xFF, 0.16));
            self.rt.DrawLine(
                Vector2::new(rect.left + sheen_inset, rect.top + inset),
                Vector2::new(rect.right - sheen_inset, rect.top + inset),
                &self.brush,
                hairline,
                None,
            );
        }
    }

    unsafe fn create_text_format(
        &self,
        family: &str,
        size_px: f32,
        weight: windows::Win32::Graphics::DirectWrite::DWRITE_FONT_WEIGHT,
        centered: bool,
    ) -> Option<IDWriteTextFormat> {
        let fam_w = to_wide_null(family);
        let fmt = self
            .dwrite_factory
            .CreateTextFormat(
                PCWSTR(fam_w.as_ptr()),
                None,
                weight,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size_px,
                w!("zh-CN"),
            )
            .ok()?;
        let _ = fmt.SetTextAlignment(if centered {
            DWRITE_TEXT_ALIGNMENT_CENTER
        } else {
            DWRITE_TEXT_ALIGNMENT_LEADING
        });
        let _ = fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
        let _ = fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
        Some(fmt)
    }

    unsafe fn measure_text_width(&self, text: &str, fmt: &IDWriteTextFormat) -> f32 {
        let wide = to_wide_slice(text);
        let Ok(layout) = self
            .dwrite_factory
            .CreateTextLayout(&wide, fmt, 2000.0, 200.0)
        else {
            return (text.chars().count() as f32) * 8.0;
        };
        let mut tm = DWRITE_TEXT_METRICS::default();
        if layout.GetMetrics(&mut tm).is_ok() {
            tm.widthIncludingTrailingWhitespace.ceil()
        } else {
            (text.chars().count() as f32) * 8.0
        }
    }

    unsafe fn draw_dimension_badge(
        &self,
        sel: ScreenRect,
        virtual_bounds: ScreenRect,
        mon_bounds: ScreenRect,
        dpi: u32,
    ) {
        let theme = DARK_FROSTED_GLASS;
        let label = format!("{} × {}", sel.width(), sel.height());
        let font_size = metrics::scale_dpi(12.0, dpi);
        let Some(fmt) = self.create_text_format(
            theme.fonts.monospace,
            font_size,
            DWRITE_FONT_WEIGHT_MEDIUM,
            true,
        ) else {
            return;
        };

        let text_w = self.measure_text_width(&label, &fmt);
        let pad_x = metrics::scale_dpi(9.0, dpi);
        let badge_w = (text_w + pad_x * 2.0).ceil();
        let badge_h = metrics::scale_dpi(24.0, dpi).ceil();
        let gap = metrics::scale_dpi(8.0, dpi);
        let margin = metrics::scale_dpi(6.0, dpi);

        // Place above top-left of selection; flip inside if near top monitor edge.
        let mut screen_left = sel.left as f32;
        let mut screen_top = (sel.top as f32) - gap - badge_h;
        if screen_top < (mon_bounds.top as f32) + margin {
            screen_top = (sel.top as f32) + gap;
            screen_left = (sel.left as f32) + gap;
        }
        screen_left = screen_left.clamp(
            (mon_bounds.left as f32) + margin,
            ((mon_bounds.right as f32) - margin - badge_w).max(mon_bounds.left as f32),
        );

        let rect = D2D_RECT_F {
            left: screen_left - virtual_bounds.left as f32,
            top: screen_top - virtual_bounds.top as f32,
            right: screen_left + badge_w - virtual_bounds.left as f32,
            bottom: screen_top + badge_h - virtual_bounds.top as f32,
        };
        let radius = metrics::scale_dpi(theme.metrics.badge_radius, dpi);

        self.draw_frosted_panel(
            rect,
            radius,
            theme.colors.backdrop_graphite.with_alpha(0.88),
            dpi,
        );

        let wide = to_wide_slice(&label);
        self.set_color(theme.colors.text_primary);
        self.rt.DrawText(
            &wide,
            &fmt,
            &rect,
            &self.brush,
            D2D1_DRAW_TEXT_OPTIONS_CLIP,
            DWRITE_MEASURING_MODE_NATURAL,
        );
    }

    unsafe fn draw_magnifier(
        &self,
        desktop: &DesktopSnapshot,
        cursor: (i32, i32),
        mon_bounds: ScreenRect,
        dpi: u32,
    ) {
        let theme = DARK_FROSTED_GLASS;
        let bounds = desktop.bounds;
        let card_screen = compute_magnifier_rect(cursor, mon_bounds, dpi);
        let card_rect = D2D_RECT_F {
            left: (card_screen.left - bounds.left) as f32,
            top: (card_screen.top - bounds.top) as f32,
            right: (card_screen.right - bounds.left) as f32,
            bottom: (card_screen.bottom - bounds.top) as f32,
        };
        let radius = metrics::scale_dpi(theme.metrics.magnifier_radius, dpi);

        self.draw_frosted_panel(
            card_rect,
            radius,
            theme.colors.backdrop_graphite.with_alpha(0.92),
            dpi,
        );

        // 11×11 zoomed physical pixel preview box.
        let pad = metrics::scale_dpi(8.0, dpi);
        let grid_px = card_rect.right - card_rect.left - pad * 2.0;
        let cell_px = grid_px / (MAGNIFIER_GRID_CELLS as f32);
        let grid_rect = D2D_RECT_F {
            left: card_rect.left + pad,
            top: card_rect.top + pad,
            right: card_rect.left + pad + grid_px,
            bottom: card_rect.top + pad + grid_px,
        };

        // Fill dark backdrop under zoomed bitmap (in case cursor is within 5px of screen edge).
        self.set_color(ColorToken::rgb(0x0B, 0x0D, 0x11));
        self.rt.FillRectangle(&grid_rect, &self.brush);

        // Compute valid source patch in desktop bitmap coordinates and corresponding dest rect.
        let half = MAGNIFIER_GRID_CELLS / 2; // 5
        let cx_rel = cursor.0 - bounds.left;
        let cy_rel = cursor.1 - bounds.top;
        let desired_l = cx_rel - half;
        let desired_t = cy_rel - half;
        let desired_r = cx_rel + half + 1;
        let desired_b = cy_rel + half + 1;

        let clamped_l = desired_l.clamp(0, desktop.image.width as i32);
        let clamped_t = desired_t.clamp(0, desktop.image.height as i32);
        let clamped_r = desired_r.clamp(0, desktop.image.width as i32);
        let clamped_b = desired_b.clamp(0, desktop.image.height as i32);

        if clamped_r > clamped_l && clamped_b > clamped_t {
            let src = D2D_RECT_F {
                left: clamped_l as f32,
                top: clamped_t as f32,
                right: clamped_r as f32,
                bottom: clamped_b as f32,
            };
            let dst = D2D_RECT_F {
                left: grid_rect.left + (clamped_l - desired_l) as f32 * cell_px,
                top: grid_rect.top + (clamped_t - desired_t) as f32 * cell_px,
                right: grid_rect.left + (clamped_r - desired_l) as f32 * cell_px,
                bottom: grid_rect.top + (clamped_b - desired_t) as f32 * cell_px,
            };
            self.rt
                .PushAxisAlignedClip(&grid_rect, D2D1_ANTIALIAS_MODE_ALIASED);
            self.rt.DrawBitmap(
                &self.desktop_bitmap,
                Some(&dst),
                1.0,
                D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                Some(&src),
            );
            self.rt.PopAxisAlignedClip();
        }

        // Subtle pixel gridlines over the 11×11 grid.
        self.rt.SetAntialiasMode(D2D1_ANTIALIAS_MODE_ALIASED);
        self.set_color(ColorToken::rgba_f32(0xFF, 0xFF, 0xFF, 0.09));
        for i in 1..MAGNIFIER_GRID_CELLS {
            let offset = i as f32 * cell_px;
            self.rt.DrawLine(
                Vector2::new(grid_rect.left + offset, grid_rect.top),
                Vector2::new(grid_rect.left + offset, grid_rect.bottom),
                &self.brush,
                1.0,
                None,
            );
            self.rt.DrawLine(
                Vector2::new(grid_rect.left, grid_rect.top + offset),
                Vector2::new(grid_rect.right, grid_rect.top + offset),
                &self.brush,
                1.0,
                None,
            );
        }

        // Center pixel crosshair bars + highlighted center cell box (#38BDF8 / #5EEAD4).
        let center_l = grid_rect.left + (half as f32) * cell_px;
        let center_t = grid_rect.top + (half as f32) * cell_px;
        let center_r = center_l + cell_px;
        let center_b = center_t + cell_px;
        let center_mid_x = (center_l + center_r) * 0.5;
        let center_mid_y = (center_t + center_b) * 0.5;

        self.set_color(theme.colors.accent_focus.with_alpha(0.45));
        self.rt.DrawLine(
            Vector2::new(grid_rect.left, center_mid_y),
            Vector2::new(center_l, center_mid_y),
            &self.brush,
            1.0,
            None,
        );
        self.rt.DrawLine(
            Vector2::new(center_r, center_mid_y),
            Vector2::new(grid_rect.right, center_mid_y),
            &self.brush,
            1.0,
            None,
        );
        self.rt.DrawLine(
            Vector2::new(center_mid_x, grid_rect.top),
            Vector2::new(center_mid_x, center_t),
            &self.brush,
            1.0,
            None,
        );
        self.rt.DrawLine(
            Vector2::new(center_mid_x, center_b),
            Vector2::new(center_mid_x, grid_rect.bottom),
            &self.brush,
            1.0,
            None,
        );

        let center_cell = D2D_RECT_F {
            left: center_l,
            top: center_t,
            right: center_r,
            bottom: center_b,
        };
        let stroke_w = metrics::scale_dpi(1.5, dpi).max(1.0);
        self.set_color(theme.colors.accent_selection);
        self.rt
            .DrawRectangle(&center_cell, &self.brush, stroke_w, None);

        // Crisp hairline frame around the pixel preview.
        self.set_color(theme.colors.border_specular.with_alpha(0.16));
        self.rt.DrawRectangle(&grid_rect, &self.brush, 1.0, None);
        self.rt.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);

        // Telemetry footer: color swatch, (X, Y), #RRGGBB, RGB(r,g,b), micro-hint `C 复制色值`.
        let (r, g, b) = desktop.image.pixel_rgb(cx_rel, cy_rel).unwrap_or((0, 0, 0));
        let info_top = grid_rect.bottom + metrics::scale_dpi(7.0, dpi);
        let row_h = metrics::scale_dpi(16.0, dpi);

        // Live color swatch circle.
        let swatch_r = metrics::scale_dpi(5.5, dpi);
        let swatch_cx = grid_rect.left + swatch_r + metrics::scale_dpi(1.0, dpi);
        let swatch_cy = info_top + row_h * 0.5;
        let swatch = D2D1_ELLIPSE {
            point: Vector2::new(swatch_cx, swatch_cy),
            radiusX: swatch_r,
            radiusY: swatch_r,
        };
        self.set_color(ColorToken::rgb(r, g, b));
        self.rt.FillEllipse(&swatch, &self.brush);
        self.set_color(ColorToken::rgba_f32(0xFF, 0xFF, 0xFF, 0.45));
        self.rt
            .DrawEllipse(&swatch, &self.brush, metrics::scale_dpi(1.0, dpi), None);

        let mono_size = metrics::scale_dpi(10.5, dpi);
        let ui_size = metrics::scale_dpi(10.0, dpi);
        let text_left = swatch_cx + swatch_r + metrics::scale_dpi(6.0, dpi);

        if let Some(mono_fmt) = self.create_text_format(
            theme.fonts.monospace,
            mono_size,
            DWRITE_FONT_WEIGHT_MEDIUM,
            false,
        ) {
            // Row 1: `#RRGGBB  (X, Y)`
            let row1 = format!("#{:02X}{:02X}{:02X}  {},{}", r, g, b, cursor.0, cursor.1);
            let row1_rect = D2D_RECT_F {
                left: text_left,
                top: info_top,
                right: grid_rect.right,
                bottom: info_top + row_h,
            };
            let row1_w = to_wide_slice(&row1);
            self.set_color(theme.colors.text_primary);
            self.rt.DrawText(
                &row1_w,
                &mono_fmt,
                &row1_rect,
                &self.brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );

            // Row 2: `RGB(r,g,b)`
            let row2 = format!("RGB({r},{g},{b})");
            let row2_rect = D2D_RECT_F {
                left: grid_rect.left,
                top: info_top + row_h + metrics::scale_dpi(2.0, dpi),
                right: grid_rect.right,
                bottom: info_top + row_h * 2.0 + metrics::scale_dpi(2.0, dpi),
            };
            let row2_w = to_wide_slice(&row2);
            self.set_color(theme.colors.text_secondary);
            self.rt.DrawText(
                &row2_w,
                &mono_fmt,
                &row2_rect,
                &self.brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }

        // Row 3: micro-hint `C 复制色值`
        if let Some(hint_fmt) = self.create_text_format(
            theme.fonts.primary_ui,
            ui_size,
            DWRITE_FONT_WEIGHT_NORMAL,
            false,
        ) {
            let hint_rect = D2D_RECT_F {
                left: grid_rect.left,
                top: info_top + row_h * 2.0 + metrics::scale_dpi(4.0, dpi),
                right: grid_rect.right,
                bottom: card_rect.bottom - metrics::scale_dpi(4.0, dpi),
            };
            let hint_w = to_wide_slice("C 复制色值 · Esc 取消");
            self.set_color(theme.colors.text_muted);
            self.rt.DrawText(
                &hint_w,
                &hint_fmt,
                &hint_rect,
                &self.brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn draw_toolbar(
        &self,
        tb: &ToolbarLayout,
        virtual_bounds: ScreenRect,
        mon_bounds: ScreenRect,
        dpi: u32,
        hovered_btn: Option<ToolbarButtonId>,
        pressed_btn: Option<ToolbarButtonId>,
    ) {
        let theme = DARK_FROSTED_GLASS;
        let pill_rect = D2D_RECT_F {
            left: (tb.pill_rect.left - virtual_bounds.left) as f32,
            top: (tb.pill_rect.top - virtual_bounds.top) as f32,
            right: (tb.pill_rect.right - virtual_bounds.left) as f32,
            bottom: (tb.pill_rect.bottom - virtual_bounds.top) as f32,
        };
        let pill_r = metrics::scale_dpi(theme.metrics.pill_toolbar_radius, dpi);

        self.draw_frosted_panel(
            pill_rect,
            pill_r,
            theme.colors.backdrop_graphite.with_alpha(0.92),
            dpi,
        );

        // Vertical hairline divider between Translate and Save.
        let div_x = (tb.divider_x - virtual_bounds.left) as f32;
        let div_pad = metrics::scale_dpi(9.0, dpi);
        let hairline = metrics::scale_dpi(theme.metrics.hairline_width, dpi).max(1.0);
        self.set_color(theme.colors.border_specular.with_alpha(0.14));
        self.rt.DrawLine(
            Vector2::new(div_x, pill_rect.top + div_pad),
            Vector2::new(div_x, pill_rect.bottom - div_pad),
            &self.brush,
            hairline,
            None,
        );

        let btn_r = metrics::scale_dpi(theme.metrics.button_radius, dpi);
        let icon_size = metrics::scale_dpi(17.0, dpi);
        let icon_stroke = metrics::scale_dpi(1.5, dpi).max(1.0);
        let mut hovered_layout: Option<&ToolbarButtonLayout> = None;

        for btn in &tb.buttons {
            let is_pressed = pressed_btn == Some(btn.id);
            let is_hovered = hovered_btn == Some(btn.id);
            let br = D2D_RECT_F {
                left: (btn.rect.left - virtual_bounds.left) as f32,
                top: (btn.rect.top - virtual_bounds.top) as f32,
                right: (btn.rect.right - virtual_bounds.left) as f32,
                bottom: (btn.rect.bottom - virtual_bounds.top) as f32,
            };

            if is_pressed || is_hovered {
                let fill = if is_pressed {
                    theme.colors.surface_active
                } else {
                    theme.colors.surface_hover
                };
                let rr = D2D1_ROUNDED_RECT {
                    rect: br,
                    radiusX: btn_r,
                    radiusY: btn_r,
                };
                self.set_color(fill);
                self.rt.FillRoundedRectangle(&rr, &self.brush);
            }

            let icon_color = if is_hovered || is_pressed {
                if btn.id.is_danger() {
                    theme.colors.status_danger
                } else {
                    theme.colors.accent_focus
                }
            } else {
                theme.colors.text_primary
            };
            self.set_color(icon_color);

            let cx = (br.left + br.right) * 0.5;
            let cy = (br.top + br.bottom) * 0.5;
            draw_icon(
                &self.d2d_factory,
                &self.rt,
                &self.brush,
                &self.round_stroke,
                btn.id.icon(),
                cx,
                cy,
                icon_size,
                icon_stroke,
            );

            if is_hovered {
                hovered_layout = Some(btn);
            }
        }

        // Sleek frosted micro-tooltip pill below (or above) hovered toolbar button.
        if let Some(btn) = hovered_layout {
            self.draw_toolbar_tooltip(btn, tb.tooltip_above, virtual_bounds, mon_bounds, dpi);
        }
    }

    unsafe fn draw_toolbar_tooltip(
        &self,
        btn: &ToolbarButtonLayout,
        above: bool,
        virtual_bounds: ScreenRect,
        mon_bounds: ScreenRect,
        dpi: u32,
    ) {
        let theme = DARK_FROSTED_GLASS;
        let tip = btn.id.tooltip();
        let font_size = metrics::scale_dpi(11.5, dpi);
        let Some(fmt) = self.create_text_format(
            theme.fonts.primary_ui,
            font_size,
            DWRITE_FONT_WEIGHT_MEDIUM,
            true,
        ) else {
            return;
        };

        let text_w = self.measure_text_width(tip, &fmt);
        let pad_x = metrics::scale_dpi(10.0, dpi);
        let tip_w = (text_w + pad_x * 2.0).ceil();
        let tip_h = metrics::scale_dpi(25.0, dpi).ceil();
        let gap = metrics::scale_dpi(8.0, dpi);
        let margin = metrics::scale_dpi(6.0, dpi);

        let btn_cx = ((btn.rect.left + btn.rect.right) as f32) * 0.5;
        let screen_left = (btn_cx - tip_w * 0.5).clamp(
            (mon_bounds.left as f32) + margin,
            ((mon_bounds.right as f32) - margin - tip_w).max(mon_bounds.left as f32),
        );
        let screen_top = if above {
            (btn.rect.top as f32) - gap - tip_h - metrics::scale_dpi(4.0, dpi)
        } else {
            (btn.rect.bottom as f32) + gap + metrics::scale_dpi(4.0, dpi)
        };

        let rect = D2D_RECT_F {
            left: screen_left - virtual_bounds.left as f32,
            top: screen_top - virtual_bounds.top as f32,
            right: screen_left + tip_w - virtual_bounds.left as f32,
            bottom: screen_top + tip_h - virtual_bounds.top as f32,
        };
        let radius = metrics::scale_dpi(theme.metrics.badge_radius, dpi);

        self.draw_frosted_panel(
            rect,
            radius,
            theme.colors.surface_card.with_alpha(0.95),
            dpi,
        );

        let wide = to_wide_slice(tip);
        self.set_color(theme.colors.text_primary);
        self.rt.DrawText(
            &wide,
            &fmt,
            &rect,
            &self.brush,
            D2D1_DRAW_TEXT_OPTIONS_CLIP,
            DWRITE_MEASURING_MODE_NATURAL,
        );
    }

    unsafe fn draw_toast(
        &self,
        toast: &ToastBanner,
        virtual_bounds: ScreenRect,
        mon_bounds: ScreenRect,
        dpi: u32,
    ) {
        let theme = DARK_FROSTED_GLASS;
        let font_size = metrics::scale_dpi(12.5, dpi);
        let Some(fmt) = self.create_text_format(
            theme.fonts.primary_ui,
            font_size,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            false,
        ) else {
            return;
        };

        let text_w = self.measure_text_width(&toast.text, &fmt);
        let dot_r = metrics::scale_dpi(4.0, dpi);
        let pad_x = metrics::scale_dpi(12.0, dpi);
        let dot_gap = metrics::scale_dpi(8.0, dpi);
        let toast_w = (pad_x * 2.0 + dot_r * 2.0 + dot_gap + text_w).ceil();
        let toast_h = metrics::scale_dpi(32.0, dpi).ceil();

        let screen_left = (mon_bounds.left + mon_bounds.right) as f32 * 0.5 - toast_w * 0.5;
        let screen_top = (mon_bounds.top as f32) + metrics::scale_dpi(28.0, dpi);

        let rect = D2D_RECT_F {
            left: screen_left - virtual_bounds.left as f32,
            top: screen_top - virtual_bounds.top as f32,
            right: screen_left + toast_w - virtual_bounds.left as f32,
            bottom: screen_top + toast_h - virtual_bounds.top as f32,
        };
        let radius = toast_h * 0.5;

        self.draw_frosted_panel(
            rect,
            radius,
            theme.colors.backdrop_graphite.with_alpha(0.94),
            dpi,
        );

        // Status accent rim + glowing status dot.
        let hairline = metrics::scale_dpi(theme.metrics.hairline_width, dpi).max(1.0);
        let rr = D2D1_ROUNDED_RECT {
            rect,
            radiusX: radius,
            radiusY: radius,
        };
        self.set_color(toast.accent.with_alpha(0.45));
        self.rt
            .DrawRoundedRectangle(&rr, &self.brush, hairline, None);

        let dot = D2D1_ELLIPSE {
            point: Vector2::new(rect.left + pad_x + dot_r, (rect.top + rect.bottom) * 0.5),
            radiusX: dot_r,
            radiusY: dot_r,
        };
        self.set_color(toast.accent);
        self.rt.FillEllipse(&dot, &self.brush);

        let text_rect = D2D_RECT_F {
            left: rect.left + pad_x + dot_r * 2.0 + dot_gap,
            top: rect.top,
            right: rect.right - pad_x + metrics::scale_dpi(4.0, dpi),
            bottom: rect.bottom,
        };
        let wide = to_wide_slice(&toast.text);
        self.set_color(theme.colors.text_primary);
        self.rt.DrawText(
            &wide,
            &fmt,
            &text_rect,
            &self.brush,
            D2D1_DRAW_TEXT_OPTIONS_CLIP,
            DWRITE_MEASURING_MODE_NATURAL,
        );
    }
}

/// Computes the physical screen rect of the 11×11 pixel magnifier card near
/// `cursor`, automatically flipping away from monitor edges so it is never clipped.
pub(crate) fn compute_magnifier_rect(
    cursor: (i32, i32),
    monitor_bounds: ScreenRect,
    dpi: u32,
) -> ScreenRect {
    let card_w = metrics::scale_dpi(148.0, dpi).round() as i32;
    let card_h = metrics::scale_dpi(204.0, dpi).round() as i32;
    let off_x = metrics::scale_dpi(18.0, dpi).round() as i32;
    let off_y = metrics::scale_dpi(22.0, dpi).round() as i32;
    let margin = metrics::scale_dpi(10.0, dpi).round() as i32;

    let mut left = cursor.0 + off_x;
    if left + card_w > monitor_bounds.right - margin {
        left = cursor.0 - off_x - card_w;
    }

    let mut top = cursor.1 + off_y;
    if top + card_h > monitor_bounds.bottom - margin {
        top = cursor.1 - off_y - card_h;
    }

    let safe_bounds = ScreenRect::new(
        monitor_bounds.left + margin,
        monitor_bounds.top + margin,
        (monitor_bounds.right - margin).max(monitor_bounds.left + margin),
        (monitor_bounds.bottom - margin).max(monitor_bounds.top + margin),
    );
    ScreenRect::from_xywh(left, top, card_w, card_h).clamp_within(safe_bounds)
}

/// Computes the physical screen rect of the Dark Frosted Glass floating pill
/// toolbar and all 8 action buttons, anchoring cleanly below/above/inside
/// `selection` and clamping within `monitor_bounds`.
pub(crate) fn compute_toolbar_layout(
    selection: ScreenRect,
    monitor_bounds: ScreenRect,
    dpi: u32,
) -> ToolbarLayout {
    let theme = DARK_FROSTED_GLASS;
    let pill_h = metrics::scale_dpi(theme.metrics.toolbar_height, dpi).round() as i32;
    let pad_x = metrics::scale_dpi(6.0, dpi).round() as i32;
    let pad_y = metrics::scale_dpi(4.0, dpi).round() as i32;
    let btn_w = metrics::scale_dpi(34.0, dpi).round() as i32;
    let btn_h = (pill_h - pad_y * 2).max(16);
    let btn_gap = metrics::scale_dpi(2.0, dpi).round() as i32;
    let divider_slot = metrics::scale_dpi(11.0, dpi).round() as i32;
    let anchor_gap = metrics::scale_dpi(10.0, dpi).round() as i32;
    let margin = metrics::scale_dpi(8.0, dpi).round() as i32;
    let tooltip_reserve = metrics::scale_dpi(36.0, dpi).round() as i32;

    // 4 primary buttons + divider + 4 secondary buttons.
    let pill_w = pad_x * 2 + btn_w * 8 + btn_gap * 6 + divider_slot;

    // Prefer right-aligned below selection -> flip above -> fallback inside bottom-right.
    let desired_left = selection.right - pill_w;
    let below_top = selection.bottom + anchor_gap;
    let above_top = selection.top - anchor_gap - pill_h;
    let inside_top = selection.bottom - anchor_gap - pill_h;

    let (top, tooltip_above) = if below_top + pill_h <= monitor_bounds.bottom - margin {
        let tip_above = below_top + pill_h + tooltip_reserve > monitor_bounds.bottom - margin;
        (below_top, tip_above)
    } else if above_top >= monitor_bounds.top + margin {
        (above_top, true)
    } else {
        (inside_top, true)
    };

    let safe_bounds = ScreenRect::new(
        monitor_bounds.left + margin,
        monitor_bounds.top + margin,
        (monitor_bounds.right - margin).max(monitor_bounds.left + margin),
        (monitor_bounds.bottom - margin).max(monitor_bounds.top + margin),
    );
    let pill_rect =
        ScreenRect::from_xywh(desired_left, top, pill_w, pill_h).clamp_within(safe_bounds);

    let mut x = pill_rect.left + pad_x;
    let btn_top = pill_rect.top + pad_y;
    let mut buttons = Vec::with_capacity(ToolbarButtonId::ALL.len());
    let mut divider_x = pill_rect.left;

    for (idx, id) in ToolbarButtonId::ALL.iter().copied().enumerate() {
        buttons.push(ToolbarButtonLayout {
            id,
            rect: ScreenRect::from_xywh(x, btn_top, btn_w, btn_h),
        });
        x += btn_w;
        if idx == 3 {
            divider_x = x + divider_slot / 2;
            x += divider_slot;
        } else if idx < ToolbarButtonId::ALL.len() - 1 {
            x += btn_gap;
        }
    }

    ToolbarLayout {
        pill_rect,
        divider_x,
        buttons,
        tooltip_above,
    }
}

/// Hit-tests the 8 circular resize handles around `selection` using a generous
/// DPI-scaled hit radius so grabbing any edge or corner works immediately.
pub(crate) fn hit_test_handle(
    selection: ScreenRect,
    screen_x: i32,
    screen_y: i32,
    dpi: u32,
) -> Option<ResizeHandle> {
    let hit_r = metrics::scale_dpi(9.0, dpi).round() as i32;
    let hit_r2 = hit_r * hit_r;
    for handle in ResizeHandle::ALL {
        let (hx, hy) = handle.position_on(selection);
        let dx = screen_x - hx;
        let dy = screen_y - hy;
        if dx * dx + dy * dy <= hit_r2 {
            return Some(handle);
        }
    }
    None
}

/// Applies an interactive handle resize from `orig` toward `(cursor_x, cursor_y)`.
pub(crate) fn apply_resize(
    orig: ScreenRect,
    handle: ResizeHandle,
    cursor_x: i32,
    cursor_y: i32,
    bounds: ScreenRect,
) -> ScreenRect {
    let cx = cursor_x.clamp(bounds.left, bounds.right);
    let cy = cursor_y.clamp(bounds.top, bounds.bottom);
    let mut r = orig.normalized();
    match handle {
        ResizeHandle::North => r.top = cy,
        ResizeHandle::South => r.bottom = cy,
        ResizeHandle::West => r.left = cx,
        ResizeHandle::East => r.right = cx,
        ResizeHandle::NorthWest => {
            r.left = cx;
            r.top = cy;
        }
        ResizeHandle::NorthEast => {
            r.right = cx;
            r.top = cy;
        }
        ResizeHandle::SouthWest => {
            r.left = cx;
            r.bottom = cy;
        }
        ResizeHandle::SouthEast => {
            r.right = cx;
            r.bottom = cy;
        }
    }
    r.normalized().intersect(bounds)
}

fn monitor_bounds_and_dpi(point: (i32, i32), fallback: ScreenRect) -> (ScreenRect, u32) {
    unsafe {
        let hmon = MonitorFromPoint(
            POINT {
                x: point.0,
                y: point.1,
            },
            MONITOR_DEFAULTTONEAREST,
        );
        let mut mon_rect = fallback;
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(hmon, &mut info).as_bool() {
            let r = ScreenRect::new(
                info.rcMonitor.left,
                info.rcMonitor.top,
                info.rcMonitor.right,
                info.rcMonitor.bottom,
            );
            if !r.is_empty() {
                mon_rect = r;
            }
        }
        let mut dpi_x = 96u32;
        let mut dpi_y = 96u32;
        let dpi = if GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y).is_ok() {
            dpi_x.max(96)
        } else {
            96
        };
        (mon_rect, dpi)
    }
}

#[inline]
fn lparam_x(lp: LPARAM) -> i32 {
    (lp.0 & 0xFFFF) as i16 as i32
}

#[inline]
fn lparam_y(lp: LPARAM) -> i32 {
    ((lp.0 >> 16) & 0xFFFF) as i16 as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn magnifier_flips_away_from_right_and_bottom_edges_at_150_dpi() {
        let mon = ScreenRect::new(0, 0, 2560, 1600);
        let dpi = 144; // 150% scaling on 2560x1600 laptop

        // Center of screen -> placed bottom-right of cursor.
        let center_mag = compute_magnifier_rect((1000, 700), mon, dpi);
        assert!(center_mag.left > 1000);
        assert!(center_mag.top > 700);
        assert!(center_mag.right <= mon.right);
        assert!(center_mag.bottom <= mon.bottom);

        // Near bottom-right corner -> flips to top-left of cursor and stays fully inside monitor.
        let corner_mag = compute_magnifier_rect((2540, 1580), mon, dpi);
        assert!(corner_mag.right < 2540);
        assert!(corner_mag.bottom < 1580);
        assert!(corner_mag.left >= mon.left);
        assert!(corner_mag.top >= mon.top);
        assert!(corner_mag.right <= mon.right);
        assert!(corner_mag.bottom <= mon.bottom);
    }

    #[test]
    fn toolbar_anchors_below_flips_above_and_falls_back_inside_fullscreen() {
        let mon = ScreenRect::new(0, 0, 2560, 1600);
        let dpi = 144;

        // Normal mid-screen selection -> toolbar below selection.
        let sel_mid = ScreenRect::new(600, 400, 1400, 900);
        let tb_mid = compute_toolbar_layout(sel_mid, mon, dpi);
        assert!(tb_mid.pill_rect.top > sel_mid.bottom);
        assert_eq!(tb_mid.buttons.len(), 8);
        assert!(tb_mid.pill_rect.right <= mon.right);
        assert!(tb_mid.divider_x > tb_mid.buttons[3].rect.right);
        assert!(tb_mid.divider_x < tb_mid.buttons[4].rect.left);

        // Selection touching bottom edge -> flips cleanly above selection.
        let sel_bottom = ScreenRect::new(600, 1000, 1400, 1595);
        let tb_bottom = compute_toolbar_layout(sel_bottom, mon, dpi);
        assert!(tb_bottom.pill_rect.bottom < sel_bottom.top);
        assert!(tb_bottom.tooltip_above);

        // Fullscreen selection -> stays inside monitor near bottom-right.
        let tb_full = compute_toolbar_layout(mon, mon, dpi);
        assert!(tb_full.pill_rect.top >= mon.top);
        assert!(tb_full.pill_rect.bottom <= mon.bottom);
        assert!(tb_full.pill_rect.left >= mon.left);
        assert!(tb_full.pill_rect.right <= mon.right);
    }

    #[test]
    fn handle_hit_test_and_resize_work_immediately_on_locked_rect() {
        let mon = ScreenRect::new(0, 0, 2560, 1600);
        let sel = ScreenRect::new(400, 300, 1000, 800);

        assert_eq!(
            hit_test_handle(sel, 1000, 800, 144),
            Some(ResizeHandle::SouthEast)
        );
        assert_eq!(
            hit_test_handle(sel, 700, 300, 144),
            Some(ResizeHandle::North)
        );
        assert_eq!(hit_test_handle(sel, 700, 550, 144), None);

        let resized = apply_resize(sel, ResizeHandle::SouthEast, 1200, 950, mon);
        assert_eq!(resized, ScreenRect::new(400, 300, 1200, 950));
    }
}
