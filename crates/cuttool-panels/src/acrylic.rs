//! Win11 Dark Frosted Glass (Acrylic) surface toolkit, DPI helpers, dark native
//! `EDIT` control styling, and reusable Direct2D / DirectWrite UI primitives.
//!
//! All colors, corner radii, spacing, and typography tokens come strictly from
//! [`cuttool_common::theme::DARK_FROSTED_GLASS`] so floating result cards and
//! the settings window match `cuttool-capture` pixel-for-pixel.

use std::collections::HashMap;
use std::ffi::c_void;
use std::mem::size_of;
use std::sync::{Mutex, OnceLock};

use cuttool_capture::CapturedImage;
use cuttool_common::theme::{colors, fonts, metrics, ColorToken, DARK_FROSTED_GLASS};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_FIGURE_BEGIN_HOLLOW, D2D1_FIGURE_END_CLOSED,
    D2D1_FIGURE_END_OPEN, D2D1_PIXEL_FORMAT, D2D_RECT_F, D2D_SIZE_F, D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Bitmap, ID2D1Brush, ID2D1DCRenderTarget, ID2D1Factory, ID2D1Geometry,
    ID2D1RenderTarget, ID2D1SolidColorBrush, ID2D1StrokeStyle, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
    D2D1_ARC_SEGMENT, D2D1_ARC_SIZE_SMALL, D2D1_BITMAP_PROPERTIES, D2D1_CAP_STYLE_ROUND,
    D2D1_DASH_STYLE_SOLID, D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_ELLIPSE,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_FEATURE_LEVEL_DEFAULT, D2D1_LINE_JOIN_ROUND,
    D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1_RENDER_TARGET_USAGE_NONE,
    D2D1_ROUNDED_RECT, D2D1_STROKE_STYLE_PROPERTIES, D2D1_SWEEP_DIRECTION_CLOCKWISE,
    D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, DWRITE_FACTORY_TYPE_SHARED,
    DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT,
    DWRITE_FONT_WEIGHT_BOLD, DWRITE_FONT_WEIGHT_MEDIUM, DWRITE_FONT_WEIGHT_NORMAL,
    DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_MEASURING_MODE_NATURAL, DWRITE_PARAGRAPH_ALIGNMENT,
    DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT, DWRITE_TEXT_ALIGNMENT_CENTER,
    DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TRIMMING, DWRITE_TRIMMING_GRANULARITY_CHARACTER,
    DWRITE_WORD_WRAPPING_NO_WRAP, DWRITE_WORD_WRAPPING_WRAP,
};
use windows::Win32::Graphics::Dwm::{
    DwmExtendFrameIntoClientArea, DwmSetWindowAttribute, DWMSBT_TRANSIENTWINDOW,
    DWMWA_BORDER_COLOR, DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_USE_IMMERSIVE_DARK_MODE,
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleDC, CreateDIBSection, CreateFontW, CreateSolidBrush, DeleteDC,
    DeleteObject, SelectObject, SetBkColor, SetBkMode, SetTextColor, BITMAPINFO, BITMAPINFOHEADER,
    BI_RGB, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH, DIB_RGB_COLORS,
    FF_DONTCARE, HBITMAP, HBRUSH, HDC, HFONT, HGDIOBJ, OPAQUE, OUT_DEFAULT_PRECIS, SRCCOPY,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{
    SetWindowTheme, EM_SETCUEBANNER, EM_SETMARGINS, EM_SETPASSWORDCHAR, EM_SETSEL, MARGINS,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_A, VK_CONTROL, VK_ESCAPE};
use windows::Win32::UI::WindowsAndMessaging::{
    CallWindowProcW, CreateWindowExW, GetParent, GetWindowTextLengthW, GetWindowTextW,
    PostMessageW, SendMessageW, SetLayeredWindowAttributes, SetWindowLongPtrW, SetWindowTextW,
    EC_LEFTMARGIN, EC_RIGHTMARGIN, ES_AUTOHSCROLL, ES_AUTOVSCROLL, ES_MULTILINE, ES_PASSWORD,
    ES_READONLY, ES_WANTRETURN, GWLP_WNDPROC, HMENU, LWA_ALPHA, WINDOW_EX_STYLE, WINDOW_STYLE,
    WM_CHAR, WM_KEYDOWN, WM_NCDESTROY, WM_SETFONT, WNDPROC, WS_CHILD, WS_CLIPSIBLINGS,
    WS_EX_LAYERED, WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
};
use windows_core::{w, PCWSTR};
use windows_numerics::Vector2;

use crate::PanelError;

/// Opaque RGB color used for `DWMWA_BORDER_COLOR` (subtle specular hairline matching `#FFFFFF@0.11` over `#121418`).
const DWM_SPECULAR_BORDER_TOKEN: ColorToken = ColorToken::rgb(0x31, 0x35, 0x40);

/// Solid dark surface backing native Win32 `EDIT` controls (`#1A1D24`).
pub const EDIT_SURFACE_COLOR: ColorToken = ColorToken::rgb(0x1A, 0x1D, 0x24);

/// Slightly deeper dark surface backing read-only or subtle edit boxes (`#161920`).
pub const EDIT_SUBTLE_SURFACE_COLOR: ColorToken = ColorToken::rgb(0x16, 0x19, 0x20);

/// Encodes a Rust `&str` as a NUL-terminated UTF-16 `Vec<u16>` for Win32 wide APIs.
pub fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Encodes a Rust `&str` as raw UTF-16 code units (without trailing NUL) for DirectWrite.
pub fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

/// Returns the current module `HINSTANCE`.
pub fn current_hinstance() -> HINSTANCE {
    unsafe {
        GetModuleHandleW(None)
            .map(HINSTANCE::from)
            .unwrap_or(HINSTANCE(std::ptr::null_mut()))
    }
}

/// Returns the effective DPI for `hwnd`, defaulting to `96` if unavailable.
#[inline]
pub fn dpi_for_window(hwnd: HWND) -> u32 {
    if hwnd.is_invalid() {
        return 96;
    }
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    if dpi == 0 {
        96
    } else {
        dpi
    }
}

/// Converts logical 96-DPI pixels to physical pixels at `dpi`.
#[inline]
pub fn scale_px(logical_px: f32, dpi: u32) -> f32 {
    metrics::scale_dpi(logical_px, dpi)
}

/// Converts logical 96-DPI pixels to rounded physical integer pixels at `dpi`.
#[inline]
pub fn scale_i32(logical_px: f32, dpi: u32) -> i32 {
    scale_px(logical_px, dpi).round() as i32
}

/// Converts physical pixels back to logical 96-DPI DIPs.
#[inline]
pub fn to_dip(physical_px: i32, dpi: u32) -> f32 {
    (physical_px as f32) * (metrics::BASELINE_DPI / (dpi.max(96) as f32))
}

/// Converts a [`ColorToken`] to Direct2D's `D2D1_COLOR_F`.
#[inline]
pub const fn color_f(token: ColorToken) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: token.rf,
        g: token.gf,
        b: token.bf,
        a: token.af,
    }
}

/// Converts a [`ColorToken`] to Direct2D's `D2D1_COLOR_F` with an overridden alpha.
#[inline]
pub const fn color_f_alpha(token: ColorToken, alpha: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: token.rf,
        g: token.gf,
        b: token.bf,
        a: alpha,
    }
}

/// Builds a `D2D_RECT_F` from origin `(x, y)` and size `(w, h)`.
#[inline]
pub const fn rect_f(x: f32, y: f32, w: f32, h: f32) -> D2D_RECT_F {
    D2D_RECT_F {
        left: x,
        top: y,
        right: x + w,
        bottom: y + h,
    }
}

/// Returns `true` when `(x, y)` lies inside `r`.
#[inline]
pub fn point_in_rect(x: f32, y: f32, r: D2D_RECT_F) -> bool {
    x >= r.left && x <= r.right && y >= r.top && y <= r.bottom
}

/// Creates a `windows_numerics::Vector2`.
#[inline]
pub const fn vec2(x: f32, y: f32) -> Vector2 {
    Vector2 { X: x, Y: y }
}

