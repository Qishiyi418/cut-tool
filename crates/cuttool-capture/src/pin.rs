//! Borderless TopMost Direct2D Screen Pin window.
//!
//! Features:
//! - Win11 DWM rounded corners (`DWMWCP_ROUND`), dark chrome, and crisp specular border
//! - Drag anywhere on the image to reposition
//! - Smooth mouse-wheel zoom (`25%`–`400%`) anchored around the cursor
//! - `Ctrl + wheel` opacity adjustment (`20%`–`100%`) with transient frosted micro-badge
//! - Double-click or `Esc` to close cleanly (`PinAction::Closed`)
//! - Live swap between original and in-place translated images via [`PinHandle`]
//! - Translucent dark glass hover micro-toolbar at bottom-center + right-click menu

use std::ffi::c_void;
use std::mem::size_of;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex, Once};
use std::time::{Duration, Instant};

use cuttool_common::theme::{metrics, ColorToken, DARK_FROSTED_GLASS};
use tracing::{debug, warn};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{
    COLORREF, D2DERR_RECREATE_TARGET, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_IGNORE, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_PIXEL_FORMAT, D2D_RECT_F,
    D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Bitmap, ID2D1DCRenderTarget, ID2D1Factory, ID2D1RenderTarget,
    ID2D1SolidColorBrush, ID2D1StrokeStyle, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
    D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, D2D1_BITMAP_PROPERTIES, D2D1_DRAW_TEXT_OPTIONS_CLIP,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_FEATURE_LEVEL_DEFAULT, D2D1_RENDER_TARGET_PROPERTIES,
    D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1_RENDER_TARGET_USAGE_NONE, D2D1_ROUNDED_RECT,
    D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL,
    DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_MEASURING_MODE_NATURAL,
    DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_METRICS,
    DWRITE_WORD_WRAPPING_NO_WRAP,
};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE,
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, EndPaint,
    InvalidateRect, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP,
    HDC, HGDIOBJ, PAINTSTRUCT, SRCCOPY,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT, VK_0,
    VK_C, VK_CONTROL, VK_ESCAPE, VK_O, VK_S, VK_SPACE, VK_T,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    DispatchMessageW, GetClientRect, GetCursorPos, GetMessageW, GetWindowLongPtrW, GetWindowRect,
    KillTimer, LoadCursorW, PostMessageW, PostQuitMessage, RegisterClassExW, SetCursor,
    SetForegroundWindow, SetLayeredWindowAttributes, SetTimer, SetWindowLongPtrW, SetWindowPos,
    ShowWindow, TrackPopupMenu, TranslateMessage, CREATESTRUCTW, CS_DBLCLKS, CS_HREDRAW,
    CS_VREDRAW, GWLP_USERDATA, HCURSOR, HWND_TOPMOST, IDC_ARROW, IDC_HAND, IDC_SIZEALL, LWA_ALPHA,
    MF_CHECKED, MF_SEPARATOR, MF_STRING, MSG, SWP_NOACTIVATE, SWP_NOSIZE, SW_SHOW, TPM_LEFTALIGN,
    TPM_NONOTIFY, TPM_RETURNCMD, TPM_TOPALIGN, WM_APP, WM_CLOSE, WM_DESTROY, WM_ERASEBKGND,
    WM_KEYDOWN, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL,
    WM_NCCREATE, WM_PAINT, WM_PRINTCLIENT, WM_RBUTTONUP, WM_SETCURSOR, WM_SIZE, WM_TIMER,
    WNDCLASSEXW, WS_EX_LAYERED, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

use crate::icons::{create_round_stroke_style, draw_icon, ToolbarIcon};
use crate::types::{
    color_f, ensure_per_monitor_dpi_awareness, to_wide_null, to_wide_slice, CaptureError,
    CapturedImage, PinAction, ScreenRect,
};

const PIN_CLASS_NAME: PCWSTR = w!("CutToolPinWindowV3");
const WM_MOUSELEAVE_MSG: u32 = 0x02A3;
const WM_PIN_SYNC_STATE: u32 = WM_APP + 101;
const WM_PIN_CLOSE_REQ: u32 = WM_APP + 102;

const TIMER_BADGE_DISMISS: usize = 1;
const BADGE_DURATION: Duration = Duration::from_millis(1100);

const MIN_ZOOM: f32 = 0.25;
const MAX_ZOOM: f32 = 4.00;
const ZOOM_STEP_FACTOR: f32 = 1.12;
const MIN_OPACITY: f32 = 0.20;
const MAX_OPACITY: f32 = 1.00;
const OPACITY_STEP: f32 = 0.05;
const MIN_PIN_DIM: i32 = 48;

const MENU_CMD_COPY: usize = 1001;
const MENU_CMD_OCR: usize = 1002;
const MENU_CMD_TRANSLATE: usize = 1003;
const MENU_CMD_TOGGLE_INPLACE: usize = 1004;
const MENU_CMD_RESET_ZOOM: usize = 1005;
const MENU_CMD_OPACITY_100: usize = 1006;
const MENU_CMD_OPACITY_75: usize = 1007;
const MENU_CMD_OPACITY_50: usize = 1008;
const MENU_CMD_SAVE: usize = 1009;
const MENU_CMD_CLOSE: usize = 1010;

/// Thread-safe handle to a live floating Screen Pin window.
#[derive(Clone)]
pub struct PinHandle {
    hwnd_raw: isize,
    alive: Arc<AtomicBool>,
    inbox: Arc<Mutex<PinInbox>>,
}

impl std::fmt::Debug for PinHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PinHandle")
            .field("hwnd", &self.hwnd_raw)
            .field("alive", &self.alive.load(Ordering::Relaxed))
            .finish()
    }
}

