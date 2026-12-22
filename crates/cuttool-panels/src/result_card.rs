//! Smart-Anchored Dark Frosted Glass Result Card for OCR and Streaming Translation.
//!
//! Renders a borderless Win11 Acrylic floating card anchored neatly beside the user's
//! screenshot selection (never overlapping when screen space permits), featuring:
//! - Minimalist draggable header with mode pill, clickable language-pair switcher,
//!   engine + latency micro-badge, `双语文本 | 原位译图` segmented switch, and icon actions
//! - Native Win32 dark `EDIT` controls for crisp IME/selection/copy-paste
//! - Live token-by-token streaming updates on `AiEvent::TranslateDelta`
//! - Actionable inline glass banner when no cloud API key or local offline model is ready
//! - Direct2D GPU-scaled `原位译图` (In-Place Translated Image Overlay) with press-to-peek
//!   original comparison, copy, save, and Pin integration.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::mem::size_of;
use std::sync::{Arc, Mutex, Once};

use cuttool_capture::{
    copy_image_to_clipboard_async_with_format, copy_text_to_clipboard, quick_save_image,
    CapturedImage, ScreenRect,
};
use cuttool_common::ipc::{error_codes, AiEvent, OcrLine, OcrResult};
use cuttool_common::models::{
    find_model, inspect_model_in_dir, InstallStatus, MODEL_ID_HY_MT_1_5_1_8B_Q4,
    MODEL_ID_LLAMA_SERVER_WIN_X64,
};
use cuttool_common::paths;
use cuttool_common::settings::{
    AppSettings, OcrMode, TranslateAutoCopyMode, TranslateEngine, TranslateViewMode,
};
use cuttool_common::theme::{colors, ColorToken, DARK_FROSTED_GLASS};
use windows::Win32::Foundation::{
    D2DERR_RECREATE_TARGET, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::Direct2D::{
    ID2D1Bitmap, ID2D1Brush, ID2D1RenderTarget, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, EndPaint, GetMonitorInfoW, InvalidateRect, MonitorFromRect, ScreenToClient, HDC,
    MONITORINFO, MONITOR_DEFAULTTONEAREST, PAINTSTRUCT,
};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, SetFocus, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
    VK_CONTROL, VK_ESCAPE, VK_RETURN,
};
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, CreateWindowExW, DefWindowProcW, DestroyWindow, GetWindowLongPtrW,
    GetWindowRect, KillTimer, LoadCursorW, MoveWindow, PostMessageW, RegisterClassExW,
    SendMessageW, SetCursor, SetForegroundWindow, SetTimer, SetWindowLongPtrW, SetWindowPos,
    ShowWindow, CREATESTRUCTW, CS_DBLCLKS, CS_HREDRAW, CS_VREDRAW, GWLP_USERDATA, HTBOTTOM,
    HTBOTTOMLEFT, HTBOTTOMRIGHT, HTCAPTION, HTCLIENT, HTLEFT, HTRIGHT, HTTOP, HTTOPLEFT,
    HTTOPRIGHT, HWND_NOTOPMOST, HWND_TOPMOST, IDC_ARROW, IDC_HAND, MINMAXINFO, SWP_FRAMECHANGED,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SW_HIDE, SW_SHOW, SW_SHOWNORMAL, WM_APP,
    WM_CLOSE, WM_CREATE, WM_CTLCOLOREDIT, WM_CTLCOLORSTATIC, WM_DPICHANGED, WM_ERASEBKGND,
    WM_GETMINMAXINFO, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_NCACTIVATE,
    WM_NCCALCSIZE, WM_NCDESTROY, WM_NCHITTEST, WM_NCPAINT, WM_PAINT, WM_PRINTCLIENT, WM_SETCURSOR,
    WM_SETFONT, WM_SIZE, WM_TIMER, WNDCLASSEXW, WS_CLIPCHILDREN, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_POPUP, WS_THICKFRAME,
};
use windows_core::w;

use crate::acrylic::{
    client_size, color_f, color_f_alpha, create_dark_edit_control, current_hinstance,
    dpi_for_window, enable_acrylic_dark_glass, format_lang_pair, get_edit_text,
    handle_ctlcolor_dark_edit, point_in_rect, rect_f, scale_i32, set_edit_text, to_dip, vec2,
    AcrylicSurface, DarkEditOptions, GraphicsContext, IconKind, OwnedGdiBrush, OwnedGdiFont,
    PillButtonStyle, UiTypography, EDIT_SUBTLE_SURFACE_COLOR, EDIT_SURFACE_COLOR, QUICK_LANG_PAIRS,
};
use crate::inplace::render_inplace_translation;
use crate::settings_window::SettingsTab;
use crate::PanelError;

const RESULT_CARD_CLASS: windows_core::PCWSTR = w!("CutToolResultCardV3");

const WM_APP_AI_EVENT: u32 = WM_APP + 101;
const WM_APP_SETTINGS_UPDATE: u32 = WM_APP + 102;

const TIMER_STREAM_PULSE: usize = 1;
const TIMER_TOAST_HIDE: usize = 2;

const EDIT_ID_SOURCE: usize = 2001;
const EDIT_ID_TRANSLATED: usize = 2002;

const HEADER_H: f32 = 46.0;
const FOOTER_H: f32 = 46.0;
const OUTER_PAD: f32 = 14.0;
const RESIZE_BORDER_DIP: f32 = 6.0;

/// Primary presentation mode of a Result Card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResultCardMode {
    Ocr,
    Translate,
}

/// Active tab inside a Result Card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CardViewTab {
    BilingualText,
    InPlaceImage,
}

/// Outbound actions emitted by a Result Card back to `cuttool-ui`.
#[derive(Debug, Clone)]
pub enum ResultCardAction {
    RequestOcr {
        image: CapturedImage,
        mode: OcrMode,
        lang_hint: String,
    },
    RequestVlmOcr {
        image: CapturedImage,
    },
    RequestTranslate {
        text: String,
        from: String,
        to: String,
        engine: TranslateEngine,
        provider_id: Option<String>,
        lines_for_inplace: Option<Vec<String>>,
    },
    PinImage {
        image: CapturedImage,
        translated_image: Option<CapturedImage>,
        anchor_rect: ScreenRect,
    },
    PushInPlaceToPin {
        translated_image: CapturedImage,
    },
    OpenSettings {
        initial_tab: SettingsTab,
        auto_download_local_bundle: bool,
    },
    Closed,
}

/// Construction parameters for [`spawn_result_card`].
#[derive(Debug, Clone)]
pub struct ResultCardConfig {
    pub mode: ResultCardMode,
    pub image: CapturedImage,
    pub selection_rect: ScreenRect,
    pub settings: AppSettings,
    /// Set to `true` when spawned from an existing Screen Pin so In-Place results can sync back.
    pub from_pin: bool,
}

/// Thread-safe handle to a running Result Card window.
#[derive(Clone)]
pub struct ResultCardHandle {
    hwnd_raw: isize,
    ai_queue: Arc<Mutex<VecDeque<AiEvent>>>,
    settings_queue: Arc<Mutex<VecDeque<AppSettings>>>,
}

impl ResultCardHandle {
    #[inline]
    pub fn hwnd(&self) -> isize {
        self.hwnd_raw
    }

    /// Delivers a streaming [`AiEvent`] from a background pipe thread to the card's UI thread.
    pub fn push_ai_event(&self, event: AiEvent) {
        if let Ok(mut q) = self.ai_queue.lock() {
            q.push_back(event);
        }
        let hwnd = HWND(self.hwnd_raw as *mut c_void);
        if !hwnd.is_invalid() {
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_APP_AI_EVENT, WPARAM(0), LPARAM(0));
            }
        }
    }

    /// Pushes updated [`AppSettings`] to an open Result Card (e.g. after saving Settings).
    pub fn update_settings(&self, settings: AppSettings) {
        if let Ok(mut q) = self.settings_queue.lock() {
            q.push_back(settings);
        }
        let hwnd = HWND(self.hwnd_raw as *mut c_void);
        if !hwnd.is_invalid() {
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_APP_SETTINGS_UPDATE, WPARAM(0), LPARAM(0));
            }
        }
    }

    /// Requests the Result Card to close cleanly.
    pub fn close(&self) {
        let hwnd = HWND(self.hwnd_raw as *mut c_void);
        if !hwnd.is_invalid() {
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
    }
}

/// Computes the best non-overlapping anchor rectangle for a Result Card next to `selection`
/// strictly clamped inside `work_area`.
///
/// Placement preference order:
/// 1. Right of `selection`
/// 2. Below `selection`
/// 3. Left of `selection`
/// 4. Above `selection`
///
/// If none fits cleanly without overlapping `selection` (e.g. a nearly full-screen capture),
/// selects the side with maximum clearance and clamps cleanly inside `work_area`.
pub fn compute_anchor_rect(
    selection: ScreenRect,
    card_width: i32,
    card_height: i32,
    work_area: ScreenRect,
    gap: i32,
) -> ScreenRect {
    let sel = selection.normalized();
    let work = work_area.normalized();
    let max_w = work.width().max(1);
    let max_h = work.height().max(1);
    let w = card_width.clamp(1, max_w);
    let h = card_height.clamp(1, max_h);
    let g = gap.max(0);

    let clamp_pos = |x: i32, y: i32| -> ScreenRect {
        let cx = x.clamp(work.left, work.right - w);
        let cy = y.clamp(work.top, work.bottom - h);
        ScreenRect {
            left: cx,
            top: cy,
            right: cx + w,
            bottom: cy + h,
        }
    };

    let fits_inside = |r: ScreenRect| -> bool {
        r.left >= work.left && r.top >= work.top && r.right <= work.right && r.bottom <= work.bottom
    };

    let overlaps = |a: ScreenRect, b: ScreenRect| -> bool {
        a.left < b.right && a.right > b.left && a.top < b.bottom && a.bottom > b.top
    };

    // Preferred 4 positions: right -> below -> left -> above (aligned cleanly with selection edges).
    let right_y = sel.top.clamp(work.top, work.bottom - h);
    let below_x = sel.left.clamp(work.left, work.right - w);
    let left_y = sel.top.clamp(work.top, work.bottom - h);
    let above_x = sel.left.clamp(work.left, work.right - w);

    let candidates = [
        ScreenRect {
            left: sel.right + g,
            top: right_y,
            right: sel.right + g + w,
            bottom: right_y + h,
        },
        ScreenRect {
            left: below_x,
            top: sel.bottom + g,
            right: below_x + w,
            bottom: sel.bottom + g + h,
        },
        ScreenRect {
            left: sel.left - g - w,
            top: left_y,
            right: sel.left - g,
            bottom: left_y + h,
        },
        ScreenRect {
            left: above_x,
            top: sel.top - g - h,
            right: above_x + w,
            bottom: sel.top - g,
        },
    ];

    for cand in candidates {
        if fits_inside(cand) && !overlaps(cand, sel) {
            return cand;
        }
    }

    // Fallback for huge selections: clamp each candidate and pick the one with minimum overlap area.
    let mut best = clamp_pos(work.right - w - g, work.bottom - h - g);
    let mut best_overlap = i64::MAX;

    for cand in candidates {
        let clamped = clamp_pos(cand.left, cand.top);
        let ox = (clamped.right.min(sel.right) - clamped.left.max(sel.left)).max(0) as i64;
        let oy = (clamped.bottom.min(sel.bottom) - clamped.top.max(sel.top)).max(0) as i64;
        let area = ox * oy;
        if area < best_overlap {
            best_overlap = area;
            best = clamped;
        }
    }

    best
}