/// Enables true Windows 11 Dark Frosted Glass Acrylic backdrop on a popup window:
/// - Immersive Dark Mode (`DWMWA_USE_IMMERSIVE_DARK_MODE`)
/// - Win11 Rounded Window Corners (`DWMWCP_ROUND`)
/// - Win11 Transient Acrylic Backdrop (`DWMSBT_TRANSIENTWINDOW`)
/// - Specular hairline window border (`DWMWA_BORDER_COLOR`)
/// - Full-client DWM frame extension (`MARGINS { -1, -1, -1, -1 }`) for premultiplied Direct2D compositing
pub fn enable_acrylic_dark_glass(hwnd: HWND) -> Result<(), PanelError> {
    unsafe {
        let dark_mode: u32 = 1;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&dark_mode as *const u32).cast::<c_void>(),
            size_of::<u32>() as u32,
        );

        let corner_pref = DWMWCP_ROUND.0 as u32;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&corner_pref as *const u32).cast::<c_void>(),
            size_of::<u32>() as u32,
        );

        let backdrop = DWMSBT_TRANSIENTWINDOW.0 as u32;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_SYSTEMBACKDROP_TYPE,
            (&backdrop as *const u32).cast::<c_void>(),
            size_of::<u32>() as u32,
        );

        let border_color: u32 = DWM_SPECULAR_BORDER_TOKEN.to_colorref();
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR,
            (&border_color as *const u32).cast::<c_void>(),
            size_of::<u32>() as u32,
        );

        let margins = MARGINS {
            cxLeftWidth: -1,
            cxRightWidth: -1,
            cyTopHeight: -1,
            cyBottomHeight: -1,
        };
        let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);
    }

    Ok(())
}

/// Applies Win11 native dark scrollbar / control theme (`DarkMode_Explorer`) to a window or child control.
pub fn enable_dark_window_theme(hwnd: HWND) {
    if hwnd.is_invalid() {
        return;
    }
    unsafe {
        let _ = SetWindowTheme(hwnd, w!("DarkMode_Explorer"), None);
    }
}

/// RAII wrapper around a Win32 GDI `HBRUSH` that automatically calls `DeleteObject` on drop.
pub struct OwnedGdiBrush {
    handle: HBRUSH,
}

impl OwnedGdiBrush {
    pub fn solid(token: ColorToken) -> Self {
        let handle = unsafe { CreateSolidBrush(COLORREF(token.to_colorref())) };
        Self { handle }
    }

    #[inline]
    pub fn handle(&self) -> HBRUSH {
        self.handle
    }
}

impl Drop for OwnedGdiBrush {
    fn drop(&mut self) {
        if !self.handle.is_invalid() {
            unsafe {
                let _ = DeleteObject(HGDIOBJ(self.handle.0));
            }
            self.handle = HBRUSH(std::ptr::null_mut());
        }
    }
}

/// RAII wrapper around a Win32 GDI `HFONT` that automatically calls `DeleteObject` on drop.
pub struct OwnedGdiFont {
    handle: HFONT,
}

impl OwnedGdiFont {
    pub fn create(logical_px: f32, dpi: u32, bold: bool, mono: bool) -> Self {
        let height = -(scale_px(logical_px, dpi).round() as i32);
        let weight = if bold { 600 } else { 400 };
        let family = if mono {
            fonts::MONOSPACE
        } else {
            fonts::PRIMARY_UI
        };
        let family_w = to_wide_null(family);
        let pitch_and_family = (DEFAULT_PITCH.0 as u32) | (FF_DONTCARE.0 as u32);
        let handle = unsafe {
            CreateFontW(
                height,
                0,
                0,
                0,
                weight,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                CLEARTYPE_QUALITY,
                pitch_and_family,
                PCWSTR(family_w.as_ptr()),
            )
        };
        Self { handle }
    }

    #[inline]
    pub fn handle(&self) -> HFONT {
        self.handle
    }
}

impl Drop for OwnedGdiFont {
    fn drop(&mut self) {
        if !self.handle.is_invalid() {
            unsafe {
                let _ = DeleteObject(HGDIOBJ(self.handle.0));
            }
            self.handle = HFONT(std::ptr::null_mut());
        }
    }
}

/// Configuration for creating a dark-themed native Win32 `EDIT` child control.
#[derive(Debug, Clone, Copy)]
pub struct DarkEditOptions<'a> {
    pub control_id: usize,
    pub multiline: bool,
    pub read_only: bool,
    pub password: bool,
    pub vscroll: bool,
    pub cue_banner: Option<&'a str>,
}

/// Creates a dark-styled native Win32 `EDIT` control with smooth IME, selection,
/// copy/paste, and Win11 dark scrollbars (`DarkMode_Explorer`).
pub fn create_dark_edit_control(
    parent: HWND,
    font: HFONT,
    dpi: u32,
    opts: DarkEditOptions<'_>,
) -> Result<HWND, PanelError> {
    let mut style_bits = WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | WS_CLIPSIBLINGS.0;
    if opts.multiline {
        style_bits |= (ES_MULTILINE | ES_AUTOVSCROLL | ES_WANTRETURN) as u32;
        if opts.vscroll {
            style_bits |= WS_VSCROLL.0;
        }
    } else {
        style_bits |= ES_AUTOHSCROLL as u32;
    }
    if opts.read_only {
        style_bits |= ES_READONLY as u32;
    }
    if opts.password {
        style_bits |= ES_PASSWORD as u32;
    }

    let layered_res = unsafe {
        CreateWindowExW(
            // WS_EX_LAYERED + opaque alpha prevents classic GDI alpha=0 additive blowout over Win11 Acrylic.
            // Requires a Win8+/Win10/11 compatibility manifest on the host binary (`cuttool-ui.manifest`).
            WS_EX_LAYERED,
            w!("EDIT"),
            w!(""),
            WINDOW_STYLE(style_bits),
            0,
            0,
            10,
            10,
            Some(parent),
            Some(HMENU(opts.control_id as *mut c_void)),
            Some(current_hinstance()),
            None,
        )
    };

    let hwnd = match layered_res {
        Ok(h) => {
            unsafe {
                let _ = SetLayeredWindowAttributes(h, COLORREF(0), 255, LWA_ALPHA);
            }
            h
        }
        Err(layered_err) => {
            tracing::warn!(
                error = %layered_err,
                "WS_EX_LAYERED child EDIT unavailable (missing Win10/11 manifest?); falling back to standard child EDIT"
            );
            unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    w!("EDIT"),
                    w!(""),
                    WINDOW_STYLE(style_bits),
                    0,
                    0,
                    10,
                    10,
                    Some(parent),
                    Some(HMENU(opts.control_id as *mut c_void)),
                    Some(current_hinstance()),
                    None,
                )
                .map_err(|e| PanelError::Win32(format!("CreateWindowExW(EDIT) failed: {e}")))?
            }
        }
    };

    enable_dark_window_theme(hwnd);

    unsafe {
        if !font.is_invalid() {
            let _ = SendMessageW(
                hwnd,
                WM_SETFONT,
                Some(WPARAM(font.0 as usize)),
                Some(LPARAM(1)),
            );
        }

        let pad = (scale_i32(8.0, dpi).clamp(4, 24) as u32) & 0xFFFF;
        let margins = (pad << 16) | pad;
        let _ = SendMessageW(
            hwnd,
            EM_SETMARGINS,
            Some(WPARAM((EC_LEFTMARGIN | EC_RIGHTMARGIN) as usize)),
            Some(LPARAM(margins as isize)),
        );

        if opts.password {
            // Use bullet dot '●' (U+25CF) for password fields.
            let _ = SendMessageW(
                hwnd,
                EM_SETPASSWORDCHAR,
                Some(WPARAM(0x25CF)),
                Some(LPARAM(0)),
            );
        }

        if let Some(cue) = opts.cue_banner {
            if !opts.multiline {
                let cue_w = to_wide_null(cue);
                let _ = SendMessageW(
                    hwnd,
                    EM_SETCUEBANNER,
                    Some(WPARAM(1)),
                    Some(LPARAM(cue_w.as_ptr() as isize)),
                );
            }
        }
    }

    install_edit_shortcuts(hwnd);
    Ok(hwnd)
}

fn edit_prev_procs() -> &'static Mutex<HashMap<isize, isize>> {
    static MAP: OnceLock<Mutex<HashMap<isize, isize>>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

fn install_edit_shortcuts(hwnd: HWND) {
    let prev = unsafe {
        SetWindowLongPtrW(
            hwnd,
            GWLP_WNDPROC,
            dark_edit_subclass_proc as *const () as isize,
        )
    };
    if prev != 0 {
        if let Ok(mut map) = edit_prev_procs().lock() {
            map.insert(hwnd.0 as isize, prev);
        }
    }
}