impl PinHandle {
    /// Replaces or attaches an in-place translated image to this Pin window and
    /// switches the display to show it immediately.
    pub fn set_translated_image(&self, img: CapturedImage) {
        if !self.alive.load(Ordering::Acquire) {
            return;
        }
        if let Ok(mut inbox) = self.inbox.lock() {
            inbox.pending_translated = Some(img);
            inbox.pending_show_translated = Some(true);
        }
        unsafe {
            let _ = PostMessageW(
                Some(HWND(self.hwnd_raw as *mut c_void)),
                WM_PIN_SYNC_STATE,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }

    /// Switches whether the Pin displays the translated image (`true`) or the
    /// original screenshot (`false`), if a translated image is available.
    pub fn set_show_translated(&self, show: bool) {
        if !self.alive.load(Ordering::Acquire) {
            return;
        }
        if let Ok(mut inbox) = self.inbox.lock() {
            inbox.pending_show_translated = Some(show);
        }
        unsafe {
            let _ = PostMessageW(
                Some(HWND(self.hwnd_raw as *mut c_void)),
                WM_PIN_SYNC_STATE,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }

    /// Requests the Pin window to close cleanly and release its resources.
    pub fn close(&self) {
        if !self.alive.load(Ordering::Acquire) {
            return;
        }
        unsafe {
            let _ = PostMessageW(
                Some(HWND(self.hwnd_raw as *mut c_void)),
                WM_PIN_CLOSE_REQ,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }

    /// Returns the raw Win32 `HWND` value of this Pin window.
    #[inline]
    pub fn hwnd(&self) -> isize {
        self.hwnd_raw
    }
}

struct PinInbox {
    pending_translated: Option<CapturedImage>,
    pending_show_translated: Option<bool>,
}

/// Spawns a borderless TopMost Direct2D Screen Pin window displaying `image`
/// (and optionally a `translated_image` for instant in-place toggle) at
/// `initial_rect`, returning a [`PinHandle`] immediately once the window is live.
pub fn spawn_pin_window(
    image: CapturedImage,
    translated_image: Option<CapturedImage>,
    initial_rect: ScreenRect,
    on_action: Box<dyn Fn(PinAction) + Send + 'static>,
) -> Result<PinHandle, CaptureError> {
    if image.width == 0 || image.height == 0 {
        return Err(CaptureError::InvalidImage(
            "cannot pin an empty image".to_string(),
        ));
    }
    ensure_per_monitor_dpi_awareness();
    register_pin_window_class()?;

    let alive = Arc::new(AtomicBool::new(true));
    let inbox = Arc::new(Mutex::new(PinInbox {
        pending_translated: None,
        pending_show_translated: None,
    }));

    let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<isize, CaptureError>>(1);
    let alive_thread = Arc::clone(&alive);
    let inbox_thread = Arc::clone(&inbox);

    std::thread::Builder::new()
        .name("cuttool-pin".to_string())
        .spawn(move || {
            run_pin_window_thread(
                image,
                translated_image,
                initial_rect,
                on_action,
                alive_thread,
                inbox_thread,
                ready_tx,
            );
        })
        .map_err(|e| CaptureError::Pin(format!("failed to spawn pin window thread: {e}")))?;

    let hwnd_raw = ready_rx
        .recv()
        .map_err(|_| CaptureError::Pin("pin window thread terminated during init".to_string()))??;

    Ok(PinHandle {
        hwnd_raw,
        alive,
        inbox,
    })
}

fn register_pin_window_class() -> Result<(), CaptureError> {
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
        let hcursor = LoadCursorW(None, IDC_ARROW).unwrap_or(HCURSOR::default());
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
            lpfnWndProc: Some(pin_wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance,
            hIcon: Default::default(),
            hCursor: hcursor,
            hbrBackground: Default::default(),
            lpszMenuName: PCWSTR::null(),
            lpszClassName: PIN_CLASS_NAME,
            hIconSm: Default::default(),
        };
        if RegisterClassExW(&wc) == 0 {
            let err = windows::core::Error::from_win32();
            if err.code().0 as u32 != 0x8007_0582 {
                reg_err = Some(CaptureError::Pin(format!("RegisterClassExW failed: {err}")));
            }
        }
    });

    if let Some(err) = reg_err {
        Err(err)
    } else {
        Ok(())
    }
}

fn run_pin_window_thread(
    image: CapturedImage,
    translated_image: Option<CapturedImage>,
    initial_rect: ScreenRect,
    on_action: Box<dyn Fn(PinAction) + Send + 'static>,
    alive: Arc<AtomicBool>,
    inbox: Arc<Mutex<PinInbox>>,
    ready_tx: mpsc::SyncSender<Result<isize, CaptureError>>,
) {
    let norm = initial_rect.normalized();
    let base_w = image.width.max(1) as i32;
    let base_h = image.height.max(1) as i32;
    let init_w = if norm.width() >= MIN_PIN_DIM {
        norm.width()
    } else {
        base_w.max(MIN_PIN_DIM)
    };
    let init_h = if norm.height() >= MIN_PIN_DIM {
        norm.height()
    } else {
        base_h.max(MIN_PIN_DIM)
    };
    let init_zoom = ((init_w as f32) / (base_w as f32)).clamp(MIN_ZOOM, MAX_ZOOM);
    let show_translated = translated_image.is_some();

    let mut state = Box::new(PinState {
        hwnd: HWND::default(),
        original: image,
        translated: translated_image,
        show_translated,
        zoom: init_zoom,
        opacity: 1.0,
        hovered: false,
        tracking_leave: false,
        dragging: false,
        drag_start_cursor: (0, 0),
        drag_start_origin: (norm.left, norm.top),
        hovered_btn: None,
        pressed_btn: None,
        badge: None,
        renderer: None,
        inbox,
        on_action,
        closed_emitted: false,
    });

    let hinstance = match unsafe { GetModuleHandleW(None) } {
        Ok(h) => HINSTANCE(h.0),
        Err(err) => {
            alive.store(false, Ordering::Release);
            let _ = ready_tx.send(Err(err.into()));
            return;
        }
    };

    let hwnd = match unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED,
            PIN_CLASS_NAME,
            w!("CutTool Pin"),
            WS_POPUP,
            norm.left,
            norm.top,
            init_w,
            init_h,
            None,
            None,
            Some(hinstance),
            Some(state.as_mut() as *mut PinState as *const c_void),
        )
    } {
        Ok(h) => h,
        Err(err) => {
            alive.store(false, Ordering::Release);
            let _ = ready_tx.send(Err(err.into()));
            return;
        }
    };

    state.hwnd = hwnd;
    apply_pin_dwm_chrome(hwnd);
    unsafe {
        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA);
    }

    match PinRenderer::new(&state.original, state.translated.as_ref()) {
        Ok(renderer) => state.renderer = Some(renderer),
        Err(err) => {
            alive.store(false, Ordering::Release);
            unsafe {
                let _ = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                let _ = DestroyWindow(hwnd);
            }
            let _ = ready_tx.send(Err(err));
            return;
        }
    }

    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = InvalidateRect(Some(hwnd), None, false);
    }