/// Queries the work area (`rcWork`, excluding taskbar) of the monitor nearest to `sel`.
pub fn monitor_work_area_for_rect(sel: ScreenRect) -> ScreenRect {
    let rc = RECT {
        left: sel.left,
        top: sel.top,
        right: sel.right.max(sel.left + 1),
        bottom: sel.bottom.max(sel.top + 1),
    };
    unsafe {
        let hmon = MonitorFromRect(&rc, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(hmon, &mut mi).as_bool() {
            return ScreenRect {
                left: mi.rcWork.left,
                top: mi.rcWork.top,
                right: mi.rcWork.right,
                bottom: mi.rcWork.bottom,
            };
        }
    }
    ScreenRect {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1040,
    }
}

/// Returns `true` if translation cannot run yet because neither the active cloud provider has an
/// API key NOR the local offline HY-MT + llama-server models are installed.
pub fn needs_translation_setup(settings: &AppSettings) -> bool {
    let has_cloud_key = settings
        .active_provider()
        .map(|p| !p.api_key.trim().is_empty())
        .unwrap_or(false);
    let has_local = is_local_translator_installed();

    match settings.default_translate_engine {
        TranslateEngine::CloudStream => !has_cloud_key && !has_local,
        TranslateEngine::LocalGpu => !has_local && !has_cloud_key,
    }
}

/// Checks whether both `hy-mt1.5-1.8b-q4` and `llama-server-win-x64` are installed on disk.
pub fn is_local_translator_installed() -> bool {
    let local_root = paths::local_data_dir();
    let gguf_ok = find_model(MODEL_ID_HY_MT_1_5_1_8B_Q4)
        .map(|spec| {
            inspect_model_in_dir(
                spec,
                &cuttool_common::models::default_install_dir(spec, &local_root),
            )
            .status
                == InstallStatus::Installed
        })
        .unwrap_or(false);
    let runtime_ok = find_model(MODEL_ID_LLAMA_SERVER_WIN_X64)
        .map(|spec| {
            inspect_model_in_dir(
                spec,
                &cuttool_common::models::default_install_dir(spec, &local_root),
            )
            .status
                == InstallStatus::Installed
        })
        .unwrap_or(false);
    gguf_ok && runtime_ok
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HitId {
    LangPill,
    LangOption(usize),
    ViewTab(usize),
    HeaderVlm,
    HeaderPin,
    HeaderTopMost,
    HeaderClose,
    RetranslateBtn,
    BannerDownloadLocal,
    BannerConfigKey,
    FooterPrimary,
    FooterSecondary,
    FooterThird,
    FooterFourth,
    FooterFifth,
    PeekOriginalToggle,
    InPlaceCanvas,
}

#[derive(Debug, Clone, Copy)]
struct HitRegion {
    id: HitId,
    rect: D2D_RECT_F,
}

struct ResultCardState {
    hwnd: HWND,
    dpi: u32,
    gfx: GraphicsContext,
    typo: UiTypography,
    surface: Option<AcrylicSurface>,
    edit_bg_brush: OwnedGdiBrush,
    edit_subtle_brush: OwnedGdiBrush,
    edit_font: OwnedGdiFont,

    source_edit: HWND,
    translated_edit: HWND,

    mode: ResultCardMode,
    view_tab: CardViewTab,
    top_most: bool,
    from_pin: bool,

    original_image: CapturedImage,
    translated_image: Option<CapturedImage>,
    original_bitmap: Option<ID2D1Bitmap>,
    translated_bitmap: Option<ID2D1Bitmap>,
    settings: AppSettings,

    ocr_lines: Vec<OcrLine>,
    translated_lines: Option<Vec<String>>,
    source_text: String,
    translated_text: String,

    from_lang: String,
    to_lang: String,
    active_engine: TranslateEngine,
    lang_menu_open: bool,

    is_ocr_running: bool,
    is_translating: bool,
    pulse_tick: u32,
    badge_text: String,
    badge_color: ColorToken,
    error_banner: Option<String>,
    missing_setup_banner: bool,

    peek_original_hold: bool,
    peek_original_toggle: bool,

    toast_text: Option<String>,
    toast_color: ColorToken,

    hit_regions: Vec<HitRegion>,
    hovered: Option<HitId>,
    pressed: Option<HitId>,
    tracking_mouse: bool,

    ai_queue: Arc<Mutex<VecDeque<AiEvent>>>,
    settings_queue: Arc<Mutex<VecDeque<AppSettings>>>,
    on_action: Arc<dyn Fn(ResultCardAction) + Send + Sync>,
}

/// Spawns a Smart-Anchored Dark Frosted Glass Result Card on the current Win32 UI thread.
pub fn spawn_result_card(
    config: ResultCardConfig,
    on_action: Arc<dyn Fn(ResultCardAction) + Send + Sync>,
) -> Result<ResultCardHandle, PanelError> {
    register_result_card_class()?;

    let work = monitor_work_area_for_rect(config.selection_rect);
    let init_dpi = 96u32;
    let logical_w = match config.mode {
        ResultCardMode::Ocr => 484.0,
        ResultCardMode::Translate => 548.0,
    };
    let logical_h = match config.mode {
        ResultCardMode::Ocr => 360.0,
        ResultCardMode::Translate => 476.0,
    };

    let init_rect = compute_anchor_rect(
        config.selection_rect,
        scale_i32(logical_w, init_dpi),
        scale_i32(logical_h, init_dpi),
        work,
        14,
    );

    let ai_queue = Arc::new(Mutex::new(VecDeque::new()));
    let settings_queue = Arc::new(Mutex::new(VecDeque::new()));

    let gfx = GraphicsContext::new()?;
    let typo = UiTypography::new(&gfx)?;

    let from_lang = config.settings.translate_from.clone();
    let to_lang = config.settings.translate_to.clone();
    let active_engine = config.settings.default_translate_engine;
    let missing_setup =
        config.mode == ResultCardMode::Translate && needs_translation_setup(&config.settings);

    let state = Box::new(ResultCardState {
        hwnd: HWND(std::ptr::null_mut()),
        dpi: init_dpi,
        gfx,
        typo,
        surface: None,
        edit_bg_brush: OwnedGdiBrush::solid(EDIT_SURFACE_COLOR),
        edit_subtle_brush: OwnedGdiBrush::solid(EDIT_SUBTLE_SURFACE_COLOR),
        edit_font: OwnedGdiFont::create(13.0, init_dpi, false, false),
        source_edit: HWND(std::ptr::null_mut()),
        translated_edit: HWND(std::ptr::null_mut()),
        mode: config.mode,
        view_tab: CardViewTab::BilingualText,
        top_most: true,
        from_pin: config.from_pin,
        original_image: config.image.clone(),
        translated_image: None,
        original_bitmap: None,
        translated_bitmap: None,
        settings: config.settings.clone(),
        ocr_lines: Vec::new(),
        translated_lines: None,
        source_text: String::new(),
        translated_text: String::new(),
        from_lang,
        to_lang,
        active_engine,
        lang_menu_open: false,
        is_ocr_running: true,
        is_translating: false,
        pulse_tick: 0,
        badge_text: "OCR 识别中…".to_string(),
        badge_color: colors::ACCENT_FOCUS,
        error_banner: None,
        missing_setup_banner: missing_setup,
        peek_original_hold: false,
        peek_original_toggle: false,
        toast_text: None,
        toast_color: colors::STATUS_SUCCESS,
        hit_regions: Vec::new(),
        hovered: None,
        pressed: None,
        tracking_mouse: false,
        ai_queue: Arc::clone(&ai_queue),
        settings_queue: Arc::clone(&settings_queue),
        on_action: Arc::clone(&on_action),
    });

    let state_ptr = Box::into_raw(state);

    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            RESULT_CARD_CLASS,
            w!("CutTool Result"),
            WS_POPUP | WS_THICKFRAME | WS_CLIPCHILDREN,
            init_rect.left,
            init_rect.top,
            init_rect.width(),
            init_rect.height(),
            None,
            None,
            Some(current_hinstance()),
            Some(state_ptr.cast::<c_void>()),
        )
    };

    let hwnd = match hwnd {
        Ok(h) => h,
        Err(e) => {
            unsafe {
                drop(Box::from_raw(state_ptr));
            }
            return Err(PanelError::Win32(format!(
                "CreateWindowExW(ResultCard) failed: {e}"
            )));
        }
    };

    // Re-anchor accurately using the window's actual monitor DPI (e.g. 150% on 2560x1600),
    // and ALWAYS trigger SWP_FRAMECHANGED so WM_NCCALCSIZE strips any Win32 non-client border.
    let actual_dpi = dpi_for_window(hwnd);
    if actual_dpi != init_dpi {
        let scaled_rect = compute_anchor_rect(
            config.selection_rect,
            scale_i32(logical_w, actual_dpi),
            scale_i32(logical_h, actual_dpi),
            work,
            scale_i32(14.0, actual_dpi),
        );
        unsafe {
            let state_ref = &mut *state_ptr;
            state_ref.dpi = actual_dpi;
            state_ref.rebuild_dpi_resources();
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                scaled_rect.left,
                scaled_rect.top,
                scaled_rect.width(),
                scaled_rect.height(),
                SWP_FRAMECHANGED,
            );
            state_ref.layout_child_controls();
        }
    } else {
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                None,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );
        }
    }

    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
        let _ = BringWindowToTop(hwnd);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetTimer(Some(hwnd), TIMER_STREAM_PULSE, 120, None);
    }

    // Kick off initial OCR immediately.
    (on_action)(ResultCardAction::RequestOcr {
        image: config.image,
        mode: config.settings.ocr_mode,
        lang_hint: config.settings.ocr_lang_hint,
    });

    Ok(ResultCardHandle {
        hwnd_raw: hwnd.0 as isize,
        ai_queue,
        settings_queue,
    })
}