unsafe extern "system" fn dark_edit_subclass_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let prev_ptr = edit_prev_procs()
        .lock()
        .ok()
        .and_then(|map| map.get(&(hwnd.0 as isize)).copied())
        .unwrap_or(0);

    match msg {
        WM_KEYDOWN => {
            let vk = wparam.0 as u16;
            if vk == VK_A.0 && (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0 {
                let _ = SendMessageW(hwnd, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
                return LRESULT(0);
            }
            if vk == VK_ESCAPE.0 {
                if let Ok(parent) = GetParent(hwnd) {
                    let _ = PostMessageW(Some(parent), WM_KEYDOWN, wparam, lparam);
                }
                return LRESULT(0);
            }
        }
        WM_CHAR => {
            // Suppress system beep on Ctrl+A (0x01) and Esc (0x1B).
            if wparam.0 == 0x01 || wparam.0 == 0x1B {
                return LRESULT(0);
            }
        }
        WM_NCDESTROY => {
            if let Ok(mut map) = edit_prev_procs().lock() {
                map.remove(&(hwnd.0 as isize));
            }
        }
        _ => {}
    }

    if prev_ptr != 0 {
        let proc_fn: WNDPROC = Some(std::mem::transmute::<
            isize,
            unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
        >(prev_ptr));
        CallWindowProcW(proc_fn, hwnd, msg, wparam, lparam)
    } else {
        windows::Win32::UI::WindowsAndMessaging::DefWindowProcW(hwnd, msg, wparam, lparam)
    }
}

/// Toggles password masking on a single-line Win32 `EDIT` control.
pub fn set_edit_password_masked(hwnd: HWND, masked: bool) {
    if hwnd.is_invalid() {
        return;
    }
    unsafe {
        let ch = if masked { 0x25CFusize } else { 0usize };
        let _ = SendMessageW(hwnd, EM_SETPASSWORDCHAR, Some(WPARAM(ch)), Some(LPARAM(0)));
        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, true);
    }
}

/// Handles `WM_CTLCOLOREDIT` / `WM_CTLCOLORSTATIC` to render `#1A1D24` background
/// with crisp `#F4F6FA` text.
pub fn handle_ctlcolor_dark_edit(
    hdc: HDC,
    bg_color: ColorToken,
    text_color: ColorToken,
    bg_brush: HBRUSH,
) -> LRESULT {
    unsafe {
        let _ = SetTextColor(hdc, COLORREF(text_color.to_colorref()));
        let _ = SetBkColor(hdc, COLORREF(bg_color.to_colorref()));
        let _ = SetBkMode(hdc, OPAQUE);
    }
    LRESULT(bg_brush.0 as isize)
}

/// Reads the current text from a Win32 `EDIT` control, normalizing `\r\n` to `\n`.
pub fn get_edit_text(hwnd: HWND) -> String {
    if hwnd.is_invalid() {
        return String::new();
    }
    unsafe {
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; (len as usize) + 1];
        let copied = GetWindowTextW(hwnd, &mut buf);
        let text = String::from_utf16_lossy(&buf[..copied.max(0) as usize]);
        text.replace("\r\n", "\n")
    }
}

/// Sets text on a Win32 `EDIT` control, normalizing `\n` to `\r\n` so multiline edits wrap cleanly.
pub fn set_edit_text(hwnd: HWND, text: &str) {
    if hwnd.is_invalid() {
        return;
    }
    let normalized = normalize_crlf(text);
    let wide = to_wide_null(&normalized);
    unsafe {
        let _ = SetWindowTextW(hwnd, PCWSTR(wide.as_ptr()));
    }
}

/// Normalizes mixed line endings (`\r\n`, `\r`, `\n`) into `\r\n` for Win32 `EDIT`.
pub fn normalize_crlf(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 16);
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\r' {
            if chars.peek() == Some(&'\n') {
                let _ = chars.next();
            }
            out.push_str("\r\n");
        } else if ch == '\n' {
            out.push_str("\r\n");
        } else {
            out.push(ch);
        }
    }
    out
}

/// Visual emphasis variants for glass pill buttons.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PillButtonStyle {
    /// Transparent until hovered (`SURFACE_HOVER`), ideal for header icon buttons.
    Ghost,
    /// Subtle frosted pill (`SURFACE_CARD` + `BORDER_SPECULAR` hairline).
    Subtle,
    /// Primary ice-teal accent pill (`ACCENT_FOCUS` `#5EEAD4` with dark ink `#0E1116`).
    Accent,
    /// Tinted accent outline pill (soft `#5EEAD4` @ 0.16 fill + `#5EEAD4` text/border).
    AccentTinted,
    /// Destructive/danger action pill (`STATUS_DANGER` `#F87171` tint).
    Danger,
}

/// Bespoke linear vector icons drawn crisply via Direct2D at any DPI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IconKind {
    Copy,
    Pin,
    Sparkles,
    ImageOverlay,
    Retry,
    Close,
    Settings,
    Download,
    Trash,
    Check,
    StayOnTop,
    Translate,
    Eye,
    Folder,
    Swap,
    Cancel,
    Info,
    Cpu,
    Globe,
    Save,
}

/// Double-buffered premultiplied 32-bit DIBSection + `ID2D1DCRenderTarget` surface for
/// Win11 Dark Frosted Glass Acrylic windows.
///
/// Rendering through `ID2D1DCRenderTarget` into a cached top-down 32-bit DIBSection and
/// blitting via `BitBlt(..., SRCCOPY)` inside both `WM_PAINT` and `WM_PRINTCLIENT`
/// guarantees bit-accurate premultiplied DWM Acrylic blending, zero stale child-control
/// ghosting across tab switches, and full Alt-Tab / Task View / `PrintWindow` fidelity.
pub struct AcrylicSurface {
    dc_rt: ID2D1DCRenderTarget,
    mem_dc: HDC,
    dib_bitmap: HBITMAP,
    old_bitmap: HGDIOBJ,
    width: u32,
    height: u32,
    dpi: u32,
}

impl AcrylicSurface {
    fn new(
        d2d_factory: &ID2D1Factory,
        pixel_width: u32,
        pixel_height: u32,
        dpi: u32,
    ) -> Result<Self, PanelError> {
        let w = pixel_width.max(1);
        let h = pixel_height.max(1);
        let rt_props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: dpi as f32,
            dpiY: dpi as f32,
            usage: D2D1_RENDER_TARGET_USAGE_NONE,
            minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
        };
        let dc_rt = unsafe {
            d2d_factory
                .CreateDCRenderTarget(&rt_props)
                .map_err(|e| PanelError::Graphics(format!("CreateDCRenderTarget failed: {e}")))?
        };
        unsafe {
            dc_rt.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            dc_rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            dc_rt.SetDpi(dpi as f32, dpi as f32);
        }

        let mem_dc = unsafe { CreateCompatibleDC(None) };
        if mem_dc.is_invalid() {
            return Err(PanelError::Graphics("CreateCompatibleDC failed".into()));
        }

        let (dib_bitmap, old_bitmap) = match create_top_down_dib(mem_dc, w, h) {
            Ok(pair) => pair,
            Err(err) => {
                unsafe {
                    let _ = DeleteDC(mem_dc);
                }
                return Err(err);
            }
        };

        Ok(Self {
            dc_rt,
            mem_dc,
            dib_bitmap,
            old_bitmap,
            width: w,
            height: h,
            dpi,
        })
    }

    /// Resizes the backing 32-bit DIBSection and updates render target DPI when needed.
    pub fn ensure_size(
        &mut self,
        pixel_width: u32,
        pixel_height: u32,
        dpi: u32,
    ) -> Result<(), PanelError> {
        let w = pixel_width.max(1);
        let h = pixel_height.max(1);
        if self.dpi != dpi {
            self.dpi = dpi;
            unsafe {
                self.dc_rt.SetDpi(dpi as f32, dpi as f32);
            }
        }
        if self.width == w && self.height == h {
            return Ok(());
        }

        let (new_dib, prev_old) = create_top_down_dib(self.mem_dc, w, h)?;
        if !self.dib_bitmap.is_invalid() {
            unsafe {
                let _ = DeleteObject(HGDIOBJ(self.dib_bitmap.0));
            }
        }
        let _ = prev_old;
        self.dib_bitmap = new_dib;
        self.width = w;
        self.height = h;
        Ok(())
    }

    /// Binds `ID2D1DCRenderTarget` to the backing 32-bit memory DC for the current frame.
    pub fn bind(&self) -> Result<(), PanelError> {
        let subrect = RECT {
            left: 0,
            top: 0,
            right: self.width as i32,
            bottom: self.height as i32,
        };
        unsafe {
            self.dc_rt
                .BindDC(self.mem_dc, &subrect)
                .map_err(|e| PanelError::Graphics(format!("BindDC failed: {e}")))
        }
    }

    /// Clones the underlying `ID2D1DCRenderTarget` handle (cheap COM AddRef).
    #[inline]
    pub fn dc_target(&self) -> ID2D1DCRenderTarget {
        self.dc_rt.clone()
    }

    /// Blits the rendered 32-bit premultiplied DIBSection cleanly onto `target_hdc`.
    pub fn present(&self, target_hdc: HDC) {
        if target_hdc.is_invalid() || self.mem_dc.is_invalid() {
            return;
        }
        unsafe {
            let _ = BitBlt(
                target_hdc,
                0,
                0,
                self.width as i32,
                self.height as i32,
                Some(self.mem_dc),
                0,
                0,
                SRCCOPY,
            );
        }
    }
}