    let _ = ready_tx.send(Ok(hwnd.0 as isize));

    let mut msg = MSG::default();
    while unsafe { GetMessageW(&mut msg, None, 0, 0).as_bool() } {
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    // Explicitly drop Direct2D GPU resources and mark handle dead before thread exits.
    state.renderer = None;
    alive.store(false, Ordering::Release);
    state.emit_closed_once();
    debug!("pin window thread exited cleanly");
}

fn apply_pin_dwm_chrome(hwnd: HWND) {
    unsafe {
        let dark: u32 = 1;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark as *const u32 as *const c_void,
            size_of::<u32>() as u32,
        );

        let corner = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner as *const _ as *const c_void,
            size_of::<u32>() as u32,
        );

        let border_color = DARK_FROSTED_GLASS.colors.surface_active.to_colorref();
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR,
            &border_color as *const u32 as *const c_void,
            size_of::<u32>() as u32,
        );
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PinButtonId {
    Copy,
    Ocr,
    Translate,
    ToggleInPlace,
    Save,
    Close,
}

impl PinButtonId {
    fn icon(self) -> ToolbarIcon {
        match self {
            Self::Copy => ToolbarIcon::Copy,
            Self::Ocr => ToolbarIcon::Ocr,
            Self::Translate => ToolbarIcon::Translate,
            Self::ToggleInPlace => ToolbarIcon::ToggleInPlace,
            Self::Save => ToolbarIcon::Save,
            Self::Close => ToolbarIcon::Cancel,
        }
    }

    fn is_danger(self) -> bool {
        matches!(self, Self::Close)
    }
}

struct PinButtonRect {
    id: PinButtonId,
    rect: D2D_RECT_F,
}

struct PinToolbarLayout {
    pill_rect: D2D_RECT_F,
    buttons: Vec<PinButtonRect>,
    icon_size: f32,
}

struct PinBadge {
    text: String,
    expires_at: Instant,
}

struct PinState {
    hwnd: HWND,
    original: CapturedImage,
    translated: Option<CapturedImage>,
    show_translated: bool,
    zoom: f32,
    opacity: f32,
    hovered: bool,
    tracking_leave: bool,
    dragging: bool,
    drag_start_cursor: (i32, i32),
    drag_start_origin: (i32, i32),
    hovered_btn: Option<PinButtonId>,
    pressed_btn: Option<PinButtonId>,
    badge: Option<PinBadge>,
    renderer: Option<PinRenderer>,
    inbox: Arc<Mutex<PinInbox>>,
    on_action: Box<dyn Fn(PinAction) + Send + 'static>,
    closed_emitted: bool,
}

impl PinState {
    fn active_image(&self) -> &CapturedImage {
        if self.show_translated {
            self.translated.as_ref().unwrap_or(&self.original)
        } else {
            &self.original
        }
    }

    fn window_screen_rect(&self) -> ScreenRect {
        let mut r = RECT::default();
        if unsafe { GetWindowRect(self.hwnd, &mut r) }.is_ok() {
            ScreenRect::new(r.left, r.top, r.right, r.bottom)
        } else {
            ScreenRect::default()
        }
    }

    fn client_size(&self) -> (u32, u32) {
        let mut r = RECT::default();
        if unsafe { GetClientRect(self.hwnd, &mut r) }.is_ok() {
            (
                (r.right - r.left).max(1) as u32,
                (r.bottom - r.top).max(1) as u32,
            )
        } else {
            (self.original.width.max(1), self.original.height.max(1))
        }
    }

    fn dpi(&self) -> u32 {
        unsafe { GetDpiForWindow(self.hwnd).max(96) }
    }

    fn toolbar_layout(&self) -> Option<PinToolbarLayout> {
        if !self.hovered || self.dragging {
            return None;
        }
        let (cw, ch) = self.client_size();
        let dpi = self.dpi();
        let has_translated = self.translated.is_some();

        let mut ids = Vec::with_capacity(6);
        ids.push(PinButtonId::Copy);
        ids.push(PinButtonId::Ocr);
        ids.push(PinButtonId::Translate);
        if has_translated {
            ids.push(PinButtonId::ToggleInPlace);
        }
        ids.push(PinButtonId::Save);
        ids.push(PinButtonId::Close);

        // Scale down gracefully when pinned window is very narrow.
        let count = ids.len() as f32;
        let max_pill_w = (cw as f32 - metrics::scale_dpi(12.0, dpi)).max(40.0);
        let nominal_btn = metrics::scale_dpi(28.0, dpi);
        let nominal_gap = metrics::scale_dpi(2.0, dpi);
        let nominal_pad_x = metrics::scale_dpi(5.0, dpi);
        let nominal_w = nominal_pad_x * 2.0 + count * nominal_btn + (count - 1.0) * nominal_gap;
        let shrink = (max_pill_w / nominal_w).min(1.0);

        let btn_w = (nominal_btn * shrink).max(14.0);
        let btn_h = (metrics::scale_dpi(26.0, dpi) * shrink).max(14.0);
        let gap = nominal_gap * shrink;
        let pad_x = nominal_pad_x * shrink;
        let pad_y = metrics::scale_dpi(4.0, dpi) * shrink;
        let pill_w = pad_x * 2.0 + count * btn_w + (count - 1.0) * gap;
        let pill_h = btn_h + pad_y * 2.0;

        if pill_h + metrics::scale_dpi(8.0, dpi) > ch as f32 {
            return None;
        }

        let pill_left = ((cw as f32) - pill_w) * 0.5;
        let pill_bottom = (ch as f32) - metrics::scale_dpi(8.0, dpi);
        let pill_top = (pill_bottom - pill_h).max(metrics::scale_dpi(4.0, dpi));

        let mut buttons = Vec::with_capacity(ids.len());
        let mut x = pill_left + pad_x;
        for id in ids {
            buttons.push(PinButtonRect {
                id,
                rect: D2D_RECT_F {
                    left: x,
                    top: pill_top + pad_y,
                    right: x + btn_w,
                    bottom: pill_top + pad_y + btn_h,
                },
            });
            x += btn_w + gap;
        }

        Some(PinToolbarLayout {
            pill_rect: D2D_RECT_F {
                left: pill_left,
                top: pill_top,
                right: pill_left + pill_w,
                bottom: pill_top + pill_h,
            },
            buttons,
            icon_size: (metrics::scale_dpi(14.5, dpi) * shrink).max(9.0),
        })
    }