fn register_result_card_class() -> Result<(), PanelError> {
    static REGISTER: Once = Once::new();
    let mut reg_err: Option<PanelError> = None;

    REGISTER.call_once(|| {
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
            lpfnWndProc: Some(result_card_wndproc),
            hInstance: current_hinstance(),
            hCursor: unsafe { LoadCursorW(None, IDC_ARROW).unwrap_or_default() },
            lpszClassName: RESULT_CARD_CLASS,
            ..Default::default()
        };
        let atom = unsafe { RegisterClassExW(&wc) };
        if atom == 0 {
            reg_err = Some(PanelError::Win32(
                "RegisterClassExW(CutToolResultCardV3) failed".into(),
            ));
        }
    });

    if let Some(err) = reg_err {
        return Err(err);
    }
    Ok(())
}

impl ResultCardState {
    fn rebuild_dpi_resources(&mut self) {
        self.edit_font = OwnedGdiFont::create(13.0, self.dpi, false, false);
        unsafe {
            let font_wp = WPARAM(self.edit_font.handle().0 as usize);
            if !self.source_edit.is_invalid() {
                let _ = SendMessageW(self.source_edit, WM_SETFONT, Some(font_wp), Some(LPARAM(1)));
            }
            if !self.translated_edit.is_invalid() {
                let _ = SendMessageW(
                    self.translated_edit,
                    WM_SETFONT,
                    Some(font_wp),
                    Some(LPARAM(1)),
                );
            }
            let (pw, ph) = client_size(self.hwnd);
            if let Some(ref mut surface) = self.surface {
                let _ = surface.ensure_size(pw, ph, self.dpi);
            }
        }
    }

    fn ensure_surface(&mut self) -> Result<(), PanelError> {
        let (pw, ph) = client_size(self.hwnd);
        if self.surface.is_none() {
            let surface = self.gfx.create_acrylic_surface(pw, ph, self.dpi)?;
            self.original_bitmap = None;
            self.translated_bitmap = None;
            self.surface = Some(surface);
        } else if let Some(ref mut surface) = self.surface {
            surface.ensure_size(pw, ph, self.dpi)?;
        }
        Ok(())
    }

    fn invalidate(&self) {
        if !self.hwnd.is_invalid() {
            unsafe {
                let _ = InvalidateRect(Some(self.hwnd), None, false);
            }
        }
    }

    fn show_toast(&mut self, msg: impl Into<String>, color: ColorToken) {
        self.toast_text = Some(msg.into());
        self.toast_color = color;
        unsafe {
            let _ = SetTimer(Some(self.hwnd), TIMER_TOAST_HIDE, 1500, None);
        }
        self.invalidate();
    }

    fn client_dip(&self) -> (f32, f32) {
        let (pw, ph) = client_size(self.hwnd);
        (to_dip(pw as i32, self.dpi), to_dip(ph as i32, self.dpi))
    }

    fn banner_height(&self) -> f32 {
        if self.mode == ResultCardMode::Translate && self.view_tab == CardViewTab::BilingualText {
            if self.error_banner.is_some() {
                78.0
            } else if self.missing_setup_banner {
                62.0
            } else {
                0.0
            }
        } else if self.mode == ResultCardMode::Ocr && self.error_banner.is_some() {
            42.0
        } else {
            0.0
        }
    }

    /// Computes layout frames for the text boxes in DIPs and repositions native Win32 `EDIT` children.
    fn layout_child_controls(&self) {
        let (w_dip, h_dip) = self.client_dip();
        let show_edits = self.view_tab == CardViewTab::BilingualText && !self.lang_menu_open;

        if !show_edits {
            unsafe {
                let _ = ShowWindow(self.source_edit, SW_HIDE);
                let _ = ShowWindow(self.translated_edit, SW_HIDE);
            }
            return;
        }

        let content_top = HEADER_H + 8.0;
        let content_bottom = (h_dip - FOOTER_H - 8.0).max(content_top + 60.0);
        let content_h = content_bottom - content_top;
        let box_x = OUTER_PAD + 6.0;
        let box_w = (w_dip - OUTER_PAD * 2.0 - 12.0).max(40.0);

        match self.mode {
            ResultCardMode::Ocr => {
                let banner_h = self.banner_height();
                let top = content_top + if banner_h > 0.0 { banner_h + 8.0 } else { 0.0 } + 24.0;
                let height = (content_bottom - top - 6.0).max(40.0);
                unsafe {
                    let _ = ShowWindow(self.translated_edit, SW_HIDE);
                    let _ = MoveWindow(
                        self.source_edit,
                        scale_i32(box_x, self.dpi),
                        scale_i32(top, self.dpi),
                        scale_i32(box_w, self.dpi),
                        scale_i32(height, self.dpi),
                        true,
                    );
                    let _ = ShowWindow(self.source_edit, SW_SHOW);
                }
            }
            ResultCardMode::Translate => {
                let banner_h = self.banner_height();
                let banner_gap = if banner_h > 0.0 { 8.0 } else { 0.0 };
                let avail_h = (content_h - banner_h - banner_gap - 12.0).max(110.0);
                let src_card_h = (avail_h * 0.34).clamp(76.0, 148.0);
                let src_edit_top = content_top + 26.0;
                let src_edit_h = (src_card_h - 32.0).max(40.0);

                let dst_card_top = content_top + src_card_h + 12.0 + banner_h + banner_gap;
                let dst_edit_top = dst_card_top + 26.0;
                let dst_edit_h = (content_bottom - dst_edit_top - 6.0).max(44.0);

                unsafe {
                    let _ = MoveWindow(
                        self.source_edit,
                        scale_i32(box_x, self.dpi),
                        scale_i32(src_edit_top, self.dpi),
                        scale_i32(box_w, self.dpi),
                        scale_i32(src_edit_h, self.dpi),
                        true,
                    );
                    let _ = ShowWindow(self.source_edit, SW_SHOW);

                    let _ = MoveWindow(
                        self.translated_edit,
                        scale_i32(box_x, self.dpi),
                        scale_i32(dst_edit_top, self.dpi),
                        scale_i32(box_w, self.dpi),
                        scale_i32(dst_edit_h, self.dpi),
                        true,
                    );
                    let _ = ShowWindow(self.translated_edit, SW_SHOW);
                }
            }
        }
    }

    fn drain_queues(&mut self) {
        let mut events = Vec::new();
        if let Ok(mut q) = self.ai_queue.lock() {
            while let Some(ev) = q.pop_front() {
                events.push(ev);
            }
        }
        for ev in events {
            self.handle_ai_event(ev);
        }

        let mut new_settings = None;
        if let Ok(mut q) = self.settings_queue.lock() {
            while let Some(s) = q.pop_front() {
                new_settings = Some(s);
            }
        }
        if let Some(s) = new_settings {
            self.settings = s;
            self.active_engine = self.settings.default_translate_engine;
            self.missing_setup_banner =
                self.mode == ResultCardMode::Translate && needs_translation_setup(&self.settings);
            self.layout_child_controls();
            self.invalidate();
        }
    }

    fn handle_ai_event(&mut self, event: AiEvent) {
        match event {
            AiEvent::OcrDone(result) => self.on_ocr_done(result),
            AiEvent::TranslateDelta {
                delta: _,
                accumulated,
            } => {
                self.is_translating = true;
                self.error_banner = None;
                self.missing_setup_banner = false;
                self.translated_text = accumulated;
                set_edit_text(self.translated_edit, &self.translated_text);
                self.badge_text = "流式翻译中…".to_string();
                self.badge_color = colors::ACCENT_FOCUS;
                self.invalidate();
            }
            AiEvent::TranslateDone {
                translated,
                lines,
                provider,
                cached,
                latency_ms,
            } => {
                self.is_translating = false;
                self.error_banner = None;
                self.missing_setup_banner = false;
                self.translated_text = translated;
                set_edit_text(self.translated_edit, &self.translated_text);

                if cached {
                    self.badge_text = "缓存 · <1ms".to_string();
                    self.badge_color = colors::STATUS_SUCCESS;
                } else {
                    self.badge_text =
                        format!("{} · {}ms", friendly_provider_name(&provider), latency_ms);
                    self.badge_color = colors::STATUS_SUCCESS;
                }

                // Auto-copy per user setting.
                match self.settings.translate_auto_copy_mode {
                    TranslateAutoCopyMode::TranslatedText => {
                        if !self.translated_text.trim().is_empty()
                            && copy_text_to_clipboard(&self.translated_text).is_ok()
                        {
                            self.show_toast("已自动复制译文", colors::STATUS_SUCCESS);
                        }
                    }
                    TranslateAutoCopyMode::OriginalImage => {
                        copy_image_to_clipboard_async_with_format(
                            self.original_image.clone(),
                            self.settings.image_format,
                        );
                        self.show_toast("已自动复制原图", colors::STATUS_SUCCESS);
                    }
                    TranslateAutoCopyMode::None => {}
                }

                // Composite In-Place Translated Image if OCR lines and line translations exist.
                if let Some(t_lines) = lines {
                    if !t_lines.is_empty() && !self.ocr_lines.is_empty() {
                        self.translated_lines = Some(t_lines.clone());
                        if let Ok(composited) = render_inplace_translation(
                            &self.original_image,
                            &self.ocr_lines,
                            &t_lines,
                        ) {
                            self.translated_image = Some(composited.clone());
                            self.translated_bitmap = None;
                            if self.from_pin {
                                (self.on_action)(ResultCardAction::PushInPlaceToPin {
                                    translated_image: composited,
                                });
                            }
                            if self.settings.default_translate_view
                                == TranslateViewMode::InPlaceOverlay
                            {
                                self.view_tab = CardViewTab::InPlaceImage;
                                self.layout_child_controls();
                            }
                        }
                    }
                } else if !self.ocr_lines.is_empty() && !self.translated_text.trim().is_empty() {
                    // Fallback line split when provider returns full block only
                    let split_lines: Vec<String> = self
                        .translated_text
                        .lines()
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .collect();
                    if split_lines.len() == self.ocr_lines.len() {
                        self.translated_lines = Some(split_lines.clone());
                        if let Ok(composited) = render_inplace_translation(
                            &self.original_image,
                            &self.ocr_lines,
                            &split_lines,
                        ) {
                            self.translated_image = Some(composited);
                            self.translated_bitmap = None;
                        }
                    }
                }

                self.update_pulse_timer();
                self.invalidate();
            }
            AiEvent::Error { code, message } => {
                self.is_ocr_running = false;
                self.is_translating = false;
                let key_is_empty = self
                    .settings
                    .active_provider()
                    .map(|p| p.api_key.trim().is_empty())
                    .unwrap_or(true);
                // Only show the "API key missing / model missing" setup banner when the key or
                // local model is genuinely absent. When a configured cloud provider returns HTTP
                // 401/403 (e.g. quota/billing/region error), surface the REAL error message!
                let truly_missing_setup = code == error_codes::MODEL_NOT_INSTALLED
                    || (code == error_codes::AUTH_FAILED
                        && self.active_engine == TranslateEngine::CloudStream
                        && key_is_empty);
                if truly_missing_setup {
                    self.missing_setup_banner = true;
                    self.error_banner = None;
                } else {
                    self.missing_setup_banner = false;
                    self.error_banner = Some(message.clone());
                    if self.mode == ResultCardMode::Translate
                        && self.translated_text.trim().is_empty()
                    {
                        set_edit_text(self.translated_edit, &format!("[错误详情]\n{message}"));
                    }
                }
                self.badge_text = "执行失败".to_string();
                self.badge_color = colors::STATUS_DANGER;
                self.update_pulse_timer();
                self.layout_child_controls();
                self.invalidate();
            }
            _ => {}
        }
    }