impl Drop for AcrylicSurface {
    fn drop(&mut self) {
        if !self.mem_dc.is_invalid() {
            unsafe {
                if !self.old_bitmap.is_invalid() {
                    let _ = SelectObject(self.mem_dc, self.old_bitmap);
                }
                if !self.dib_bitmap.is_invalid() {
                    let _ = DeleteObject(HGDIOBJ(self.dib_bitmap.0));
                }
                let _ = DeleteDC(self.mem_dc);
            }
            self.mem_dc = HDC(std::ptr::null_mut());
            self.dib_bitmap = HBITMAP(std::ptr::null_mut());
            self.old_bitmap = HGDIOBJ(std::ptr::null_mut());
        }
    }
}

fn create_top_down_dib(
    mem_dc: HDC,
    width: u32,
    height: u32,
) -> Result<(HBITMAP, HGDIOBJ), PanelError> {
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width as i32,
            biHeight: -(height as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits_ptr: *mut c_void = std::ptr::null_mut();
    let dib = unsafe {
        CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0)
            .map_err(|e| PanelError::Graphics(format!("CreateDIBSection failed: {e}")))?
    };
    if dib.is_invalid() {
        return Err(PanelError::Graphics(
            "CreateDIBSection returned invalid HBITMAP".into(),
        ));
    }
    let old = unsafe { SelectObject(mem_dc, HGDIOBJ(dib.0)) };
    Ok((dib, old))
}

/// Shared Direct2D / DirectWrite factories and drawing helpers for a single UI thread.
pub struct GraphicsContext {
    pub d2d_factory: ID2D1Factory,
    pub dwrite_factory: IDWriteFactory,
    pub round_stroke: ID2D1StrokeStyle,
}