    fn show_badge(&mut self, text: String) {
        self.badge = Some(PinBadge {
            text,
            expires_at: Instant::now() + BADGE_DURATION,
        });
        unsafe {
            let _ = SetTimer(
                Some(self.hwnd),
                TIMER_BADGE_DISMISS,
                BADGE_DURATION.as_millis() as u32,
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

    fn emit_closed_once(&mut self) {
        if !self.closed_emitted {
            self.closed_emitted = true;
            (self.on_action)(PinAction::Closed);
        }
    }

    fn request_close(&mut self) {
        self.emit_closed_once();
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }

    fn trigger_button(&mut self, id: PinButtonId) {
        match id {
            PinButtonId::Copy => {
                (self.on_action)(PinAction::Copy(self.active_image().clone()));
                self.show_badge("已复制".to_string());
            }
            PinButtonId::Ocr => {
                let rect = self.window_screen_rect();
                (self.on_action)(PinAction::Ocr(self.active_image().clone(), rect));
            }
            PinButtonId::Translate => {
                let rect = self.window_screen_rect();
                (self.on_action)(PinAction::Translate(self.active_image().clone(), rect));
            }
            PinButtonId::ToggleInPlace => {
                if self.translated.is_some() {
                    self.show_translated = !self.show_translated;
                    self.show_badge(if self.show_translated {
                        "译图".to_string()
                    } else {
                        "原图".to_string()
                    });
                    (self.on_action)(PinAction::ToggleInPlace);
                }
            }
            PinButtonId::Save => {
                (self.on_action)(PinAction::Save(self.active_image().clone()));
            }
            PinButtonId::Close => {
                self.request_close();
            }
        }
    }

    fn sync_from_inbox(&mut self) {
        let (new_translated, new_show) = match self.inbox.lock() {
            Ok(mut guard) => (
                guard.pending_translated.take(),
                guard.pending_show_translated.take(),
            ),
            Err(_) => return,
        };

        let mut changed = false;
        if let Some(img) = new_translated {
            if let Some(renderer) = self.renderer.as_mut() {
                if let Err(err) = renderer.upload_translated(&img) {
                    warn!(error = %err, "failed to upload translated pin bitmap");
                }
            }
            self.translated = Some(img);
            changed = true;
        }
        if let Some(show) = new_show {
            if show && self.translated.is_some() {
                self.show_translated = true;
                self.show_badge("译图".to_string());
                changed = true;
            } else if !show {
                self.show_translated = false;
                self.show_badge("原图".to_string());
                changed = true;
            }
        }
        if changed {
            self.invalidate();
        }
    }

    fn apply_opacity(&mut self, opacity: f32) {
        self.opacity = opacity.clamp(MIN_OPACITY, MAX_OPACITY);
        let alpha = (self.opacity * 255.0).round().clamp(1.0, 255.0) as u8;
        unsafe {
            let _ = SetLayeredWindowAttributes(self.hwnd, COLORREF(0), alpha, LWA_ALPHA);
        }
        let pct = (self.opacity * 100.0).round() as i32;
        self.show_badge(format!("{pct}%"));
    }

    fn apply_zoom(&mut self, new_zoom: f32, anchor_screen: Option<(i32, i32)>) {
        let clamped = new_zoom.clamp(MIN_ZOOM, MAX_ZOOM);
        // Snap gently to 100% when passing near 1.0.
        let snapped = if (clamped - 1.0).abs() < 0.03 {
            1.0
        } else {
            clamped
        };

        let old_rect = self.window_screen_rect();
        let old_w = old_rect.width().max(1);
        let old_h = old_rect.height().max(1);

        let new_w = ((self.original.width as f32) * snapped)
            .round()
            .max(MIN_PIN_DIM as f32) as i32;
        let new_h = ((self.original.height as f32) * snapped)
            .round()
            .max(MIN_PIN_DIM as f32) as i32;

        let (ax, ay) = anchor_screen.unwrap_or((
            (old_rect.left + old_rect.right) / 2,
            (old_rect.top + old_rect.bottom) / 2,
        ));
        let rel_x = ((ax - old_rect.left) as f32 / old_w as f32).clamp(0.0, 1.0);
        let rel_y = ((ay - old_rect.top) as f32 / old_h as f32).clamp(0.0, 1.0);

        let new_left = ax - (rel_x * new_w as f32).round() as i32;
        let new_top = ay - (rel_y * new_h as f32).round() as i32;

        self.zoom = snapped;
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                Some(HWND_TOPMOST),
                new_left,
                new_top,
                new_w,
                new_h,
                SWP_NOACTIVATE,
            );
        }

        let pct = (self.zoom * 100.0).round() as i32;
        self.show_badge(format!("{pct}%"));
    }

    fn on_mouse_wheel(&mut self, wheel_delta: i16, cursor_screen: (i32, i32)) {
        let notches = (wheel_delta as f32) / 120.0;
        let ctrl = unsafe { (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0 };
        if ctrl {
            self.apply_opacity(self.opacity + notches * OPACITY_STEP);
        } else {
            let factor = ZOOM_STEP_FACTOR.powf(notches);
            self.apply_zoom(self.zoom * factor, Some(cursor_screen));
        }
    }

    fn on_lbutton_down(&mut self, client_x: i32, client_y: i32) {
        let fx = client_x as f32;
        let fy = client_y as f32;

        if let Some(tb) = self.toolbar_layout() {
            if let Some(btn) = tb.buttons.iter().find(|b| point_in_rect_f(fx, fy, b.rect)) {
                self.pressed_btn = Some(btn.id);
                self.hovered_btn = Some(btn.id);
                unsafe {
                    SetCapture(self.hwnd);
                }
                self.invalidate();
                return;
            }
            if point_in_rect_f(fx, fy, tb.pill_rect) {
                return;
            }
        }

        // Start dragging the pin window smoothly anywhere on the image.
        let mut cursor_pt = POINT::default();
        let _ = unsafe { GetCursorPos(&mut cursor_pt) };
        let rect = self.window_screen_rect();
        self.dragging = true;
        self.drag_start_cursor = (cursor_pt.x, cursor_pt.y);
        self.drag_start_origin = (rect.left, rect.top);
        self.hovered_btn = None;
        unsafe {
            SetCapture(self.hwnd);
        }
        self.invalidate();
    }

    fn on_mouse_move(&mut self, client_x: i32, client_y: i32) {
        if !self.hovered {
            self.hovered = true;
        }
        if !self.tracking_leave {
            let mut tme = TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: self.hwnd,
                dwHoverTime: 0,
            };
            if unsafe { TrackMouseEvent(&mut tme) }.is_ok() {
                self.tracking_leave = true;
            }
        }

        if self.dragging {
            let mut cursor_pt = POINT::default();
            if unsafe { GetCursorPos(&mut cursor_pt) }.is_ok() {
                let nx = self.drag_start_origin.0 + (cursor_pt.x - self.drag_start_cursor.0);
                let ny = self.drag_start_origin.1 + (cursor_pt.y - self.drag_start_cursor.1);
                unsafe {
                    let _ = SetWindowPos(
                        self.hwnd,
                        Some(HWND_TOPMOST),
                        nx,
                        ny,
                        0,
                        0,
                        SWP_NOSIZE | SWP_NOACTIVATE,
                    );
                }
            }
            return;
        }

        let fx = client_x as f32;
        let fy = client_y as f32;
        if let Some(pressed) = self.pressed_btn {
            self.hovered_btn = self.toolbar_layout().and_then(|tb| {
                tb.buttons
                    .iter()
                    .find(|b| b.id == pressed && point_in_rect_f(fx, fy, b.rect))
                    .map(|b| b.id)
            });
        } else {
            self.hovered_btn = self.toolbar_layout().and_then(|tb| {
                tb.buttons
                    .iter()
                    .find(|b| point_in_rect_f(fx, fy, b.rect))
                    .map(|b| b.id)
            });
        }
        self.invalidate();
    }

    fn on_lbutton_up(&mut self, client_x: i32, client_y: i32) {
        unsafe {
            let _ = ReleaseCapture();
        }
        if self.dragging {
            self.dragging = false;
            self.invalidate();
            return;
        }

        if let Some(pressed) = self.pressed_btn.take() {
            let fx = client_x as f32;
            let fy = client_y as f32;
            let inside = self
                .toolbar_layout()
                .map(|tb| {
                    tb.buttons
                        .iter()
                        .any(|b| b.id == pressed && point_in_rect_f(fx, fy, b.rect))
                })
                .unwrap_or(false);
            if inside {
                self.trigger_button(pressed);
                return;
            }
            self.invalidate();
        }
    }

    fn on_rbutton_up(&mut self) {
        let mut cursor = POINT::default();
        if unsafe { GetCursorPos(&mut cursor) }.is_err() {
            return;
        }

        let cmd = unsafe {
            let Ok(menu) = CreatePopupMenu() else {
                return;
            };
            let _ = AppendMenuW(menu, MF_STRING, MENU_CMD_COPY, w!("复制图片\tCtrl+C"));
            let _ = AppendMenuW(menu, MF_STRING, MENU_CMD_OCR, w!("识别文字 (OCR)\tO"));
            let _ = AppendMenuW(menu, MF_STRING, MENU_CMD_TRANSLATE, w!("翻译图片\tT"));
            if self.translated.is_some() {
                let flags = if self.show_translated {
                    MF_STRING | MF_CHECKED
                } else {
                    MF_STRING
                };
                let _ = AppendMenuW(
                    menu,
                    flags,
                    MENU_CMD_TOGGLE_INPLACE,
                    w!("显示原位译图\tSpace"),
                );
            }
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(
                menu,
                MF_STRING,
                MENU_CMD_RESET_ZOOM,
                w!("重置 100% 缩放\t0"),
            );
            let _ = AppendMenuW(menu, MF_STRING, MENU_CMD_OPACITY_100, w!("不透明度 100%"));
            let _ = AppendMenuW(menu, MF_STRING, MENU_CMD_OPACITY_75, w!("不透明度 75%"));
            let _ = AppendMenuW(menu, MF_STRING, MENU_CMD_OPACITY_50, w!("不透明度 50%"));
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(menu, MF_STRING, MENU_CMD_SAVE, w!("保存图片\tCtrl+S"));
            let _ = AppendMenuW(menu, MF_STRING, MENU_CMD_CLOSE, w!("关闭贴图\tEsc"));

            let _ = SetForegroundWindow(self.hwnd);
            let selected = TrackPopupMenu(
                menu,
                TPM_LEFTALIGN | TPM_TOPALIGN | TPM_RETURNCMD | TPM_NONOTIFY,
                cursor.x,
                cursor.y,
                None,
                self.hwnd,
                None,
            );
            let _ = DestroyMenu(menu);
            selected.0 as usize
        };

        match cmd {
            MENU_CMD_COPY => self.trigger_button(PinButtonId::Copy),
            MENU_CMD_OCR => self.trigger_button(PinButtonId::Ocr),
            MENU_CMD_TRANSLATE => self.trigger_button(PinButtonId::Translate),
            MENU_CMD_TOGGLE_INPLACE => self.trigger_button(PinButtonId::ToggleInPlace),
            MENU_CMD_RESET_ZOOM => {
                self.apply_zoom(1.0, None);
                self.apply_opacity(1.0);
            }
            MENU_CMD_OPACITY_100 => self.apply_opacity(1.0),
            MENU_CMD_OPACITY_75 => self.apply_opacity(0.75),
            MENU_CMD_OPACITY_50 => self.apply_opacity(0.50),
            MENU_CMD_SAVE => self.trigger_button(PinButtonId::Save),
            MENU_CMD_CLOSE => self.request_close(),
            _ => {}
        }
    }

    fn on_key_down(&mut self, vk: u16) {
        let ctrl = unsafe { (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0 };
        if vk == VK_ESCAPE.0 {
            self.request_close();
        } else if vk == VK_C.0 && ctrl {
            self.trigger_button(PinButtonId::Copy);
        } else if vk == VK_O.0 && !ctrl {
            self.trigger_button(PinButtonId::Ocr);
        } else if vk == VK_T.0 && !ctrl {
            self.trigger_button(PinButtonId::Translate);
        } else if vk == VK_S.0 && ctrl {
            self.trigger_button(PinButtonId::Save);
        } else if vk == VK_SPACE.0 && self.translated.is_some() {
            self.trigger_button(PinButtonId::ToggleInPlace);
        } else if vk == VK_0.0 {
            self.apply_zoom(1.0, None);
            self.apply_opacity(1.0);
        }
    }

    fn on_resize(&mut self, width: u32, height: u32) {
        if width == 0 || height == 0 {
            return;
        }
        self.invalidate();
    }

    fn update_cursor(&self) {
        let cursor_id = if self.dragging {
            IDC_SIZEALL
        } else if self.hovered_btn.is_some() {
            IDC_HAND
        } else {
            IDC_SIZEALL
        };
        unsafe {
            if let Ok(hcursor) = LoadCursorW(None, cursor_id) {
                SetCursor(Some(hcursor));
            }
        }
    }

    fn render_to_hdc(&mut self, target_hdc: HDC) {
        if target_hdc.is_invalid() {
            return;
        }
        if let Some(badge) = &self.badge {
            if Instant::now() >= badge.expires_at {
                self.badge = None;
            }
        }

        let (cw, ch) = self.client_size();
        let dpi = self.dpi();
        let toolbar = self.toolbar_layout();
        let show_translated = self.show_translated && self.translated.is_some();

        let Some(renderer) = self.renderer.as_mut() else {
            return;
        };

        if let Err(err) = renderer.draw_to_hdc(
            target_hdc,
            cw,
            ch,
            dpi,
            show_translated,
            toolbar.as_ref(),
            self.hovered_btn,
            self.pressed_btn,
            self.badge.as_ref(),
        ) {
            if err.code() == D2DERR_RECREATE_TARGET {
                warn!("Direct2D device lost in pin window; recreating DC render target");
                if let Ok(mut new_renderer) =
                    PinRenderer::new(&self.original, self.translated.as_ref())
                {
                    let _ = new_renderer.draw_to_hdc(
                        target_hdc,
                        cw,
                        ch,
                        dpi,
                        show_translated,
                        toolbar.as_ref(),
                        self.hovered_btn,
                        self.pressed_btn,
                        self.badge.as_ref(),
                    );
                    self.renderer = Some(new_renderer);
                }
            }
        }
    }
}

unsafe extern "system" fn pin_wnd_proc(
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

    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut PinState;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let state = &mut *ptr;

    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            if !hdc.is_invalid() {
                state.render_to_hdc(hdc);
            }
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_PRINTCLIENT => {
            let hdc = HDC(wparam.0 as *mut c_void);
            if !hdc.is_invalid() {
                state.render_to_hdc(hdc);
            }
            LRESULT(0)
        }
        WM_SIZE => {
            let w = (lparam.0 & 0xFFFF) as u32;
            let h = ((lparam.0 >> 16) & 0xFFFF) as u32;
            state.on_resize(w, h);
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let cx = (lparam.0 & 0xFFFF) as i16 as i32;
            let cy = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            state.on_mouse_move(cx, cy);
            state.update_cursor();
            LRESULT(0)
        }
        WM_MOUSELEAVE_MSG => {
            state.hovered = false;
            state.tracking_leave = false;
            state.hovered_btn = None;
            state.invalidate();
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let cx = (lparam.0 & 0xFFFF) as i16 as i32;
            let cy = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            state.on_lbutton_down(cx, cy);
            state.update_cursor();
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let cx = (lparam.0 & 0xFFFF) as i16 as i32;
            let cy = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            state.on_lbutton_up(cx, cy);
            state.update_cursor();
            LRESULT(0)
        }
        WM_LBUTTONDBLCLK => {
            let cx = (lparam.0 & 0xFFFF) as i16 as i32;
            let cy = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let on_toolbar = state
                .toolbar_layout()
                .map(|tb| point_in_rect_f(cx as f32, cy as f32, tb.pill_rect))
                .unwrap_or(false);
            if !on_toolbar {
                state.request_close();
            }
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            state.on_rbutton_up();
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) & 0xFFFF) as u16 as i16;
            let sx = (lparam.0 & 0xFFFF) as i16 as i32;
            let sy = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            state.on_mouse_wheel(delta, (sx, sy));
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
            if wparam.0 == TIMER_BADGE_DISMISS {
                let _ = KillTimer(Some(hwnd), TIMER_BADGE_DISMISS);
                state.badge = None;
                state.invalidate();
            }
            LRESULT(0)
        }
        WM_PIN_SYNC_STATE => {
            state.sync_from_inbox();
            LRESULT(0)
        }
        WM_PIN_CLOSE_REQ | WM_CLOSE => {
            state.request_close();
            LRESULT(0)
        }
        WM_DESTROY => {
            let _ = KillTimer(Some(hwnd), TIMER_BADGE_DISMISS);
            state.emit_closed_once();
            state.renderer = None;
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// Cached 32-bit top-down DIBSection memory DC backbuffer bound to
/// `ID2D1DCRenderTarget` so Pin windows render identically in live DWM display,
/// `PrintWindow(..., PW_RENDERFULLCONTENT)`, Alt-Tab, and Task View.
struct PinBackbuffer {
    width: u32,
    height: u32,
    mem_dc: HDC,
    bitmap: HBITMAP,
    old_obj: HGDIOBJ,
}

impl PinBackbuffer {
    fn new(width: u32, height: u32) -> windows::core::Result<Self> {
        let w = width.max(1);
        let h = height.max(1);
        unsafe {
            let mem_dc = CreateCompatibleDC(None);
            if mem_dc.is_invalid() {
                return Err(windows::core::Error::from_win32());
            }

            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w as i32,
                    biHeight: -(h as i32), // top-down 32-bit BGRA DIB
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    biSizeImage: 0,
                    biXPelsPerMeter: 0,
                    biYPelsPerMeter: 0,
                    biClrUsed: 0,
                    biClrImportant: 0,
                },
                bmiColors: Default::default(),
            };

            let mut bits: *mut c_void = ptr::null_mut();
            let bitmap =
                match CreateDIBSection(Some(mem_dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
                    Ok(bmp) => bmp,
                    Err(err) => {
                        let _ = DeleteDC(mem_dc);
                        return Err(err);
                    }
                };

            let old_obj = SelectObject(mem_dc, HGDIOBJ(bitmap.0));
            Ok(Self {
                width: w,
                height: h,
                mem_dc,
                bitmap,
                old_obj,
            })
        }
    }
}

impl Drop for PinBackbuffer {
    fn drop(&mut self) {
        unsafe {
            let _ = SelectObject(self.mem_dc, self.old_obj);
            let _ = DeleteObject(HGDIOBJ(self.bitmap.0));
            let _ = DeleteDC(self.mem_dc);
        }
    }
}

struct PinRenderer {
    d2d_factory: ID2D1Factory,
    dwrite_factory: IDWriteFactory,
    rt: ID2D1DCRenderTarget,
    backbuffer: Option<PinBackbuffer>,
    orig_bitmap: ID2D1Bitmap,
    translated_bitmap: Option<ID2D1Bitmap>,
    brush: ID2D1SolidColorBrush,
    round_stroke: ID2D1StrokeStyle,
}

impl PinRenderer {
    fn new(
        original: &CapturedImage,
        translated: Option<&CapturedImage>,
    ) -> Result<Self, CaptureError> {
        unsafe {
            let d2d_factory: ID2D1Factory =
                D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let dwrite_factory: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;

            let rt_props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0,
                dpiY: 96.0,
                usage: D2D1_RENDER_TARGET_USAGE_NONE,
                minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
            };

            let rt = d2d_factory.CreateDCRenderTarget(&rt_props)?;
            rt.SetDpi(96.0, 96.0);
            rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);