    fn on_ocr_done(&mut self, result: OcrResult) {
        self.is_ocr_running = false;
        self.error_banner = None;
        self.source_text = result.text.clone();
        self.ocr_lines = result.lines;
        set_edit_text(self.source_edit, &self.source_text);

        self.badge_text = format!(
            "{} · {}ms",
            friendly_engine_name(&result.engine),
            result.latency_ms
        );
        self.badge_color = colors::STATUS_SUCCESS;

        if self.mode == ResultCardMode::Ocr {
            if self.settings.ocr_auto_copy && !self.source_text.trim().is_empty() {
                if copy_text_to_clipboard(&self.source_text).is_ok() {
                    self.show_toast("已自动复制识别文本", colors::STATUS_SUCCESS);
                }
            }
        } else if !self.source_text.trim().is_empty() {
            if needs_translation_setup(&self.settings) {
                self.missing_setup_banner = true;
                self.layout_child_controls();
            } else {
                self.trigger_translation(false);
            }
        } else {
            self.error_banner = Some("未在选区中检测到文字".to_string());
            self.badge_text = "无文字".to_string();
            self.badge_color = colors::STATUS_WARNING;
            self.layout_child_controls();
        }

        self.update_pulse_timer();
        self.invalidate();
    }

    fn trigger_translation(&mut self, read_from_edit: bool) {
        if read_from_edit {
            self.source_text = get_edit_text(self.source_edit);
        }
        let text = self.source_text.trim().to_string();
        if text.is_empty() {
            self.show_toast("原文为空", colors::STATUS_WARNING);
            return;
        }

        self.missing_setup_banner = false;
        self.error_banner = None;
        self.is_translating = true;
        self.translated_text.clear();
        set_edit_text(self.translated_edit, "");
        self.badge_text = match self.active_engine {
            TranslateEngine::CloudStream => "云端流式翻译中…".to_string(),
            TranslateEngine::LocalGpu => "HY-MT 本地推理中…".to_string(),
        };
        self.badge_color = colors::ACCENT_FOCUS;

        let lines_for_inplace = if !read_from_edit && !self.ocr_lines.is_empty() {
            Some(self.ocr_lines.iter().map(|l| l.text.clone()).collect())
        } else {
            None
        };

        let provider_id = if self.active_engine == TranslateEngine::CloudStream {
            Some(self.settings.active_provider_id.clone())
        } else {
            None
        };

        (self.on_action)(ResultCardAction::RequestTranslate {
            text,
            from: self.from_lang.clone(),
            to: self.to_lang.clone(),
            engine: self.active_engine,
            provider_id,
            lines_for_inplace,
        });

        self.update_pulse_timer();
        self.layout_child_controls();
        self.invalidate();
    }

    fn update_pulse_timer(&self) {
        unsafe {
            if self.is_ocr_running || self.is_translating {
                let _ = SetTimer(Some(self.hwnd), TIMER_STREAM_PULSE, 120, None);
            } else {
                let _ = KillTimer(Some(self.hwnd), TIMER_STREAM_PULSE);
            }
        }
    }

    fn toggle_top_most(&mut self) {
        self.top_most = !self.top_most;
        let insert_after = if self.top_most {
            HWND_TOPMOST
        } else {
            HWND_NOTOPMOST
        };
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                Some(insert_after),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
        self.show_toast(
            if self.top_most {
                "窗口已置顶"
            } else {
                "已取消置顶"
            },
            colors::ACCENT_FOCUS,
        );
    }

    fn ensure_inplace_rendered(&mut self) {
        if self.translated_image.is_some() {
            return;
        }
        if self.ocr_lines.is_empty() {
            return;
        }
        let lines = self.translated_lines.clone().unwrap_or_else(|| {
            let split: Vec<String> = self
                .translated_text
                .lines()
                .map(|l| l.trim().to_string())
                .filter(|l| !l.is_empty())
                .collect();
            if split.len() == self.ocr_lines.len() {
                split
            } else if !self.translated_text.trim().is_empty() {
                vec![self.translated_text.trim().to_string()]
            } else {
                Vec::new()
            }
        });
        if !lines.is_empty() {
            if let Ok(img) =
                render_inplace_translation(&self.original_image, &self.ocr_lines, &lines)
            {
                self.translated_image = Some(img);
                self.translated_bitmap = None;
            }
        }
    }

    fn handle_click(&mut self, id: HitId) {
        if !matches!(id, HitId::LangPill | HitId::LangOption(_)) && self.lang_menu_open {
            self.lang_menu_open = false;
            self.layout_child_controls();
        }

        match id {
            HitId::LangPill => {
                self.lang_menu_open = !self.lang_menu_open;
                self.layout_child_controls();
                self.invalidate();
            }
            HitId::LangOption(idx) => {
                if let Some(&(from, to)) = QUICK_LANG_PAIRS.get(idx) {
                    self.from_lang = from.to_string();
                    self.to_lang = to.to_string();
                    self.lang_menu_open = false;
                    self.layout_child_controls();
                    self.trigger_translation(true);
                }
            }
            HitId::ViewTab(idx) => {
                let next = if idx == 0 {
                    CardViewTab::BilingualText
                } else {
                    self.ensure_inplace_rendered();
                    CardViewTab::InPlaceImage
                };
                if self.view_tab != next {
                    self.view_tab = next;
                    self.layout_child_controls();
                    self.invalidate();
                }
            }
            HitId::HeaderVlm => {
                self.is_ocr_running = true;
                self.error_banner = None;
                self.badge_text = "VLM 精修中…".to_string();
                self.badge_color = colors::ACCENT_SELECTION;
                self.update_pulse_timer();
                (self.on_action)(ResultCardAction::RequestVlmOcr {
                    image: self.original_image.clone(),
                });
                self.invalidate();
            }
            HitId::HeaderPin => {
                let anchor = self.current_window_rect();
                (self.on_action)(ResultCardAction::PinImage {
                    image: self.original_image.clone(),
                    translated_image: self.translated_image.clone(),
                    anchor_rect: anchor,
                });
                self.show_toast("已创建贴图窗口", colors::ACCENT_FOCUS);
            }
            HitId::HeaderTopMost => {
                self.toggle_top_most();
            }
            HitId::HeaderClose => unsafe {
                let _ = PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            },
            HitId::RetranslateBtn => {
                self.trigger_translation(true);
            }
            HitId::BannerDownloadLocal => {
                if is_local_translator_installed() {
                    self.active_engine = TranslateEngine::LocalGpu;
                    self.missing_setup_banner = false;
                    self.error_banner = None;
                    self.trigger_translation(true);
                } else {
                    (self.on_action)(ResultCardAction::OpenSettings {
                        initial_tab: SettingsTab::Models,
                        auto_download_local_bundle: true,
                    });
                }
            }
            HitId::BannerConfigKey => {
                (self.on_action)(ResultCardAction::OpenSettings {
                    initial_tab: SettingsTab::Translation,
                    auto_download_local_bundle: false,
                });
            }
            HitId::PeekOriginalToggle => {
                self.peek_original_toggle = !self.peek_original_toggle;
                self.invalidate();
            }
            HitId::InPlaceCanvas => {}
            HitId::FooterPrimary => match (self.view_tab, self.mode) {
                (CardViewTab::InPlaceImage, _) => {
                    let img = self
                        .translated_image
                        .clone()
                        .unwrap_or_else(|| self.original_image.clone());
                    copy_image_to_clipboard_async_with_format(img, self.settings.image_format);
                    self.show_toast("已复制译图", colors::STATUS_SUCCESS);
                }
                (CardViewTab::BilingualText, ResultCardMode::Ocr) => {
                    let text = get_edit_text(self.source_edit);
                    if copy_text_to_clipboard(&text).is_ok() {
                        self.show_toast("已复制文本", colors::STATUS_SUCCESS);
                    }
                }
                (CardViewTab::BilingualText, ResultCardMode::Translate) => {
                    let text = get_edit_text(self.translated_edit);
                    if copy_text_to_clipboard(&text).is_ok() {
                        self.show_toast("已复制译文", colors::STATUS_SUCCESS);
                    }
                }
            },
            HitId::FooterSecondary => match (self.view_tab, self.mode) {
                (CardViewTab::InPlaceImage, _) => {
                    let img = self
                        .translated_image
                        .clone()
                        .unwrap_or_else(|| self.original_image.clone());
                    match quick_save_image(&img, &self.settings) {
                        Ok(_) => self.show_toast("译图已保存", colors::STATUS_SUCCESS),
                        Err(e) => self.show_toast(format!("保存失败: {e}"), colors::STATUS_DANGER),
                    }
                }
                (CardViewTab::BilingualText, ResultCardMode::Ocr) => {
                    self.mode = ResultCardMode::Translate;
                    self.source_text = get_edit_text(self.source_edit);
                    self.missing_setup_banner = needs_translation_setup(&self.settings);
                    self.layout_child_controls();
                    if !self.missing_setup_banner {
                        self.trigger_translation(true);
                    }
                    self.invalidate();
                }
                (CardViewTab::BilingualText, ResultCardMode::Translate) => {
                    let text = get_edit_text(self.source_edit);
                    if copy_text_to_clipboard(&text).is_ok() {
                        self.show_toast("已复制原文", colors::STATUS_SUCCESS);
                    }
                }
            },
            HitId::FooterThird => match (self.view_tab, self.mode) {
                (CardViewTab::InPlaceImage, _) => {
                    if let Some(ref translated) = self.translated_image {
                        if self.from_pin {
                            (self.on_action)(ResultCardAction::PushInPlaceToPin {
                                translated_image: translated.clone(),
                            });
                            self.show_toast("已同步译图到贴图窗口", colors::ACCENT_FOCUS);
                        } else {
                            let anchor = self.current_window_rect();
                            (self.on_action)(ResultCardAction::PinImage {
                                image: self.original_image.clone(),
                                translated_image: Some(translated.clone()),
                                anchor_rect: anchor,
                            });
                            self.show_toast("已贴图原位译图", colors::ACCENT_FOCUS);
                        }
                    }
                }
                (CardViewTab::BilingualText, ResultCardMode::Ocr) => {
                    self.handle_click(HitId::HeaderVlm);
                }
                (CardViewTab::BilingualText, ResultCardMode::Translate) => {
                    if !self.ocr_lines.is_empty() {
                        self.ensure_inplace_rendered();
                        self.view_tab = CardViewTab::InPlaceImage;
                        self.layout_child_controls();
                        self.invalidate();
                    } else {
                        self.show_toast("当前无行框坐标，请先 OCR", colors::STATUS_WARNING);
                    }
                }
            },
            HitId::FooterFourth => match (self.view_tab, self.mode) {
                (CardViewTab::InPlaceImage, _) => {
                    self.view_tab = CardViewTab::BilingualText;
                    self.layout_child_controls();
                    self.invalidate();
                }
                (CardViewTab::BilingualText, ResultCardMode::Ocr) => {
                    self.handle_click(HitId::HeaderPin);
                }
                (CardViewTab::BilingualText, ResultCardMode::Translate) => {
                    self.handle_click(HitId::HeaderVlm);
                }
            },
            HitId::FooterFifth => {
                if self.view_tab == CardViewTab::BilingualText
                    && self.mode == ResultCardMode::Translate
                {
                    self.active_engine = match self.active_engine {
                        TranslateEngine::CloudStream => TranslateEngine::LocalGpu,
                        TranslateEngine::LocalGpu => TranslateEngine::CloudStream,
                    };
                    self.trigger_translation(true);
                }
            }
        }
    }