impl GraphicsContext {
    /// Initializes single-threaded Direct2D and shared DirectWrite factories.
    pub fn new() -> Result<Self, PanelError> {
        let d2d_factory: ID2D1Factory = unsafe {
            D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)
                .map_err(|e| PanelError::Graphics(format!("D2D1CreateFactory failed: {e}")))?
        };
        let dwrite_factory: IDWriteFactory = unsafe {
            DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)
                .map_err(|e| PanelError::Graphics(format!("DWriteCreateFactory failed: {e}")))?
        };
        let stroke_props = D2D1_STROKE_STYLE_PROPERTIES {
            startCap: D2D1_CAP_STYLE_ROUND,
            endCap: D2D1_CAP_STYLE_ROUND,
            dashCap: D2D1_CAP_STYLE_ROUND,
            lineJoin: D2D1_LINE_JOIN_ROUND,
            miterLimit: 4.0,
            dashStyle: D2D1_DASH_STYLE_SOLID,
            dashOffset: 0.0,
        };
        let round_stroke = unsafe {
            d2d_factory
                .CreateStrokeStyle(&stroke_props, None)
                .map_err(|e| PanelError::Graphics(format!("CreateStrokeStyle failed: {e}")))?
        };
        Ok(Self {
            d2d_factory,
            dwrite_factory,
            round_stroke,
        })
    }

    /// Creates a double-buffered premultiplied `AcrylicSurface` (`ID2D1DCRenderTarget` +
    /// 32-bit DIBSection) suitable for compositing cleanly over Win11 Acrylic backdrop blur.
    pub fn create_acrylic_surface(
        &self,
        pixel_width: u32,
        pixel_height: u32,
        dpi: u32,
    ) -> Result<AcrylicSurface, PanelError> {
        AcrylicSurface::new(&self.d2d_factory, pixel_width, pixel_height, dpi)
    }

    /// Creates a DirectWrite text format using the locked Dark Frosted Glass typography.
    #[allow(clippy::too_many_arguments)]
    pub fn create_text_format(
        &self,
        family: &str,
        size_dip: f32,
        weight: DWRITE_FONT_WEIGHT,
        text_align: DWRITE_TEXT_ALIGNMENT,
        para_align: DWRITE_PARAGRAPH_ALIGNMENT,
        wrap: bool,
        ellipsis: bool,
    ) -> Result<IDWriteTextFormat, PanelError> {
        let family_w = to_wide_null(family);
        let locale_w = to_wide_null("zh-CN");
        let fmt = unsafe {
            self.dwrite_factory
                .CreateTextFormat(
                    PCWSTR(family_w.as_ptr()),
                    None,
                    weight,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    size_dip,
                    PCWSTR(locale_w.as_ptr()),
                )
                .map_err(|e| PanelError::Graphics(format!("CreateTextFormat failed: {e}")))?
        };
        unsafe {
            let _ = fmt.SetTextAlignment(text_align);
            let _ = fmt.SetParagraphAlignment(para_align);
            let _ = fmt.SetWordWrapping(if wrap {
                DWRITE_WORD_WRAPPING_WRAP
            } else {
                DWRITE_WORD_WRAPPING_NO_WRAP
            });
            if ellipsis {
                if let Ok(sign) = self.dwrite_factory.CreateEllipsisTrimmingSign(&fmt) {
                    let trimming = DWRITE_TRIMMING {
                        granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                        delimiter: 0,
                        delimiterCount: 0,
                    };
                    let _ = fmt.SetTrimming(&trimming, &sign);
                }
            }
        }
        Ok(fmt)
    }

    /// Creates a solid Direct2D brush for `color`.
    pub fn brush(
        &self,
        rt: &ID2D1RenderTarget,
        color: D2D1_COLOR_F,
    ) -> Result<ID2D1SolidColorBrush, PanelError> {
        unsafe {
            rt.CreateSolidColorBrush(&color, None)
                .map_err(|e| PanelError::Graphics(format!("CreateSolidColorBrush failed: {e}")))
        }
    }

    /// Uploads a [`CapturedImage`] (BGRA8) to a GPU `ID2D1Bitmap` with opaque premultiplied alpha.
    pub fn create_bitmap_from_captured(
        &self,
        rt: &ID2D1RenderTarget,
        img: &CapturedImage,
    ) -> Result<ID2D1Bitmap, PanelError> {
        let expected = (img.width as usize)
            .saturating_mul(img.height as usize)
            .saturating_mul(4);
        if img.width == 0 || img.height == 0 || img.bgra.len() < expected {
            return Err(PanelError::InvalidImage(
                "captured image has invalid dimensions or truncated BGRA buffer".into(),
            ));
        }

        // Ensure valid premultiplied PBGRA8 bytes (desktop captures sometimes leave alpha=0).
        let mut pbgra = Vec::with_capacity(expected);
        for px in img.bgra[..expected].chunks_exact(4) {
            pbgra.push(px[0]);
            pbgra.push(px[1]);
            pbgra.push(px[2]);
            pbgra.push(255u8);
        }

        let props = D2D1_BITMAP_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
        };
        let size = D2D_SIZE_U {
            width: img.width,
            height: img.height,
        };
        let pitch = img.width * 4;
        unsafe {
            rt.CreateBitmap(size, Some(pbgra.as_ptr().cast::<c_void>()), pitch, &props)
                .map_err(|e| PanelError::Graphics(format!("CreateBitmap failed: {e}")))
        }
    }

    /// Clears the premultiplied DIB surface to transparent `(0,0,0,0)` and paints
    /// `BACKDROP_GRAPHITE` (`#121418` @ 0.84) + a subtle inner specular top sheen rim.
    pub fn draw_acrylic_backdrop(&self, rt: &ID2D1RenderTarget, width_dip: f32, height_dip: f32) {
        let transparent = D2D1_COLOR_F {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 0.0,
        };
        unsafe {
            rt.Clear(Some(&transparent));
        }
        if let Ok(bg_brush) = self.brush(rt, color_f(DARK_FROSTED_GLASS.colors.backdrop_graphite)) {
            let b: ID2D1Brush = bg_brush.into();
            let full = rect_f(0.0, 0.0, width_dip, height_dip);
            unsafe {
                rt.FillRectangle(&full, &b);
            }
        }
        // Subtle inner top specular hairline sheen
        if let Ok(sheen) = self.brush(rt, color_f_alpha(colors::TEXT_PRIMARY, 0.08)) {
            let b: ID2D1Brush = sheen.into();
            unsafe {
                rt.DrawLine(
                    vec2(12.0, 0.5),
                    vec2((width_dip - 12.0).max(12.0), 0.5),
                    &b,
                    1.0,
                    None,
                );
            }
        }
    }

    /// Draws a frosted rounded surface card with a 1px specular border.
    pub fn draw_surface_card(
        &self,
        rt: &ID2D1RenderTarget,
        rect: D2D_RECT_F,
        radius: f32,
        fill: D2D1_COLOR_F,
        border: D2D1_COLOR_F,
    ) {
        let rr = D2D1_ROUNDED_RECT {
            rect,
            radiusX: radius,
            radiusY: radius,
        };
        if let Ok(fill_brush) = self.brush(rt, fill) {
            let b: ID2D1Brush = fill_brush.into();
            unsafe {
                rt.FillRoundedRectangle(&rr, &b);
            }
        }
        if border.a > 0.0 {
            if let Ok(stroke_brush) = self.brush(rt, border) {
                let b: ID2D1Brush = stroke_brush.into();
                let inset = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: rect.left + 0.5,
                        top: rect.top + 0.5,
                        right: rect.right - 0.5,
                        bottom: rect.bottom - 0.5,
                    },
                    radiusX: (radius - 0.5).max(0.0),
                    radiusY: (radius - 0.5).max(0.0),
                };
                unsafe {
                    rt.DrawRoundedRectangle(&inset, &b, metrics::HAIRLINE_WIDTH, None);
                }
            }
        }
    }

    /// Draws a crisp text string inside `rect`.
    pub fn draw_text(
        &self,
        rt: &ID2D1RenderTarget,
        text: &str,
        fmt: &IDWriteTextFormat,
        rect: D2D_RECT_F,
        color: D2D1_COLOR_F,
    ) {
        if text.is_empty() {
            return;
        }
        if let Ok(brush) = self.brush(rt, color) {
            let wide = to_wide(text);
            let b: ID2D1Brush = brush.into();
            unsafe {
                rt.DrawText(
                    &wide,
                    fmt,
                    &rect,
                    &b,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    DWRITE_MEASURING_MODE_NATURAL,
                );
            }
        }
    }

    /// Draws a Raycast / CleanShot-style glass pill button with optional icon and label.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_pill_button(
        &self,
        rt: &ID2D1RenderTarget,
        rect: D2D_RECT_F,
        label: &str,
        icon: Option<IconKind>,
        style: PillButtonStyle,
        hovered: bool,
        pressed: bool,
        active: bool,
        text_fmt: &IDWriteTextFormat,
    ) {
        let (fill, border, fg) = match style {
            PillButtonStyle::Ghost => {
                if active {
                    (
                        color_f_alpha(colors::ACCENT_FOCUS, 0.16),
                        color_f_alpha(colors::ACCENT_FOCUS, 0.42),
                        color_f(colors::ACCENT_FOCUS),
                    )
                } else if pressed {
                    (
                        color_f(colors::SURFACE_ACTIVE),
                        color_f(colors::BORDER_SPECULAR),
                        color_f(colors::TEXT_PRIMARY),
                    )
                } else if hovered {
                    (
                        color_f(colors::SURFACE_HOVER),
                        color_f(colors::BORDER_SPECULAR),
                        color_f(colors::TEXT_PRIMARY),
                    )
                } else {
                    (
                        D2D1_COLOR_F {
                            r: 0.0,
                            g: 0.0,
                            b: 0.0,
                            a: 0.0,
                        },
                        D2D1_COLOR_F {
                            r: 0.0,
                            g: 0.0,
                            b: 0.0,
                            a: 0.0,
                        },
                        color_f(colors::TEXT_SECONDARY),
                    )
                }
            }
            PillButtonStyle::Subtle => {
                if active {
                    (
                        color_f_alpha(colors::ACCENT_FOCUS, 0.16),
                        color_f_alpha(colors::ACCENT_FOCUS, 0.48),
                        color_f(colors::ACCENT_FOCUS),
                    )
                } else if pressed {
                    (
                        color_f(colors::SURFACE_ACTIVE),
                        color_f_alpha(colors::TEXT_PRIMARY, 0.18),
                        color_f(colors::TEXT_PRIMARY),
                    )
                } else if hovered {
                    (
                        color_f(colors::SURFACE_HOVER),
                        color_f_alpha(colors::TEXT_PRIMARY, 0.16),
                        color_f(colors::TEXT_PRIMARY),
                    )
                } else {
                    (
                        color_f_alpha(colors::SURFACE_CARD, 0.85),
                        color_f(colors::BORDER_SPECULAR),
                        color_f(colors::TEXT_PRIMARY),
                    )
                }
            }
            PillButtonStyle::Accent => {
                let bg = if pressed {
                    ColorToken::rgb(0x3B, 0xD1, 0xBB)
                } else if hovered {
                    ColorToken::rgb(0x7B, 0xF3, 0xE1)
                } else {
                    colors::ACCENT_FOCUS
                };
                (
                    color_f(bg),
                    color_f_alpha(colors::TEXT_PRIMARY, 0.25),
                    color_f(ColorToken::rgb(0x0D, 0x11, 0x17)),
                )
            }
            PillButtonStyle::AccentTinted => {
                let alpha = if pressed {
                    0.26
                } else if hovered {
                    0.22
                } else {
                    0.14
                };
                (
                    color_f_alpha(colors::ACCENT_FOCUS, alpha),
                    color_f_alpha(colors::ACCENT_FOCUS, 0.45),
                    color_f(colors::ACCENT_FOCUS),
                )
            }
            PillButtonStyle::Danger => {
                let alpha = if pressed {
                    0.28
                } else if hovered {
                    0.22
                } else {
                    0.12
                };
                (
                    color_f_alpha(colors::STATUS_DANGER, alpha),
                    color_f_alpha(colors::STATUS_DANGER, 0.45),
                    color_f(colors::STATUS_DANGER),
                )
            }
        };

        let radius = DARK_FROSTED_GLASS.metrics.button_radius;
        self.draw_surface_card(rt, rect, radius, fill, border);

        let w = rect.right - rect.left;
        let h = rect.bottom - rect.top;
        let cy = rect.top + h * 0.5;

        match (icon, label.is_empty()) {
            (Some(ic), true) => {
                self.draw_icon(rt, ic, rect.left + w * 0.5, cy, 14.0, fg);
            }
            (Some(ic), false) => {
                let icon_x = rect.left + 14.0;
                self.draw_icon(rt, ic, icon_x, cy, 13.0, fg);
                let text_rect = D2D_RECT_F {
                    left: rect.left + 25.0,
                    top: rect.top,
                    right: rect.right - 8.0,
                    bottom: rect.bottom,
                };
                self.draw_text(rt, label, text_fmt, text_rect, fg);
            }
            (None, false) => {
                let text_rect = D2D_RECT_F {
                    left: rect.left + 8.0,
                    top: rect.top,
                    right: rect.right - 8.0,
                    bottom: rect.bottom,
                };
                self.draw_text(rt, label, text_fmt, text_rect, fg);
            }
            (None, true) => {}
        }
    }

    /// Draws a frosted segmented switch and returns each segment's hit-test rectangle.
    pub fn draw_segmented_control(
        &self,
        rt: &ID2D1RenderTarget,
        rect: D2D_RECT_F,
        labels: &[&str],
        active_idx: usize,
        hovered_idx: Option<usize>,
        text_fmt: &IDWriteTextFormat,
    ) -> Vec<D2D_RECT_F> {
        let mut rects = Vec::with_capacity(labels.len());
        if labels.is_empty() {
            return rects;
        }
        self.draw_surface_card(
            rt,
            rect,
            DARK_FROSTED_GLASS.metrics.button_radius,
            color_f_alpha(ColorToken::rgb(0x0E, 0x10, 0x15), 0.72),
            color_f(colors::BORDER_SPECULAR),
        );

        let pad = 2.0;
        let inner_w = (rect.right - rect.left - pad * 2.0).max(1.0);
        let seg_w = inner_w / (labels.len() as f32);

        for (i, label) in labels.iter().enumerate() {
            let seg = D2D_RECT_F {
                left: rect.left + pad + (i as f32) * seg_w,
                top: rect.top + pad,
                right: rect.left + pad + ((i + 1) as f32) * seg_w,
                bottom: rect.bottom - pad,
            };
            rects.push(seg);

            let is_active = i == active_idx;
            let is_hovered = hovered_idx == Some(i);
            if is_active {
                self.draw_surface_card(
                    rt,
                    seg,
                    DARK_FROSTED_GLASS.metrics.badge_radius,
                    color_f(colors::SURFACE_ACTIVE),
                    color_f_alpha(colors::ACCENT_FOCUS, 0.42),
                );
            } else if is_hovered {
                self.draw_surface_card(
                    rt,
                    seg,
                    DARK_FROSTED_GLASS.metrics.badge_radius,
                    color_f_alpha(colors::SURFACE_HOVER, 0.8),
                    D2D1_COLOR_F {
                        r: 0.0,
                        g: 0.0,
                        b: 0.0,
                        a: 0.0,
                    },
                );
            }

            let fg = if is_active {
                color_f(colors::ACCENT_FOCUS)
            } else if is_hovered {
                color_f(colors::TEXT_PRIMARY)
            } else {
                color_f(colors::TEXT_SECONDARY)
            };
            self.draw_text(rt, label, text_fmt, seg, fg);
        }

        rects
    }

    /// Draws a smooth Win11 pill toggle switch at `(x, y)` (40×22 DIP) and returns its hit rect.
    pub fn draw_toggle_switch(
        &self,
        rt: &ID2D1RenderTarget,
        x: f32,
        y: f32,
        on: bool,
        hovered: bool,
    ) -> D2D_RECT_F {
        let w = 40.0;
        let h = 22.0;
        let r = rect_f(x, y, w, h);
        let (track_fill, track_border, knob_color) = if on {
            let fill = if hovered {
                ColorToken::rgb(0x7B, 0xF3, 0xE1)
            } else {
                colors::ACCENT_FOCUS
            };
            (
                color_f(fill),
                color_f_alpha(colors::TEXT_PRIMARY, 0.15),
                color_f(ColorToken::rgb(0x0D, 0x11, 0x17)),
            )
        } else {
            let fill = if hovered {
                colors::SURFACE_ACTIVE
            } else {
                colors::SURFACE_HOVER
            };
            (
                color_f(fill),
                color_f(colors::BORDER_SPECULAR),
                color_f(colors::TEXT_PRIMARY),
            )
        };

        self.draw_surface_card(rt, r, h * 0.5, track_fill, track_border);

        let knob_radius = 7.5;
        let knob_cx = if on { x + w - 11.0 } else { x + 11.0 };
        let knob_cy = y + h * 0.5;
        if let Ok(knob_brush) = self.brush(rt, knob_color) {
            let b: ID2D1Brush = knob_brush.into();
            let ellipse = D2D1_ELLIPSE {
                point: vec2(knob_cx, knob_cy),
                radiusX: knob_radius,
                radiusY: knob_radius,
            };
            unsafe {
                rt.FillEllipse(&ellipse, &b);
            }
        }
        r
    }

    /// Draws a sleek rounded progress bar with optional pulsing indeterminate sweep.
    pub fn draw_progress_bar(
        &self,
        rt: &ID2D1RenderTarget,
        rect: D2D_RECT_F,
        fraction: Option<f32>,
        phase: f32,
    ) {
        let h = (rect.bottom - rect.top).max(4.0);
        let radius = h * 0.5;
        self.draw_surface_card(
            rt,
            rect,
            radius,
            color_f_alpha(ColorToken::rgb(0x0D, 0x10, 0x15), 0.9),
            color_f(colors::BORDER_SPECULAR),
        );

        let w = (rect.right - rect.left).max(0.0);
        let fill_rect = if let Some(frac) = fraction {
            let clamped = frac.clamp(0.0, 1.0);
            if clamped <= 0.001 {
                return;
            }
            D2D_RECT_F {
                left: rect.left,
                top: rect.top,
                right: rect.left + (w * clamped).max(h),
                bottom: rect.bottom,
            }
        } else {
            let seg = (w * 0.30).max(h * 2.0);
            let travel = (w - seg).max(1.0);
            let t = (phase % 2.0 - 1.0).abs();
            let start = rect.left + (1.0 - t) * travel;
            D2D_RECT_F {
                left: start,
                top: rect.top,
                right: (start + seg).min(rect.right),
                bottom: rect.bottom,
            }
        };

        self.draw_surface_card(
            rt,
            fill_rect,
            radius,
            color_f(colors::ACCENT_FOCUS),
            D2D1_COLOR_F {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.0,
            },
        );
    }

    /// Draws a compact frosted micro-badge with a colored status dot (`PP-OCRv5 · 34ms`, `缓存 · <1ms`).
    pub fn draw_status_badge(
        &self,
        rt: &ID2D1RenderTarget,
        rect: D2D_RECT_F,
        text: &str,
        dot_color: ColorToken,
        dot_alpha: f32,
        text_fmt: &IDWriteTextFormat,
    ) {
        self.draw_surface_card(
            rt,
            rect,
            DARK_FROSTED_GLASS.metrics.badge_radius,
            color_f_alpha(colors::SURFACE_CARD, 0.82),
            color_f(colors::BORDER_SPECULAR),
        );

        let cy = (rect.top + rect.bottom) * 0.5;
        if let Ok(dot_brush) = self.brush(rt, color_f_alpha(dot_color, dot_alpha)) {
            let b: ID2D1Brush = dot_brush.into();
            let dot = D2D1_ELLIPSE {
                point: vec2(rect.left + 9.0, cy),
                radiusX: 3.0,
                radiusY: 3.0,
            };
            unsafe {
                rt.FillEllipse(&dot, &b);
            }
        }

        let text_rect = D2D_RECT_F {
            left: rect.left + 16.0,
            top: rect.top,
            right: rect.right - 7.0,
            bottom: rect.bottom,
        };
        self.draw_text(
            rt,
            text,
            text_fmt,
            text_rect,
            color_f(colors::TEXT_SECONDARY),
        );
    }

    /// Draws a floating frosted toast pill centered near the bottom of the window.
    pub fn draw_toast_pill(
        &self,
        rt: &ID2D1RenderTarget,
        window_w: f32,
        window_h: f32,
        text: &str,
        accent: ColorToken,
        text_fmt: &IDWriteTextFormat,
    ) {
        let est_w = ((text.chars().count() as f32) * 10.5 + 44.0).clamp(112.0, window_w - 40.0);
        let h = 30.0;
        let x = ((window_w - est_w) * 0.5).max(12.0);
        let y = (window_h - h - 54.0).max(12.0);
        let r = rect_f(x, y, est_w, h);

        self.draw_surface_card(
            rt,
            r,
            h * 0.5,
            color_f_alpha(ColorToken::rgb(0x14, 0x18, 0x20), 0.96),
            color_f_alpha(accent, 0.55),
        );

        self.draw_icon(
            rt,
            IconKind::Check,
            x + 15.0,
            y + h * 0.5,
            12.0,
            color_f(accent),
        );
        let text_rect = D2D_RECT_F {
            left: x + 24.0,
            top: y,
            right: x + est_w - 10.0,
            bottom: y + h,
        };
        self.draw_text(rt, text, text_fmt, text_rect, color_f(colors::TEXT_PRIMARY));
    }

    /// Draws crisp 1.5px bespoke linear vector icons centered at `(cx, cy)`.
    pub fn draw_icon(
        &self,
        rt: &ID2D1RenderTarget,
        icon: IconKind,
        cx: f32,
        cy: f32,
        size: f32,
        color: D2D1_COLOR_F,
    ) {
        let Ok(brush_solid) = self.brush(rt, color) else {
            return;
        };
        let brush: ID2D1Brush = brush_solid.into();
        let s = size * 0.5;
        let stroke = 1.45;
        let style = &self.round_stroke;

        let line = |x0: f32, y0: f32, x1: f32, y1: f32| unsafe {
            rt.DrawLine(
                vec2(cx + x0 * s, cy + y0 * s),
                vec2(cx + x1 * s, cy + y1 * s),
                &brush,
                stroke,
                style,
            );
        };

        match icon {
            IconKind::Copy => {
                let back = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: cx - 0.85 * s,
                        top: cy - 0.85 * s,
                        right: cx + 0.30 * s,
                        bottom: cy + 0.30 * s,
                    },
                    radiusX: 1.8,
                    radiusY: 1.8,
                };
                let front = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: cx - 0.30 * s,
                        top: cy - 0.30 * s,
                        right: cx + 0.85 * s,
                        bottom: cy + 0.85 * s,
                    },
                    radiusX: 1.8,
                    radiusY: 1.8,
                };
                unsafe {
                    rt.DrawRoundedRectangle(&back, &brush, stroke, style);
                    rt.DrawRoundedRectangle(&front, &brush, stroke, style);
                }
            }
            IconKind::Pin | IconKind::StayOnTop => {
                // Diagonal push-pin silhouette
                line(-0.20, -0.85, 0.85, 0.20);
                line(-0.05, -0.65, -0.55, 0.05);
                line(0.65, 0.05, -0.05, 0.55);
                line(-0.65, -0.05, 0.05, 0.65);
                line(-0.30, 0.30, -0.85, 0.85);
            }
            IconKind::Sparkles => {
                // 4-point AI star + tiny accent star
                self.draw_star_path(rt, cx - 0.12 * s, cy + 0.05 * s, 0.72 * s, &brush, stroke);
                line(0.55, -0.82, 0.55, -0.40);
                line(0.34, -0.61, 0.76, -0.61);
            }
            IconKind::ImageOverlay => {
                let frame = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: cx - 0.85 * s,
                        top: cy - 0.72 * s,
                        right: cx + 0.85 * s,
                        bottom: cy + 0.72 * s,
                    },
                    radiusX: 2.0,
                    radiusY: 2.0,
                };
                unsafe {
                    rt.DrawRoundedRectangle(&frame, &brush, stroke, style);
                }
                // Mountain polyline + sun dot
                line(-0.70, 0.45, -0.20, -0.10);
                line(-0.20, -0.10, 0.15, 0.28);
                line(0.15, 0.28, 0.45, -0.02);
                line(0.45, -0.02, 0.72, 0.45);
                let sun = D2D1_ELLIPSE {
                    point: vec2(cx - 0.38 * s, cy - 0.30 * s),
                    radiusX: 1.3,
                    radiusY: 1.3,
                };
                unsafe {
                    rt.FillEllipse(&sun, &brush);
                }
            }
            IconKind::Retry => {
                // Circular arrow arc
                if let Ok(path) = unsafe { self.d2d_factory.CreatePathGeometry() } {
                    if let Ok(sink) = unsafe { path.Open() } {
                        unsafe {
                            let r = 0.72 * s;
                            sink.BeginFigure(vec2(cx + r, cy), D2D1_FIGURE_BEGIN_HOLLOW);
                            let arc = D2D1_ARC_SEGMENT {
                                point: vec2(cx, cy - r),
                                size: D2D_SIZE_F {
                                    width: r,
                                    height: r,
                                },
                                rotationAngle: 0.0,
                                sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
                                arcSize: D2D1_ARC_SIZE_SMALL,
                            };
                            // 270 deg clockwise via two small arcs
                            let arc1 = D2D1_ARC_SEGMENT {
                                point: vec2(cx - r, cy),
                                size: D2D_SIZE_F {
                                    width: r,
                                    height: r,
                                },
                                rotationAngle: 0.0,
                                sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
                                arcSize: D2D1_ARC_SIZE_SMALL,
                            };
                            sink.AddArc(&arc1);
                            sink.AddArc(&arc);
                            sink.EndFigure(D2D1_FIGURE_END_OPEN);
                            let _ = sink.Close();
                            let geom: ID2D1Geometry = path.into();
                            rt.DrawGeometry(&geom, &brush, stroke, style);
                        }
                    }
                }
                line(0.0, -0.72, -0.28, -0.95);
                line(0.0, -0.72, -0.26, -0.45);
            }
            IconKind::Close => {
                line(-0.62, -0.62, 0.62, 0.62);
                line(0.62, -0.62, -0.62, 0.62);
            }
            IconKind::Settings => {
                let outer = D2D1_ELLIPSE {
                    point: vec2(cx, cy),
                    radiusX: 0.45 * s,
                    radiusY: 0.45 * s,
                };
                unsafe {
                    rt.DrawEllipse(&outer, &brush, stroke, style);
                }
                for step in 0..8 {
                    let angle = (step as f32) * std::f32::consts::FRAC_PI_4;
                    let (sin_a, cos_a) = angle.sin_cos();
                    line(0.62 * cos_a, 0.62 * sin_a, 0.88 * cos_a, 0.88 * sin_a);
                }
            }
            IconKind::Download => {
                line(0.0, -0.78, 0.0, 0.40);
                line(-0.42, 0.0, 0.0, 0.42);
                line(0.42, 0.0, 0.0, 0.42);
                line(-0.75, 0.78, 0.75, 0.78);
            }
            IconKind::Trash => {
                line(-0.75, -0.55, 0.75, -0.55);
                line(-0.28, -0.82, 0.28, -0.82);
                line(-0.55, -0.55, -0.46, 0.80);
                line(0.55, -0.55, 0.46, 0.80);
                line(-0.46, 0.80, 0.46, 0.80);
                line(-0.18, -0.25, -0.15, 0.50);
                line(0.18, -0.25, 0.15, 0.50);
            }
            IconKind::Check => {
                line(-0.68, 0.05, -0.18, 0.55);
                line(-0.18, 0.55, 0.72, -0.52);
            }
            IconKind::Translate => {
                // Stylized "A" + arrow
                line(-0.78, 0.65, -0.35, -0.65);
                line(-0.35, -0.65, 0.08, 0.65);
                line(-0.62, 0.22, -0.08, 0.22);
                line(0.25, -0.35, 0.82, -0.35);
                line(0.55, -0.60, 0.82, -0.35);
                line(0.55, -0.10, 0.82, -0.35);
                line(0.82, 0.35, 0.25, 0.35);
                line(0.52, 0.10, 0.25, 0.35);
                line(0.52, 0.60, 0.25, 0.35);
            }
            IconKind::Eye => {
                line(-0.85, 0.0, -0.35, -0.45);
                line(-0.35, -0.45, 0.35, -0.45);
                line(0.35, -0.45, 0.85, 0.0);
                line(-0.85, 0.0, -0.35, 0.45);
                line(-0.35, 0.45, 0.35, 0.45);
                line(0.35, 0.45, 0.85, 0.0);
                let pupil = D2D1_ELLIPSE {
                    point: vec2(cx, cy),
                    radiusX: 0.24 * s,
                    radiusY: 0.24 * s,
                };
                unsafe {
                    rt.DrawEllipse(&pupil, &brush, stroke, style);
                }
            }
            IconKind::Folder => {
                line(-0.85, -0.62, -0.20, -0.62);
                line(-0.20, -0.62, 0.0, -0.38);
                line(0.0, -0.38, 0.85, -0.38);
                line(0.85, -0.38, 0.85, 0.68);
                line(0.85, 0.68, -0.85, 0.68);
                line(-0.85, 0.68, -0.85, -0.62);
            }
            IconKind::Swap => {
                line(-0.75, -0.32, 0.75, -0.32);
                line(0.42, -0.62, 0.75, -0.32);
                line(0.42, -0.02, 0.75, -0.32);
                line(0.75, 0.32, -0.75, 0.32);
                line(-0.42, 0.02, -0.75, 0.32);
                line(-0.42, 0.62, -0.75, 0.32);
            }
            IconKind::Cancel => {
                let circle = D2D1_ELLIPSE {
                    point: vec2(cx, cy),
                    radiusX: 0.75 * s,
                    radiusY: 0.75 * s,
                };
                unsafe {
                    rt.DrawEllipse(&circle, &brush, stroke, style);
                }
                line(-0.48, -0.48, 0.48, 0.48);
            }
            IconKind::Info => {
                let circle = D2D1_ELLIPSE {
                    point: vec2(cx, cy),
                    radiusX: 0.78 * s,
                    radiusY: 0.78 * s,
                };
                unsafe {
                    rt.DrawEllipse(&circle, &brush, stroke, style);
                }
                line(0.0, -0.08, 0.0, 0.42);
                let dot = D2D1_ELLIPSE {
                    point: vec2(cx, cy - 0.36 * s),
                    radiusX: 1.0,
                    radiusY: 1.0,
                };
                unsafe {
                    rt.FillEllipse(&dot, &brush);
                }
            }
            IconKind::Cpu => {
                let chip = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: cx - 0.52 * s,
                        top: cy - 0.52 * s,
                        right: cx + 0.52 * s,
                        bottom: cy + 0.52 * s,
                    },
                    radiusX: 1.6,
                    radiusY: 1.6,
                };
                unsafe {
                    rt.DrawRoundedRectangle(&chip, &brush, stroke, style);
                }
                for offset in [-0.24f32, 0.24f32] {
                    line(offset, -0.85, offset, -0.55);
                    line(offset, 0.55, offset, 0.85);
                    line(-0.85, offset, -0.55, offset);
                    line(0.55, offset, 0.85, offset);
                }
            }
            IconKind::Globe => {
                let outer = D2D1_ELLIPSE {
                    point: vec2(cx, cy),
                    radiusX: 0.78 * s,
                    radiusY: 0.78 * s,
                };
                let meridian = D2D1_ELLIPSE {
                    point: vec2(cx, cy),
                    radiusX: 0.36 * s,
                    radiusY: 0.78 * s,
                };
                unsafe {
                    rt.DrawEllipse(&outer, &brush, stroke, style);
                    rt.DrawEllipse(&meridian, &brush, stroke * 0.85, style);
                }
                line(-0.76, 0.0, 0.76, 0.0);
            }
            IconKind::Save => {
                let body = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: cx - 0.78 * s,
                        top: cy - 0.78 * s,
                        right: cx + 0.78 * s,
                        bottom: cy + 0.78 * s,
                    },
                    radiusX: 1.8,
                    radiusY: 1.8,
                };
                unsafe {
                    rt.DrawRoundedRectangle(&body, &brush, stroke, style);
                }
                line(-0.42, -0.78, -0.42, -0.20);
                line(-0.42, -0.20, 0.42, -0.20);
                line(0.42, -0.20, 0.42, -0.78);
                line(-0.42, 0.78, -0.42, 0.25);
                line(-0.42, 0.25, 0.42, 0.25);
                line(0.42, 0.25, 0.42, 0.78);
            }
        }
    }

    fn draw_star_path(
        &self,
        rt: &ID2D1RenderTarget,
        cx: f32,
        cy: f32,
        r: f32,
        brush: &ID2D1Brush,
        stroke: f32,
    ) {
        let Ok(path) = (unsafe { self.d2d_factory.CreatePathGeometry() }) else {
            return;
        };
        let Ok(sink) = (unsafe { path.Open() }) else {
            return;
        };
        let inner = r * 0.28;
        let pts = [
            vec2(cx, cy - r),
            vec2(cx + inner, cy - inner),
            vec2(cx + r, cy),
            vec2(cx + inner, cy + inner),
            vec2(cx, cy + r),
            vec2(cx - inner, cy + inner),
            vec2(cx - r, cy),
            vec2(cx - inner, cy - inner),
        ];
        unsafe {
            sink.BeginFigure(pts[0], D2D1_FIGURE_BEGIN_HOLLOW);
            sink.AddLines(&pts[1..]);
            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
            let _ = sink.Close();
            let geom: ID2D1Geometry = path.into();
            rt.DrawGeometry(&geom, brush, stroke, &self.round_stroke);
        }
    }
}