            let orig_bitmap = upload_bgra_bitmap(&rt, original)?;
            let translated_bitmap = match translated {
                Some(img) => Some(upload_bgra_bitmap(&rt, img)?),
                None => None,
            };

            let init_color = color_f(DARK_FROSTED_GLASS.colors.text_primary);
            let brush = rt.CreateSolidColorBrush(&init_color, None)?;
            let round_stroke = create_round_stroke_style(&d2d_factory)?;

            Ok(Self {
                d2d_factory,
                dwrite_factory,
                rt,
                backbuffer: None,
                orig_bitmap,
                translated_bitmap,
                brush,
                round_stroke,
            })
        }
    }

    fn upload_translated(&mut self, img: &CapturedImage) -> Result<(), CaptureError> {
        let bmp = unsafe { upload_bgra_bitmap(&self.rt, img)? };
        self.translated_bitmap = Some(bmp);
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_to_hdc(
        &mut self,
        target_hdc: HDC,
        width: u32,
        height: u32,
        dpi: u32,
        show_translated: bool,
        toolbar: Option<&PinToolbarLayout>,
        hovered_btn: Option<PinButtonId>,
        pressed_btn: Option<PinButtonId>,
        badge: Option<&PinBadge>,
    ) -> windows::core::Result<()> {
        let w = width.max(1);
        let h = height.max(1);
        let needs_new_bb = match &self.backbuffer {
            Some(bb) => bb.width != w || bb.height != h,
            None => true,
        };
        if needs_new_bb {
            self.backbuffer = Some(PinBackbuffer::new(w, h)?);
        }
        let mem_dc = self
            .backbuffer
            .as_ref()
            .expect("backbuffer initialized")
            .mem_dc;

        let theme = DARK_FROSTED_GLASS;
        let subrect = RECT {
            left: 0,
            top: 0,
            right: w as i32,
            bottom: h as i32,
        };
        let full = D2D_RECT_F {
            left: 0.0,
            top: 0.0,
            right: w as f32,
            bottom: h as f32,
        };

        unsafe {
            self.rt.BindDC(mem_dc, &subrect)?;
            self.rt.BeginDraw();
            self.rt.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);

            // Clear to opaque graphite so output alpha is always 0xFF (even if an input PNG has transparency).
            let bg_clear = color_f(theme.colors.backdrop_graphite.with_alpha(1.0));
            self.rt.Clear(Some(&bg_clear));

            let bmp = if show_translated {
                self.translated_bitmap.as_ref().unwrap_or(&self.orig_bitmap)
            } else {
                &self.orig_bitmap
            };

            self.rt.DrawBitmap(
                bmp,
                Some(&full),
                1.0,
                D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                None,
            );

            // Crisp 1px inner specular hairline border matching Dark Frosted Glass chrome.
            let hairline = metrics::scale_dpi(theme.metrics.hairline_width, dpi).max(1.0);
            let inset = hairline * 0.5;
            let border = D2D_RECT_F {
                left: inset,
                top: inset,
                right: (w as f32) - inset,
                bottom: (h as f32) - inset,
            };
            let border_color = if show_translated {
                theme.colors.accent_focus.with_alpha(0.35)
            } else {
                theme.colors.border_specular.with_alpha(0.18)
            };
            self.set_color(border_color);
            self.rt.DrawRectangle(&border, &self.brush, hairline, None);

            // Hover translucent frosted micro-toolbar at bottom-center.
            if let Some(tb) = toolbar {
                self.draw_hover_toolbar(tb, dpi, show_translated, hovered_btn, pressed_btn);
            }

            // Transient opacity / zoom / mode micro-badge at top-right.
            if let Some(badge) = badge {
                self.draw_badge(badge, w as f32, dpi);
            }

            self.rt.EndDraw(None, None)?;
            BitBlt(
                target_hdc,
                0,
                0,
                w as i32,
                h as i32,
                Some(mem_dc),
                0,
                0,
                SRCCOPY,
            )?;
            Ok(())
        }
    }

    unsafe fn set_color(&self, token: ColorToken) {
        let c = color_f(token);
        self.brush.SetColor(&c);
    }

    unsafe fn draw_hover_toolbar(
        &self,
        tb: &PinToolbarLayout,
        dpi: u32,
        show_translated: bool,
        hovered_btn: Option<PinButtonId>,
        pressed_btn: Option<PinButtonId>,
    ) {
        let theme = DARK_FROSTED_GLASS;
        let pill_r = metrics::scale_dpi(10.0, dpi);
        let hairline = metrics::scale_dpi(theme.metrics.hairline_width, dpi).max(1.0);

        // Soft elevation shadow
        let shadow = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: tb.pill_rect.left - metrics::scale_dpi(2.0, dpi),
                top: tb.pill_rect.top,
                right: tb.pill_rect.right + metrics::scale_dpi(2.0, dpi),
                bottom: tb.pill_rect.bottom + metrics::scale_dpi(4.0, dpi),
            },
            radiusX: pill_r + 1.5,
            radiusY: pill_r + 1.5,
        };
        self.set_color(ColorToken::rgba_f32(0, 0, 0, 0.30));
        self.rt.FillRoundedRectangle(&shadow, &self.brush);

        // Frosted dark graphite capsule
        let pill = D2D1_ROUNDED_RECT {
            rect: tb.pill_rect,
            radiusX: pill_r,
            radiusY: pill_r,
        };
        self.set_color(theme.colors.backdrop_graphite.with_alpha(0.90));
        self.rt.FillRoundedRectangle(&pill, &self.brush);

        // Specular hairline rim
        let inset = hairline * 0.5;
        let rim = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: tb.pill_rect.left + inset,
                top: tb.pill_rect.top + inset,
                right: tb.pill_rect.right - inset,
                bottom: tb.pill_rect.bottom - inset,
            },
            radiusX: (pill_r - inset).max(0.0),
            radiusY: (pill_r - inset).max(0.0),
        };
        self.set_color(theme.colors.border_specular.with_alpha(0.14));
        self.rt
            .DrawRoundedRectangle(&rim, &self.brush, hairline, None);

        let btn_r = metrics::scale_dpi(6.5, dpi);
        let icon_stroke = metrics::scale_dpi(1.4, dpi).max(1.0);

        for btn in &tb.buttons {
            let is_pressed = pressed_btn == Some(btn.id);
            let is_hovered = hovered_btn == Some(btn.id);
            let is_active_toggle = btn.id == PinButtonId::ToggleInPlace && show_translated;

            if is_pressed || is_hovered || is_active_toggle {
                let fill = if is_pressed {
                    theme.colors.surface_active
                } else if is_hovered {
                    theme.colors.surface_hover
                } else {
                    theme.colors.accent_focus.with_alpha(0.16)
                };
                let rr = D2D1_ROUNDED_RECT {
                    rect: btn.rect,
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
            } else if is_active_toggle {
                theme.colors.accent_focus
            } else {
                theme.colors.text_primary
            };
            self.set_color(icon_color);

            let cx = (btn.rect.left + btn.rect.right) * 0.5;
            let cy = (btn.rect.top + btn.rect.bottom) * 0.5;
            draw_icon(
                &self.d2d_factory,
                &self.rt,
                &self.brush,
                &self.round_stroke,
                btn.id.icon(),
                cx,
                cy,
                tb.icon_size,
                icon_stroke,
            );
        }
    }

    unsafe fn draw_badge(&self, badge: &PinBadge, client_w: f32, dpi: u32) {
        let theme = DARK_FROSTED_GLASS;
        let font_size = metrics::scale_dpi(11.5, dpi);
        let fam_w = to_wide_null(theme.fonts.monospace);
        let Ok(fmt) = self.dwrite_factory.CreateTextFormat(
            PCWSTR(fam_w.as_ptr()),
            None,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            font_size,
            w!("zh-CN"),
        ) else {
            return;
        };
        let _ = fmt.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER);
        let _ = fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
        let _ = fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);

        let wide = to_wide_slice(&badge.text);
        let text_w = self
            .dwrite_factory
            .CreateTextLayout(&wide, &fmt, 400.0, 100.0)
            .ok()
            .and_then(|layout| {
                let mut tm = DWRITE_TEXT_METRICS::default();
                layout
                    .GetMetrics(&mut tm)
                    .ok()
                    .map(|_| tm.widthIncludingTrailingWhitespace.ceil())
            })
            .unwrap_or(36.0);

        let pad_x = metrics::scale_dpi(8.0, dpi);
        let badge_w = (text_w + pad_x * 2.0).ceil();
        let badge_h = metrics::scale_dpi(22.0, dpi).ceil();
        let margin = metrics::scale_dpi(8.0, dpi);
        let rect = D2D_RECT_F {
            left: (client_w - margin - badge_w).max(margin),
            top: margin,
            right: (client_w - margin).max(margin + badge_w),
            bottom: margin + badge_h,
        };
        let radius = metrics::scale_dpi(theme.metrics.badge_radius, dpi);
        let rr = D2D1_ROUNDED_RECT {
            rect,
            radiusX: radius,
            radiusY: radius,
        };

        self.set_color(theme.colors.backdrop_graphite.with_alpha(0.90));
        self.rt.FillRoundedRectangle(&rr, &self.brush);
        self.set_color(theme.colors.border_specular.with_alpha(0.14));
        self.rt.DrawRoundedRectangle(
            &rr,
            &self.brush,
            metrics::scale_dpi(theme.metrics.hairline_width, dpi).max(1.0),
            None,
        );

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
}

unsafe fn upload_bgra_bitmap(
    rt: &ID2D1RenderTarget,
    img: &CapturedImage,
) -> Result<ID2D1Bitmap, CaptureError> {
    let props = D2D1_BITMAP_PROPERTIES {
        pixelFormat: D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_IGNORE,
        },
        dpiX: 96.0,
        dpiY: 96.0,
    };
    let bmp = rt.CreateBitmap(
        D2D_SIZE_U {
            width: img.width,
            height: img.height,
        },
        Some(img.bgra.as_ptr() as *const c_void),
        img.width * 4,
        &props,
    )?;
    Ok(bmp)
}

#[inline]
fn point_in_rect_f(x: f32, y: f32, r: D2D_RECT_F) -> bool {
    x >= r.left && x <= r.right && y >= r.top && y <= r.bottom
}