    fn current_window_rect(&self) -> ScreenRect {
        let mut rc = RECT::default();
        unsafe {
            let _ = GetWindowRect(self.hwnd, &mut rc);
        }
        ScreenRect {
            left: rc.left,
            top: rc.top,
            right: rc.right,
            bottom: rc.bottom,
        }
    }

    fn paint_to_hdc(&mut self, target_hdc: HDC) {
        let (w_dip, h_dip) = self.client_dip();
        if self.ensure_surface().is_err() {
            return;
        }
        let dc_rt = match self.surface.as_ref() {
            Some(surface) => {
                if surface.bind().is_err() {
                    return;
                }
                surface.dc_target()
            }
            None => return,
        };
        let rt_ref: &ID2D1RenderTarget = &dc_rt;

        // Lazily upload bitmaps when in In-Place Image view.
        if self.view_tab == CardViewTab::InPlaceImage {
            if self.original_bitmap.is_none() {
                self.original_bitmap = self
                    .gfx
                    .create_bitmap_from_captured(rt_ref, &self.original_image)
                    .ok();
            }
            if self.translated_bitmap.is_none() {
                if let Some(ref translated) = self.translated_image {
                    self.translated_bitmap = self
                        .gfx
                        .create_bitmap_from_captured(rt_ref, translated)
                        .ok();
                }
            }
        }

        self.hit_regions.clear();

        unsafe {
            rt_ref.BeginDraw();
        }

        self.gfx.draw_acrylic_backdrop(rt_ref, w_dip, h_dip);
        self.paint_header(rt_ref, w_dip);

        match self.view_tab {
            CardViewTab::BilingualText => self.paint_bilingual_body(rt_ref, w_dip, h_dip),
            CardViewTab::InPlaceImage => self.paint_inplace_body(rt_ref, w_dip, h_dip),
        }

        self.paint_footer(rt_ref, w_dip, h_dip);

        // Draw language pair dropdown popover above everything when open.
        if self.lang_menu_open && self.mode == ResultCardMode::Translate {
            self.paint_lang_popover(rt_ref);
        }

        if let Some(ref toast) = self.toast_text {
            self.gfx.draw_toast_pill(
                rt_ref,
                w_dip,
                h_dip,
                toast,
                self.toast_color,
                &self.typo.button,
            );
        }

        let end_res = unsafe { rt_ref.EndDraw(None, None) };
        match end_res {
            Ok(()) => {
                if let Some(ref surface) = self.surface {
                    surface.present(target_hdc);
                }
            }
            Err(err) if err.code() == D2DERR_RECREATE_TARGET => {
                self.surface = None;
                self.original_bitmap = None;
                self.translated_bitmap = None;
            }
            Err(_) => {}
        }
    }

    fn paint_header(&mut self, rt: &ID2D1RenderTarget, w_dip: f32) {
        // Bottom hairline under header
        if let Ok(line_brush) = self.gfx.brush(rt, color_f(colors::BORDER_SPECULAR)) {
            let b: ID2D1Brush = line_brush.into();
            unsafe {
                rt.DrawLine(vec2(0.0, HEADER_H), vec2(w_dip, HEADER_H), &b, 1.0, None);
            }
        }

        let mut x = OUTER_PAD;
        let cy = HEADER_H * 0.5;

        // 1. Mode pill
        let mode_label = match self.mode {
            ResultCardMode::Ocr => "OCR 识别",
            ResultCardMode::Translate => "流式翻译",
        };
        let mode_w = 72.0;
        let mode_rect = rect_f(x, cy - 12.0, mode_w, 24.0);
        self.gfx.draw_surface_card(
            rt,
            mode_rect,
            DARK_FROSTED_GLASS.metrics.badge_radius,
            color_f_alpha(colors::ACCENT_FOCUS, 0.14),
            color_f_alpha(colors::ACCENT_FOCUS, 0.42),
        );
        self.gfx.draw_text(
            rt,
            mode_label,
            &self.typo.button,
            mode_rect,
            color_f(colors::ACCENT_FOCUS),
        );
        x += mode_w + 8.0;

        // 2. Clickable language pair pill in Translate mode
        if self.mode == ResultCardMode::Translate {
            let pair_label = format!("{} ▾", format_lang_pair(&self.from_lang, &self.to_lang));
            let pair_w = 96.0;
            let pair_rect = rect_f(x, cy - 12.0, pair_w, 24.0);
            self.gfx.draw_pill_button(
                rt,
                pair_rect,
                &pair_label,
                None,
                PillButtonStyle::Subtle,
                self.hovered == Some(HitId::LangPill),
                self.pressed == Some(HitId::LangPill),
                self.lang_menu_open,
                &self.typo.badge_center,
            );
            self.hit_regions.push(HitRegion {
                id: HitId::LangPill,
                rect: pair_rect,
            });
            x += pair_w + 8.0;
        }

        // Right-aligned icon buttons (Close, TopMost, Pin, VLM)
        let btn_s = 26.0;
        let btn_gap = 4.0;
        let mut right_x = w_dip - OUTER_PAD;

        let icon_buttons = [
            (HitId::HeaderClose, IconKind::Close, false),
            (HitId::HeaderTopMost, IconKind::StayOnTop, self.top_most),
            (HitId::HeaderPin, IconKind::Pin, false),
            (HitId::HeaderVlm, IconKind::Sparkles, false),
        ];

        for (id, icon, active) in icon_buttons {
            right_x -= btn_s;
            let r = rect_f(right_x, cy - btn_s * 0.5, btn_s, btn_s);
            let style = if id == HitId::HeaderClose && self.hovered == Some(id) {
                PillButtonStyle::Danger
            } else {
                PillButtonStyle::Ghost
            };
            self.gfx.draw_pill_button(
                rt,
                r,
                "",
                Some(icon),
                style,
                self.hovered == Some(id),
                self.pressed == Some(id),
                active,
                &self.typo.button,
            );
            self.hit_regions.push(HitRegion { id, rect: r });
            right_x -= btn_gap;
        }

        // Segmented switch (`双语文本` | `原位译图`) in Translate mode when OCR boxes exist
        if self.mode == ResultCardMode::Translate
            && !self.ocr_lines.is_empty()
            && right_x - x > 220.0
        {
            let seg_w = 132.0;
            right_x -= seg_w + 6.0;
            let seg_rect = rect_f(right_x, cy - 12.0, seg_w, 24.0);
            let active_idx = match self.view_tab {
                CardViewTab::BilingualText => 0,
                CardViewTab::InPlaceImage => 1,
            };
            let hovered_idx = match self.hovered {
                Some(HitId::ViewTab(i)) => Some(i),
                _ => None,
            };
            let seg_rects = self.gfx.draw_segmented_control(
                rt,
                seg_rect,
                &["双语文本", "原位译图"],
                active_idx,
                hovered_idx,
                &self.typo.badge_center,
            );
            for (i, sr) in seg_rects.into_iter().enumerate() {
                self.hit_regions.push(HitRegion {
                    id: HitId::ViewTab(i),
                    rect: sr,
                });
            }
            right_x -= 6.0;
        }

        // Live engine + latency micro-badge in remaining middle slot
        let avail_badge_w = right_x - x - 6.0;
        if avail_badge_w >= 68.0 {
            let badge_w = avail_badge_w.min(185.0);
            let badge_rect = rect_f(x, cy - 11.0, badge_w, 22.0);
            let dot_alpha = if self.is_ocr_running || self.is_translating {
                let phase = ((self.pulse_tick % 12) as f32) / 12.0;
                0.35 + 0.65 * (0.5 + 0.5 * (phase * std::f32::consts::TAU).sin())
            } else {
                1.0
            };
            self.gfx.draw_status_badge(
                rt,
                badge_rect,
                &self.badge_text,
                self.badge_color,
                dot_alpha,
                &self.typo.badge,
            );
        }
    }