/// Cached standard DirectWrite text formats shared by panel windows.
pub struct UiTypography {
    pub title: IDWriteTextFormat,
    pub section: IDWriteTextFormat,
    pub body: IDWriteTextFormat,
    pub body_center: IDWriteTextFormat,
    pub caption: IDWriteTextFormat,
    pub badge: IDWriteTextFormat,
    pub badge_center: IDWriteTextFormat,
    pub mono: IDWriteTextFormat,
    pub button: IDWriteTextFormat,
    pub button_left: IDWriteTextFormat,
}

impl UiTypography {
    pub fn new(gfx: &GraphicsContext) -> Result<Self, PanelError> {
        let ui = DARK_FROSTED_GLASS.fonts.primary_ui;
        let mono = DARK_FROSTED_GLASS.fonts.monospace;
        Ok(Self {
            title: gfx.create_text_format(
                DARK_FROSTED_GLASS.fonts.display,
                14.0,
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                false,
                true,
            )?,
            section: gfx.create_text_format(
                ui,
                13.0,
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                false,
                true,
            )?,
            body: gfx.create_text_format(
                ui,
                12.5,
                DWRITE_FONT_WEIGHT_NORMAL,
                DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                true,
                false,
            )?,
            body_center: gfx.create_text_format(
                ui,
                12.5,
                DWRITE_FONT_WEIGHT_NORMAL,
                DWRITE_TEXT_ALIGNMENT_CENTER,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                true,
                false,
            )?,
            caption: gfx.create_text_format(
                ui,
                11.5,
                DWRITE_FONT_WEIGHT_NORMAL,
                DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                false,
                true,
            )?,
            badge: gfx.create_text_format(
                ui,
                11.0,
                DWRITE_FONT_WEIGHT_MEDIUM,
                DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                false,
                true,
            )?,
            badge_center: gfx.create_text_format(
                ui,
                11.0,
                DWRITE_FONT_WEIGHT_MEDIUM,
                DWRITE_TEXT_ALIGNMENT_CENTER,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                false,
                true,
            )?,
            mono: gfx.create_text_format(
                mono,
                12.0,
                DWRITE_FONT_WEIGHT_MEDIUM,
                DWRITE_TEXT_ALIGNMENT_CENTER,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                false,
                true,
            )?,
            button: gfx.create_text_format(
                ui,
                12.0,
                DWRITE_FONT_WEIGHT_MEDIUM,
                DWRITE_TEXT_ALIGNMENT_CENTER,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                false,
                true,
            )?,
            button_left: gfx.create_text_format(
                ui,
                12.0,
                DWRITE_FONT_WEIGHT_MEDIUM,
                DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                false,
                true,
            )?,
        })
    }
}