    fn paint_bilingual_body(&mut self, rt: &ID2D1RenderTarget, w_dip: f32, h_dip: f32) {
        let content_top = HEADER_H + 8.0;
        let content_bottom = (h_dip - FOOTER_H - 8.0).max(content_top + 60.0);
        let content_h = content_bottom - content_top;
        let card_x = OUTER_PAD;
        let card_w = (w_dip - OUTER_PAD * 2.0).max(80.0);

        match self.mode {
            ResultCardMode::Ocr => {
                let mut y = content_top;
                if let Some(ref err) = self.error_banner {
                    let br = rect_f(card_x, y, card_w, 42.0);
                    self.gfx.draw_surface_card(
                        rt,
                        br,
                        DARK_FROSTED_GLASS.metrics.button_radius,
                        color_f_alpha(colors::STATUS_DANGER, 0.14),
                        color_f_alpha(colors::STATUS_DANGER, 0.45),
                    );
                    self.gfx.draw_text(
                        rt,
                        err,
                        &self.typo.caption,
                        rect_f(br.left + 10.0, br.top, card_w - 20.0, 42.0),
                        color_f(colors::STATUS_DANGER),
                    );
                    y += 50.0;
                }

                let card = D2D_RECT_F {
                    left: card_x,
                    top: y,
                    right: card_x + card_w,
                    bottom: content_bottom,
                };
                self.gfx.draw_surface_card(
                    rt,
                    card,
                    10.0,
                    color_f(EDIT_SURFACE_COLOR),
                    color_f(colors::BORDER_SPECULAR),
                );
                let label = format!("识别原文 · {} 行", self.ocr_lines.len());
                self.gfx.draw_text(
                    rt,
                    &label,
                    &self.typo.caption,
                    rect_f(card.left + 12.0, card.top + 4.0, card_w - 24.0, 18.0),
                    color_f(colors::TEXT_MUTED),
                );
            }
            ResultCardMode::Translate => {
                let banner_h = self.banner_height();
                let banner_gap = if banner_h > 0.0 { 8.0 } else { 0.0 };
                let avail_h = (content_h - banner_h - banner_gap - 12.0).max(110.0);
                let src_card_h = (avail_h * 0.34).clamp(76.0, 148.0);

                // Source card
                let src_card = rect_f(card_x, content_top, card_w, src_card_h);
                self.gfx.draw_surface_card(
                    rt,
                    src_card,
                    10.0,
                    color_f(EDIT_SURFACE_COLOR),
                    color_f(colors::BORDER_SPECULAR),
                );
                self.gfx.draw_text(
                    rt,
                    "原文（可直接编辑）",
                    &self.typo.caption,
                    rect_f(src_card.left + 12.0, src_card.top + 4.0, 180.0, 18.0),
                    color_f(colors::TEXT_MUTED),
                );

                // Inline "重新翻译" button in source card header
                let retry_w = 82.0;
                let retry_rect = rect_f(
                    src_card.right - retry_w - 8.0,
                    src_card.top + 3.0,
                    retry_w,
                    20.0,
                );
                self.gfx.draw_pill_button(
                    rt,
                    retry_rect,
                    "重新翻译",
                    Some(IconKind::Retry),
                    PillButtonStyle::Ghost,
                    self.hovered == Some(HitId::RetranslateBtn),
                    self.pressed == Some(HitId::RetranslateBtn),
                    false,
                    &self.typo.badge_center,
                );
                self.hit_regions.push(HitRegion {
                    id: HitId::RetranslateBtn,
                    rect: retry_rect,
                });

                // Optional inline error or setup banner
                let mut dst_top = content_top + src_card_h + 12.0;
                let local_ready = is_local_translator_installed();
                if let Some(ref err) = self.error_banner {
                    let bh = self.banner_height();
                    let br = rect_f(card_x, dst_top, card_w, bh);
                    self.gfx.draw_surface_card(
                        rt,
                        br,
                        10.0,
                        color_f_alpha(colors::STATUS_DANGER, 0.12),
                        color_f_alpha(colors::STATUS_DANGER, 0.45),
                    );
                    self.gfx.draw_text(
                        rt,
                        err,
                        &self.typo.caption,
                        rect_f(br.left + 12.0, br.top + 6.0, card_w - 24.0, 36.0),
                        color_f(colors::STATUS_DANGER),
                    );
                    let action_y = br.top + 46.0;
                    let local_label = if local_ready {
                        "立即改用本地 RTX 4060 离线翻译"
                    } else {
                        "一键下载本地离线模型"
                    };
                    let local_w = if local_ready { 226.0 } else { 176.0 };
                    let cfg_w = 124.0;
                    let local_rect = rect_f(br.left + 12.0, action_y, local_w, 24.0);
                    let cfg_rect = rect_f(br.left + 12.0 + local_w + 8.0, action_y, cfg_w, 24.0);

                    self.gfx.draw_pill_button(
                        rt,
                        local_rect,
                        local_label,
                        Some(if local_ready {
                            IconKind::Swap
                        } else {
                            IconKind::Download
                        }),
                        PillButtonStyle::Accent,
                        self.hovered == Some(HitId::BannerDownloadLocal),
                        self.pressed == Some(HitId::BannerDownloadLocal),
                        false,
                        &self.typo.badge_center,
                    );
                    self.gfx.draw_pill_button(
                        rt,
                        cfg_rect,
                        "检查 API 配置",
                        Some(IconKind::Settings),
                        PillButtonStyle::Subtle,
                        self.hovered == Some(HitId::BannerConfigKey),
                        self.pressed == Some(HitId::BannerConfigKey),
                        false,
                        &self.typo.badge_center,
                    );
                    self.hit_regions.push(HitRegion {
                        id: HitId::BannerDownloadLocal,
                        rect: local_rect,
                    });
                    self.hit_regions.push(HitRegion {
                        id: HitId::BannerConfigKey,
                        rect: cfg_rect,
                    });
                    dst_top += bh + 8.0;
                } else if self.missing_setup_banner {
                    let bh = self.banner_height();
                    let br = rect_f(card_x, dst_top, card_w, bh);
                    self.gfx.draw_surface_card(
                        rt,
                        br,
                        10.0,
                        color_f_alpha(colors::STATUS_WARNING, 0.10),
                        color_f_alpha(colors::STATUS_WARNING, 0.42),
                    );
                    let banner_title = if local_ready {
                        "未配置云端 API Key — 可直接启用已下载的本地离线模型或填写云端 Key"
                    } else {
                        "未配置翻译 API Key — 可一键下载本地离线模型或填写云端 Key"
                    };
                    self.gfx.draw_text(
                        rt,
                        banner_title,
                        &self.typo.caption,
                        rect_f(br.left + 12.0, br.top + 6.0, card_w - 24.0, 18.0),
                        color_f(colors::STATUS_WARNING),
                    );
                    let dl_label = if local_ready {
                        "立即使用本地 RTX 4060 离线翻译"
                    } else {
                        "一键下载本地 RTX 4060 离线模型"
                    };
                    let dl_w = 228.0;
                    let key_w = 152.0;
                    let dl_rect = rect_f(br.left + 12.0, br.top + 30.0, dl_w, 24.0);
                    let key_rect = rect_f(br.left + 12.0 + dl_w + 8.0, br.top + 30.0, key_w, 24.0);

                    self.gfx.draw_pill_button(
                        rt,
                        dl_rect,
                        dl_label,
                        Some(if local_ready {
                            IconKind::Swap
                        } else {
                            IconKind::Download
                        }),
                        PillButtonStyle::Accent,
                        self.hovered == Some(HitId::BannerDownloadLocal),
                        self.pressed == Some(HitId::BannerDownloadLocal),
                        false,
                        &self.typo.badge_center,
                    );
                    self.gfx.draw_pill_button(
                        rt,
                        key_rect,
                        "填写云端 API Key",
                        Some(IconKind::Settings),
                        PillButtonStyle::Subtle,
                        self.hovered == Some(HitId::BannerConfigKey),
                        self.pressed == Some(HitId::BannerConfigKey),
                        false,
                        &self.typo.badge_center,
                    );
                    self.hit_regions.push(HitRegion {
                        id: HitId::BannerDownloadLocal,
                        rect: dl_rect,
                    });
                    self.hit_regions.push(HitRegion {
                        id: HitId::BannerConfigKey,
                        rect: key_rect,
                    });
                    dst_top += bh + 8.0;
                } else {
                    // Crisp horizontal specular divider
                    if let Ok(div) = self.gfx.brush(rt, color_f(colors::BORDER_SPECULAR)) {
                        let b: ID2D1Brush = div.into();
                        let dy = content_top + src_card_h + 6.0;
                        unsafe {
                            rt.DrawLine(
                                vec2(card_x + 8.0, dy),
                                vec2(card_x + card_w - 8.0, dy),
                                &b,
                                1.0,
                                None,
                            );
                        }
                    }
                }

                // Streaming translated card
                let dst_card = D2D_RECT_F {
                    left: card_x,
                    top: dst_top,
                    right: card_x + card_w,
                    bottom: content_bottom,
                };
                let dst_border = if self.is_translating {
                    color_f_alpha(colors::ACCENT_FOCUS, 0.55)
                } else {
                    color_f(colors::BORDER_SPECULAR)
                };
                self.gfx.draw_surface_card(
                    rt,
                    dst_card,
                    10.0,
                    color_f(EDIT_SUBTLE_SURFACE_COLOR),
                    dst_border,
                );

                let engine_tag = match self.active_engine {
                    TranslateEngine::CloudStream => self
                        .settings
                        .active_provider()
                        .map(|p| friendly_provider_name(&p.id))
                        .unwrap_or("云端 API"),
                    TranslateEngine::LocalGpu => "HY-MT 本地 GPU",
                };
                let dst_label = if self.is_translating {
                    format!("译文 · {engine_tag} · 流式输出中…")
                } else {
                    format!("译文 · {engine_tag}")
                };
                self.gfx.draw_text(
                    rt,
                    &dst_label,
                    &self.typo.caption,
                    rect_f(
                        dst_card.left + 12.0,
                        dst_card.top + 4.0,
                        card_w - 24.0,
                        18.0,
                    ),
                    if self.is_translating {
                        color_f(colors::ACCENT_FOCUS)
                    } else {
                        color_f(colors::TEXT_MUTED)
                    },
                );
            }
        }
    }