/// Computes the exact client physical rectangle of `hwnd`.
pub fn client_size(hwnd: HWND) -> (u32, u32) {
    let mut rc = RECT::default();
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::GetClientRect(hwnd, &mut rc);
    }
    (
        (rc.right - rc.left).max(1) as u32,
        (rc.bottom - rc.top).max(1) as u32,
    )
}

/// Helper for formatting human-readable byte sizes (e.g. `"21.5 MB"`, `"1.06 GB"`).
pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.0} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

/// Helper returning a readable label for a language pair.
pub fn format_lang_pair(from: &str, to: &str) -> String {
    format!("{} → {}", lang_short_name(from), lang_short_name(to))
}

/// Returns concise Chinese display labels for canonical language codes.
pub fn lang_short_name(code: &str) -> &'static str {
    match code.trim().to_ascii_lowercase().as_str() {
        "auto" | "" => "自动",
        "zh" | "zh-cn" | "zh-hans" => "简中",
        "zh-tw" | "zh-hant" => "繁中",
        "en" | "en-us" | "en-gb" => "英",
        "ja" | "jp" => "日",
        "ko" | "kr" => "韩",
        "fr" => "法",
        "de" => "德",
        "es" => "西",
        "ru" => "俄",
        _ => "自动",
    }
}