    fn paint_inplace_body(&mut self, rt: &ID2D1RenderTarget, w_dip: f32, h_dip: f32) {
        let top = HEADER_H + 10.0;
        let bottom = (h_dip - FOOTER_H - 10.0).max(top + 80.0);
        let frame = D2D_RECT_F {
            left: OUTER_PAD,
            top,
            right: w_dip - OUTER_PAD,
            bottom,
        };
        self.gfx.draw_surface_card(
            rt,
            frame,
            10.0,
            color_f_alpha(ColorToken::rgb(0x0B, 0x0D, 0x11), 0.92),
            color_f(colors::BORDER_SPECULAR),
        );
        self.hit_regions.push(HitRegion {
            id: HitId::InPlaceCanvas,
            rect: frame,
        });

        let peeking = self.peek_original_hold || self.peek_original_toggle;
        let bmp = if peeking {
            self.original_bitmap.as_ref()
        } else {
            self.translated_bitmap
                .as_ref()
                .or(self.original_bitmap.as_ref())
        };

        if let Some(bitmap) = bmp {
            let pad = 10.0;
            let avail_w = (frame.right - frame.left - pad * 2.0).max(16.0);
            let avail_h = (frame.bottom - frame.top - pad * 2.0).max(16.0);
            let iw = self.original_image.width.max(1) as f32;
            let ih = self.original_image.height.max(1) as f32;
            let scale = (avail_w / iw).min(avail_h / ih).min(1.0);
            let draw_w = iw * scale;
            let draw_h = ih * scale;
            let dx = frame.left + (frame.right - frame.left - draw_w) * 0.5;
            let dy = frame.top + (frame.bottom - frame.top - draw_h) * 0.5;
            let dst = rect_f(dx, dy, draw_w, draw_h);
            unsafe {
                rt.DrawBitmap(
                    bitmap,
                    Some(&dst),
                    1.0,
                    D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                    None,
                );
            }
        } else {
            self.gfx.draw_text(
                rt,
                "正在合成原位译图…",
                &self.typo.body_center,
                frame,
                color_f(colors::TEXT_SECONDARY),
            );
        }

        // Top-right floating "按住/点击对比原图" pill inside canvas
        let peek_w = 108.0;
        let peek_rect = rect_f(frame.right - peek_w - 10.0, frame.top + 10.0, peek_w, 24.0);
        self.gfx.draw_pill_button(
            rt,
            peek_rect,
            if peeking {
                "原图对比中"
            } else {
                "对比原图"
            },
            Some(IconKind::Eye),
            PillButtonStyle::Subtle,
            self.hovered == Some(HitId::PeekOriginalToggle),
            self.pressed == Some(HitId::PeekOriginalToggle),
            peeking,
            &self.typo.badge_center,
        );
        self.hit_regions.push(HitRegion {
            id: HitId::PeekOriginalToggle,
            rect: peek_rect,
        });
    }

    fn paint_footer(&mut self, rt: &ID2D1RenderTarget, w_dip: f32, h_dip: f32) {
        let top = h_dip - FOOTER_H;
        if let Ok(line_brush) = self.gfx.brush(rt, color_f(colors::BORDER_SPECULAR)) {
            let b: ID2D1Brush = line_brush.into();
            unsafe {
                rt.DrawLine(vec2(0.0, top), vec2(w_dip, top), &b, 1.0, None);
            }
        }

        let by = top + (FOOTER_H - 28.0) * 0.5;
        let gap = 7.0;
        let mut x = OUTER_PAD;

        let buttons: Vec<(HitId, &str, IconKind, PillButtonStyle, f32)> =
            match (self.view_tab, self.mode) {
                (CardViewTab::InPlaceImage, _) => vec![
                    (
                        HitId::FooterPrimary,
                        "复制译图",
                        IconKind::Copy,
                        PillButtonStyle::Accent,
                        88.0,
                    ),
                    (
                        HitId::FooterSecondary,
                        "保存译图",
                        IconKind::Save,
                        PillButtonStyle::Subtle,
                        86.0,
                    ),
                    (
                        HitId::FooterThird,
                        if self.from_pin {
                            "同步到贴图"
                        } else {
                            "贴图 Pin 译图"
                        },
                        IconKind::Pin,
                        PillButtonStyle::AccentTinted,
                        108.0,
                    ),
                    (
                        HitId::FooterFourth,
                        "返回双语",
                        IconKind::Translate,
                        PillButtonStyle::Ghost,
                        84.0,
                    ),
                ],
                (CardViewTab::BilingualText, ResultCardMode::Ocr) => vec![
                    (
                        HitId::FooterPrimary,
                        "复制文本",
                        IconKind::Copy,
                        PillButtonStyle::Accent,
                        88.0,
                    ),
                    (
                        HitId::FooterSecondary,
                        "转为翻译",
                        IconKind::Translate,
                        PillButtonStyle::AccentTinted,
                        88.0,
                    ),
                    (
                        HitId::FooterThird,
                        "AI 精修",
                        IconKind::Sparkles,
                        PillButtonStyle::Subtle,
                        82.0,
                    ),
                    (
                        HitId::FooterFourth,
                        "贴图 Pin",
                        IconKind::Pin,
                        PillButtonStyle::Subtle,
                        82.0,
                    ),
                ],
                (CardViewTab::BilingualText, ResultCardMode::Translate) => {
                    let switch_label = match self.active_engine {
                        TranslateEngine::CloudStream => "切本地离线",
                        TranslateEngine::LocalGpu => "切云端流式",
                    };
                    vec![
                        (
                            HitId::FooterPrimary,
                            "复制译文",
                            IconKind::Copy,
                            PillButtonStyle::Accent,
                            86.0,
                        ),
                        (
                            HitId::FooterSecondary,
                            "复制原文",
                            IconKind::Copy,
                            PillButtonStyle::Subtle,
                            84.0,
                        ),
                        (
                            HitId::FooterThird,
                            "原位译图",
                            IconKind::ImageOverlay,
                            PillButtonStyle::Subtle,
                            84.0,
                        ),
                        (
                            HitId::FooterFourth,
                            "AI 精修",
                            IconKind::Sparkles,
                            PillButtonStyle::Subtle,
                            78.0,
                        ),
                        (
                            HitId::FooterFifth,
                            switch_label,
                            IconKind::Swap,
                            PillButtonStyle::Ghost,
                            94.0,
                        ),
                    ]
                }
            };

        for (id, label, icon, style, bw) in buttons {
            if x + bw > w_dip - OUTER_PAD + 4.0 {
                break;
            }
            let r = rect_f(x, by, bw, 28.0);
            self.gfx.draw_pill_button(
                rt,
                r,
                label,
                Some(icon),
                style,
                self.hovered == Some(id),
                self.pressed == Some(id),
                false,
                &self.typo.button,
            );
            self.hit_regions.push(HitRegion { id, rect: r });
            x += bw + gap;
        }
    }

    fn paint_lang_popover(&mut self, rt: &ID2D1RenderTarget) {
        let px = OUTER_PAD + 80.0;
        let py = HEADER_H + 4.0;
        let pw = 136.0;
        let item_h = 28.0;
        let ph = (QUICK_LANG_PAIRS.len() as f32) * item_h + 10.0;
        let menu_rect = rect_f(px, py, pw, ph);

        self.gfx.draw_surface_card(
            rt,
            menu_rect,
            10.0,
            color_f_alpha(ColorToken::rgb(0x16, 0x19, 0x20), 0.98),
            color_f_alpha(colors::ACCENT_FOCUS, 0.36),
        );

        for (i, &(from, to)) in QUICK_LANG_PAIRS.iter().enumerate() {
            let r = rect_f(
                px + 5.0,
                py + 5.0 + (i as f32) * item_h,
                pw - 10.0,
                item_h - 2.0,
            );
            let active =
                self.from_lang.eq_ignore_ascii_case(from) && self.to_lang.eq_ignore_ascii_case(to);
            let label = format_lang_pair(from, to);
            self.gfx.draw_pill_button(
                rt,
                r,
                &label,
                if active { Some(IconKind::Check) } else { None },
                PillButtonStyle::Ghost,
                self.hovered == Some(HitId::LangOption(i)),
                self.pressed == Some(HitId::LangOption(i)),
                active,
                &self.typo.button_left,
            );
            self.hit_regions.push(HitRegion {
                id: HitId::LangOption(i),
                rect: r,
            });
        }
    }

    fn hit_test(&self, x_dip: f32, y_dip: f32) -> Option<HitId> {
        // Iterate in reverse so floating popovers take precedence over background controls.
        for hr in self.hit_regions.iter().rev() {
            if point_in_rect(x_dip, y_dip, hr.rect) {
                return Some(hr.id);
            }
        }
        None
    }
}

fn friendly_engine_name(engine: &str) -> &str {
    match engine {
        "ppocr-v5-mobile" => "PP-OCRv5",
        "ppocr-v5-server" => "PP-OCRv5 GPU",
        "winrt-ocr" => "WinRT",
        "cloud-vlm" => "VLM 精修",
        other => other,
    }
}

fn friendly_provider_name(provider: &str) -> &str {
    match provider {
        "qwen-mt" => "Qwen-MT",
        "deepseek" => "DeepSeek",
        "gemini" => "Gemini",
        "deepl" => "DeepL",
        "tencent-tmt" => "腾讯翻译君",
        "custom-openai" => "OpenAI",
        "local-gpu" | "hy-mt1.5-1.8b-q4" => "HY-MT 本地",
        other => other,
    }
}