/// Standard quick language pairs offered in the Result Card header and Settings.
pub const QUICK_LANG_PAIRS: &[(&str, &str)] = &[
    ("auto", "zh-CN"),
    ("en", "zh-CN"),
    ("zh-CN", "en"),
    ("ja", "zh-CN"),
    ("ko", "zh-CN"),
];

/// Unused weight import guard helper for bold headers.
#[allow(dead_code)]
pub const FONT_WEIGHT_BOLD: DWRITE_FONT_WEIGHT = DWRITE_FONT_WEIGHT_BOLD;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_crlf_handles_mixed_endings() {
        assert_eq!(normalize_crlf("a\nb\r\nc\rd"), "a\r\nb\r\nc\r\nd");
        assert_eq!(normalize_crlf("single"), "single");
        assert_eq!(normalize_crlf(""), "");
    }

    #[test]
    fn format_bytes_scales_cleanly() {
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(22_544_000), "21.5 MB");
        assert_eq!(format_bytes(1_133_080_512), "1.06 GB");
    }

    #[test]
    fn format_lang_pair_uses_concise_chinese_labels() {
        assert_eq!(format_lang_pair("auto", "zh-CN"), "自动 → 简中");
        assert_eq!(format_lang_pair("en", "zh-CN"), "英 → 简中");
        assert_eq!(format_lang_pair("zh-CN", "en"), "简中 → 英");
        assert_eq!(format_lang_pair("ja", "zh-CN"), "日 → 简中");
        assert_eq!(format_lang_pair("ko", "zh-CN"), "韩 → 简中");
    }

    #[test]
    fn acrylic_dc_surface_binds_resizes_and_renders_cleanly() {
        let gfx = GraphicsContext::new().expect("GraphicsContext::new");
        let mut surface = gfx
            .create_acrylic_surface(160, 96, 144)
            .expect("create_acrylic_surface");
        surface.bind().expect("BindDC initial");
        let rt = surface.dc_target();
        unsafe {
            rt.BeginDraw();
            gfx.draw_acrylic_backdrop(&rt, 160.0 / 1.5, 96.0 / 1.5);
            rt.EndDraw(None, None).expect("EndDraw initial");
        }

        // Resize backing DIBSection and verify second frame renders cleanly too.
        surface
            .ensure_size(240, 144, 144)
            .expect("ensure_size resize");
        surface.bind().expect("BindDC resized");
        let rt2 = surface.dc_target();
        unsafe {
            rt2.BeginDraw();
            gfx.draw_acrylic_backdrop(&rt2, 240.0 / 1.5, 144.0 / 1.5);
            rt2.EndDraw(None, None).expect("EndDraw resized");
        }
    }
}