unsafe extern "system" fn result_card_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // Handle WM_NCCALCSIZE before GWLP_USERDATA is initialized so CreateWindowExW strips
    // the standard Win32 non-client border on the very first frame (zero white outer rim).
    if msg == WM_NCCALCSIZE {
        if wparam.0 != 0 {
            return LRESULT(0);
        }
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    if msg == WM_NCACTIVATE {
        // Prevent DefWindowProcW from painting a thick legacy white WS_THICKFRAME
        // border when the borderless Acrylic card loses or regains focus.
        let _ = InvalidateRect(Some(hwnd), None, false);
        return LRESULT(1);
    }
    if msg == WM_NCPAINT {
        return LRESULT(0);
    }

    if msg == WM_CREATE {
        let cs = &*(lparam.0 as *const CREATESTRUCTW);
        let state_ptr = cs.lpCreateParams as *mut ResultCardState;
        if !state_ptr.is_null() {
            (*state_ptr).hwnd = hwnd;
            (*state_ptr).dpi = dpi_for_window(hwnd);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);

            let _ = enable_acrylic_dark_glass(hwnd);
            let _ = SetWindowPos(
                hwnd,
                None,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );

            let state = &mut *state_ptr;
            state.edit_font = OwnedGdiFont::create(13.0, state.dpi, false, false);
            if let Ok(src) = create_dark_edit_control(
                hwnd,
                state.edit_font.handle(),
                state.dpi,
                DarkEditOptions {
                    control_id: EDIT_ID_SOURCE,
                    multiline: true,
                    read_only: false,
                    password: false,
                    vscroll: true,
                    cue_banner: None,
                },
            ) {
                state.source_edit = src;
            }
            if let Ok(dst) = create_dark_edit_control(
                hwnd,
                state.edit_font.handle(),
                state.dpi,
                DarkEditOptions {
                    control_id: EDIT_ID_TRANSLATED,
                    multiline: true,
                    read_only: true,
                    password: false,
                    vscroll: true,
                    cue_banner: None,
                },
            ) {
                state.translated_edit = dst;
            }
            state.layout_child_controls();
        }
        return LRESULT(0);
    }

    let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut ResultCardState;
    if state_ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let state = &mut *state_ptr;

    match msg {
        WM_NCHITTEST => {
            let mut pt = POINT {
                x: (lparam.0 & 0xFFFF) as i16 as i32,
                y: ((lparam.0 >> 16) & 0xFFFF) as i16 as i32,
            };
            let _ = ScreenToClient(hwnd, &mut pt);
            let x_dip = to_dip(pt.x, state.dpi);
            let y_dip = to_dip(pt.y, state.dpi);
            let (w_dip, h_dip) = state.client_dip();

            let on_left = x_dip < RESIZE_BORDER_DIP;
            let on_right = x_dip > w_dip - RESIZE_BORDER_DIP;
            let on_top = y_dip < RESIZE_BORDER_DIP;
            let on_bottom = y_dip > h_dip - RESIZE_BORDER_DIP;

            if on_top && on_left {
                return LRESULT(HTTOPLEFT as isize);
            }
            if on_top && on_right {
                return LRESULT(HTTOPRIGHT as isize);
            }
            if on_bottom && on_left {
                return LRESULT(HTBOTTOMLEFT as isize);
            }
            if on_bottom && on_right {
                return LRESULT(HTBOTTOMRIGHT as isize);
            }
            if on_left {
                return LRESULT(HTLEFT as isize);
            }
            if on_right {
                return LRESULT(HTRIGHT as isize);
            }
            if on_top {
                return LRESULT(HTTOP as isize);
            }
            if on_bottom {
                return LRESULT(HTBOTTOM as isize);
            }

            if y_dip < HEADER_H && state.hit_test(x_dip, y_dip).is_none() {
                return LRESULT(HTCAPTION as isize);
            }
            LRESULT(HTCLIENT as isize)
        }
        WM_GETMINMAXINFO => {
            let mmi = &mut *(lparam.0 as *mut MINMAXINFO);
            mmi.ptMinTrackSize.x = scale_i32(380.0, state.dpi);
            mmi.ptMinTrackSize.y = scale_i32(280.0, state.dpi);
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_CTLCOLOREDIT | WM_CTLCOLORSTATIC => {
            let hdc = HDC(wparam.0 as *mut c_void);
            let ctrl = HWND(lparam.0 as *mut c_void);
            if ctrl == state.translated_edit {
                handle_ctlcolor_dark_edit(
                    hdc,
                    EDIT_SUBTLE_SURFACE_COLOR,
                    colors::TEXT_PRIMARY,
                    state.edit_subtle_brush.handle(),
                )
            } else {
                handle_ctlcolor_dark_edit(
                    hdc,
                    EDIT_SURFACE_COLOR,
                    colors::TEXT_PRIMARY,
                    state.edit_bg_brush.handle(),
                )
            }
        }
        WM_SIZE => {
            let (pw, ph) = client_size(hwnd);
            if let Some(ref mut surface) = state.surface {
                let _ = surface.ensure_size(pw, ph, state.dpi);
            }
            state.layout_child_controls();
            state.invalidate();
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let new_dpi = (wparam.0 & 0xFFFF) as u32;
            if new_dpi >= 96 {
                state.dpi = new_dpi;
                state.rebuild_dpi_resources();
            }
            let suggested = &*(lparam.0 as *const RECT);
            let _ = SetWindowPos(
                hwnd,
                None,
                suggested.left,
                suggested.top,
                suggested.right - suggested.left,
                suggested.bottom - suggested.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            state.layout_child_controls();
            state.invalidate();
            LRESULT(0)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            if !hdc.is_invalid() {
                state.paint_to_hdc(hdc);
            }
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_PRINTCLIENT => {
            let target_hdc = HDC(wparam.0 as *mut c_void);
            if !target_hdc.is_invalid() {
                state.paint_to_hdc(target_hdc);
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            if !state.tracking_mouse {
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                let _ = TrackMouseEvent(&mut tme);
                state.tracking_mouse = true;
            }
            let x_dip = to_dip((lparam.0 & 0xFFFF) as i16 as i32, state.dpi);
            let y_dip = to_dip(((lparam.0 >> 16) & 0xFFFF) as i16 as i32, state.dpi);
            let next_hover = state.hit_test(x_dip, y_dip);
            if next_hover != state.hovered {
                state.hovered = next_hover;
                state.invalidate();
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            state.tracking_mouse = false;
            if state.hovered.is_some() {
                state.hovered = None;
                state.invalidate();
            }
            LRESULT(0)
        }
        WM_SETCURSOR => {
            if (lparam.0 & 0xFFFF) as u32 == HTCLIENT {
                let cursor_id = match state.hovered {
                    Some(HitId::InPlaceCanvas) | None => IDC_ARROW,
                    Some(_) => IDC_HAND,
                };
                if let Ok(cur) = LoadCursorW(None, cursor_id) {
                    let _ = SetCursor(Some(cur));
                    return LRESULT(1);
                }
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_LBUTTONDOWN => {
            let _ = SetFocus(Some(hwnd));
            let x_dip = to_dip((lparam.0 & 0xFFFF) as i16 as i32, state.dpi);
            let y_dip = to_dip(((lparam.0 >> 16) & 0xFFFF) as i16 as i32, state.dpi);
            let hit = state.hit_test(x_dip, y_dip);
            state.pressed = hit;
            if hit == Some(HitId::InPlaceCanvas) {
                state.peek_original_hold = true;
                let _ = SetCapture(hwnd);
            } else if hit.is_some() {
                let _ = SetCapture(hwnd);
            } else if state.lang_menu_open {
                state.lang_menu_open = false;
                state.layout_child_controls();
            }
            state.invalidate();
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let _ = ReleaseCapture();
            let x_dip = to_dip((lparam.0 & 0xFFFF) as i16 as i32, state.dpi);
            let y_dip = to_dip(((lparam.0 >> 16) & 0xFFFF) as i16 as i32, state.dpi);
            let was_pressed = state.pressed.take();
            if state.peek_original_hold {
                state.peek_original_hold = false;
                state.invalidate();
                return LRESULT(0);
            }
            if let Some(id) = was_pressed {
                if state.hit_test(x_dip, y_dip) == Some(id) {
                    state.handle_click(id);
                }
            }
            state.invalidate();
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let vk = wparam.0 as u16;
            if vk == VK_ESCAPE.0 {
                if state.lang_menu_open {
                    state.lang_menu_open = false;
                    state.layout_child_controls();
                    state.invalidate();
                } else {
                    let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                }
                return LRESULT(0);
            }
            if vk == VK_RETURN.0
                && (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0
                && state.mode == ResultCardMode::Translate
            {
                state.trigger_translation(true);
                return LRESULT(0);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_TIMER => {
            match wparam.0 {
                TIMER_STREAM_PULSE => {
                    state.pulse_tick = state.pulse_tick.wrapping_add(1);
                    state.invalidate();
                }
                TIMER_TOAST_HIDE => {
                    let _ = KillTimer(Some(hwnd), TIMER_TOAST_HIDE);
                    state.toast_text = None;
                    state.invalidate();
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_APP_AI_EVENT | WM_APP_SETTINGS_UPDATE => {
            state.drain_queues();
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = KillTimer(Some(hwnd), TIMER_STREAM_PULSE);
            let _ = KillTimer(Some(hwnd), TIMER_TOAST_HIDE);
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_NCDESTROY => {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            let boxed = Box::from_raw(state_ptr);
            let on_action = Arc::clone(&boxed.on_action);
            drop(boxed);
            (on_action)(ResultCardAction::Closed);
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MONITOR_2560X1600: ScreenRect = ScreenRect {
        left: 0,
        top: 0,
        right: 2560,
        bottom: 1540, // 1600 - 60px Win11 taskbar
    };

    fn overlaps(a: ScreenRect, b: ScreenRect) -> bool {
        a.left < b.right && a.right > b.left && a.top < b.bottom && a.bottom > b.top
    }

    fn inside(r: ScreenRect, bounds: ScreenRect) -> bool {
        r.left >= bounds.left
            && r.top >= bounds.top
            && r.right <= bounds.right
            && r.bottom <= bounds.bottom
    }

    #[test]
    fn anchors_right_of_selection_when_space_available() {
        let sel = ScreenRect {
            left: 300,
            top: 240,
            right: 900,
            bottom: 560,
        };
        let card = compute_anchor_rect(sel, 520, 460, MONITOR_2560X1600, 14);
        assert_eq!(card.left, 914);
        assert_eq!(card.top, 240);
        assert_eq!(card.width(), 520);
        assert_eq!(card.height(), 460);
        assert!(inside(card, MONITOR_2560X1600));
        assert!(!overlaps(card, sel));
    }

    #[test]
    fn falls_back_below_then_left_then_above_near_2560x1600_edges() {
        // Pushed against right edge -> prefers below
        let right_edge_sel = ScreenRect {
            left: 1950,
            top: 200,
            right: 2520,
            bottom: 500,
        };
        let card = compute_anchor_rect(right_edge_sel, 520, 460, MONITOR_2560X1600, 14);
        assert_eq!(card.top, 514);
        assert!(inside(card, MONITOR_2560X1600));
        assert!(!overlaps(card, right_edge_sel));

        // Pushed into bottom-right corner -> cannot go right or below, prefers left!
        let bottom_right_sel = ScreenRect {
            left: 1900,
            top: 1120,
            right: 2540,
            bottom: 1520,
        };
        let card = compute_anchor_rect(bottom_right_sel, 520, 460, MONITOR_2560X1600, 14);
        assert_eq!(card.right, 1886);
        assert!(inside(card, MONITOR_2560X1600));
        assert!(!overlaps(card, bottom_right_sel));

        // Wide banner along bottom edge -> cannot go right, below, or left; prefers above!
        let bottom_banner = ScreenRect {
            left: 80,
            top: 1200,
            right: 2480,
            bottom: 1520,
        };
        let card = compute_anchor_rect(bottom_banner, 520, 460, MONITOR_2560X1600, 14);
        assert_eq!(card.bottom, 1186);
        assert!(inside(card, MONITOR_2560X1600));
        assert!(!overlaps(card, bottom_banner));
    }

    #[test]
    fn clamps_strictly_inside_work_area_on_fullscreen_selection_and_negative_monitors() {
        let fullscreen_sel = ScreenRect {
            left: 10,
            top: 10,
            right: 2550,
            bottom: 1530,
        };
        let card = compute_anchor_rect(fullscreen_sel, 520, 460, MONITOR_2560X1600, 14);
        assert!(inside(card, MONITOR_2560X1600));
        assert_eq!(card.width(), 520);
        assert_eq!(card.height(), 460);

        // Secondary monitor to the left of primary with negative X coordinates
        let left_monitor = ScreenRect {
            left: -1920,
            top: 0,
            right: 0,
            bottom: 1040,
        };
        let sel = ScreenRect {
            left: -400,
            top: 100,
            right: -50,
            bottom: 300,
        };
        let card = compute_anchor_rect(sel, 520, 460, left_monitor, 14);
        assert!(inside(card, left_monitor));
        assert!(!overlaps(card, sel));
    }
}
