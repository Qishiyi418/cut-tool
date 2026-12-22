//! Dark Frosted Glass Win11 Acrylic Settings Window (`CutTool 设置`).
//!
//! Borderless custom-chromed Acrylic window (`780×560` logical px scaled by DPI)
//! with a left frosted navigation rail and 5 clean tabs:
//! 1. `常规` — Hotkey recorder, auto-launch, tray icon, COM `IFileOpenDialog` save folder picker,
//!    image format, translate window toggle, auto-copy modes, and AI worker idle TTL.
//! 2. `识别 OCR` — PP-OCRv5 Mobile / Server / WinRT mode cards + Cloud VLM escalation config.
//! 3. `翻译引擎` — Cloud/Local engine toggle, language pair, 6 built-in provider presets,
//!    per-provider proxy policy, and live `测试翻译连接` probe.
//! 4. `离线模型` — Live status, progress bars, and 1-click download/cancel/delete for all 4
//!    `MODEL_REGISTRY` packages.
//! 5. `关于` — CutTool v3.0.0 Rust Native architecture overview, hotkey cheatsheet, and quick links.

use std::collections::{HashMap, VecDeque};
use std::ffi::c_void;
use std::fs;
use std::mem::size_of;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Once};

use cuttool_common::hotkey::{vk, Hotkey, Modifiers};
use cuttool_common::ipc::{AiEvent, DownloadStatus};
use cuttool_common::models::{
    all_models, default_install_dir, find_model, inspect_all_under_local_data, InstallStatus,
    ModelInstallState, MODEL_ID_HY_MT_1_5_1_8B_Q4, MODEL_ID_LLAMA_SERVER_WIN_X64,
};
use cuttool_common::paths;
use cuttool_common::settings::{
    AppSettings, ImageFormat, OcrMode, ProxyMode, SettingsStore, TranslateAutoCopyMode,
    TranslateEngine, TranslateProviderKind, PROVIDER_ID_CUSTOM_OPENAI, PROVIDER_ID_DEEPL,
    PROVIDER_ID_DEEPSEEK, PROVIDER_ID_GEMINI, PROVIDER_ID_QWEN_MT, PROVIDER_ID_TENCENT_TMT,
};
use cuttool_common::theme::{colors, ColorToken, DARK_FROSTED_GLASS};
use windows::Win32::Foundation::{
    D2DERR_RECREATE_TARGET, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::Direct2D::{
    ID2D1Brush, ID2D1RenderTarget, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, EndPaint, InvalidateRect, ScreenToClient, UpdateWindow, HDC, PAINTSTRUCT,
};
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_INPROC_SERVER};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, SetFocus, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
    VK_CONTROL, VK_ESCAPE, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::Shell::{
    FileOpenDialog, IFileOpenDialog, IShellItem, SHCreateItemFromParsingName, ShellExecuteW,
    FILEOPENDIALOGOPTIONS, FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, CreateWindowExW, DefWindowProcW, DestroyWindow, GetSystemMetrics,
    GetWindowLongPtrW, KillTimer, LoadCursorW, MoveWindow, PostMessageW, RegisterClassExW,
    SendMessageW, SetCursor, SetForegroundWindow, SetTimer, SetWindowLongPtrW, SetWindowPos,
    ShowWindow, CREATESTRUCTW, CS_DBLCLKS, CS_HREDRAW, CS_VREDRAW, GWLP_USERDATA, HTBOTTOM,
    HTBOTTOMLEFT, HTBOTTOMRIGHT, HTCAPTION, HTCLIENT, HTLEFT, HTRIGHT, HTTOP, HTTOPLEFT,
    HTTOPRIGHT, IDC_ARROW, IDC_HAND, MINMAXINFO, SM_CXSCREEN, SM_CYSCREEN, SWP_FRAMECHANGED,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SW_HIDE, SW_SHOW, SW_SHOWNORMAL, WM_APP,
    WM_CLOSE, WM_CREATE, WM_CTLCOLOREDIT, WM_CTLCOLORSTATIC, WM_DPICHANGED, WM_ERASEBKGND,
    WM_GETMINMAXINFO, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL,
    WM_NCACTIVATE, WM_NCCALCSIZE, WM_NCDESTROY, WM_NCHITTEST, WM_NCPAINT, WM_PAINT, WM_PRINTCLIENT,
    WM_SETCURSOR, WM_SETFONT, WM_SIZE, WM_SYSKEYDOWN, WM_TIMER, WNDCLASSEXW, WS_CLIPCHILDREN,
    WS_EX_APPWINDOW, WS_POPUP, WS_THICKFRAME,
};
use windows_core::{w, PCWSTR};

use crate::acrylic::{
    client_size, color_f, color_f_alpha, create_dark_edit_control, current_hinstance,
    dpi_for_window, enable_acrylic_dark_glass, format_bytes, format_lang_pair, get_edit_text,
    handle_ctlcolor_dark_edit, point_in_rect, rect_f, scale_i32, set_edit_password_masked,
    set_edit_text, to_dip, to_wide_null, vec2, AcrylicSurface, DarkEditOptions, GraphicsContext,
    IconKind, OwnedGdiBrush, OwnedGdiFont, PillButtonStyle, UiTypography, EDIT_SURFACE_COLOR,
    QUICK_LANG_PAIRS,
};
use crate::PanelError;

const SETTINGS_WIN_CLASS: PCWSTR = w!("CutToolSettingsWindowV3");

const WM_APP_SETTINGS_AI_EVENT: u32 = WM_APP + 201;
const WM_APP_TEST_RESULT: u32 = WM_APP + 202;
const WM_APP_SWITCH_TAB: u32 = WM_APP + 203;

const TIMER_DOWNLOAD_PULSE: usize = 10;
const TIMER_TOAST_HIDE: usize = 11;

const HEADER_H: f32 = 48.0;
const FOOTER_H: f32 = 54.0;
const RAIL_W: f32 = 166.0;
const RESIZE_BORDER_DIP: f32 = 6.0;

const EDIT_ID_SAVE_DIR: usize = 3001;
const EDIT_ID_VLM_URL: usize = 3002;
const EDIT_ID_VLM_KEY: usize = 3003;
const EDIT_ID_VLM_MODEL: usize = 3004;
const EDIT_ID_VLM_PROXY: usize = 3005;
const EDIT_ID_PROV_KEY: usize = 3006;
const EDIT_ID_PROV_SECRET: usize = 3007;
const EDIT_ID_PROV_URL: usize = 3008;
const EDIT_ID_PROV_MODEL: usize = 3009;
const EDIT_ID_PROV_REGION: usize = 3010;
const EDIT_ID_PROV_PROXY: usize = 3011;

/// Left-rail navigation sections in the Settings window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsTab {
    General = 0,
    Ocr = 1,
    Translation = 2,
    Models = 3,
    About = 4,
}

impl SettingsTab {
    const ALL: [Self; 5] = [
        Self::General,
        Self::Ocr,
        Self::Translation,
        Self::Models,
        Self::About,
    ];

    fn from_index(idx: usize) -> Self {
        match idx {
            0 => Self::General,
            1 => Self::Ocr,
            2 => Self::Translation,
            3 => Self::Models,
            _ => Self::About,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::General => "常规",
            Self::Ocr => "识别 OCR",
            Self::Translation => "翻译引擎",
            Self::Models => "离线模型",
            Self::About => "关于",
        }
    }

    fn icon(self) -> IconKind {
        match self {
            Self::General => IconKind::Settings,
            Self::Ocr => IconKind::Cpu,
            Self::Translation => IconKind::Translate,
            Self::Models => IconKind::Download,
            Self::About => IconKind::Info,
        }
    }
}

/// Outbound actions emitted by the Settings window back to `cuttool-ui`.
#[derive(Debug, Clone)]
pub enum SettingsWindowAction {
    /// Persisted `AppSettings` after clicking `保存设置` (host reloads tray & open cards).
    SettingsSaved(AppSettings),
    /// Queries `AiRequest::ModelStatus` from `cuttool-ai.exe`.
    RequestModelStatus,
    /// Starts downloading a model package via `AiRequest::DownloadModel`.
    DownloadModel { model_id: String },
    /// Cancels an active download via `AiRequest::CancelDownload`.
    CancelDownload { model_id: String },
    /// Tests translation connectivity using the draft settings (`"Hello"`).
    TestTranslation { draft: AppSettings },
    /// Emitted once the Settings window has been destroyed.
    Closed,
}

/// Result pushed back to the Settings window after a `测试翻译连接` probe.
#[derive(Debug, Clone)]
pub struct TranslationTestFeedback {
    pub success: bool,
    pub message: String,
}

/// Thread-safe handle to the open Settings window.
#[derive(Clone)]
pub struct SettingsWindowHandle {
    hwnd_raw: isize,
    ai_queue: Arc<Mutex<VecDeque<AiEvent>>>,
    test_queue: Arc<Mutex<VecDeque<TranslationTestFeedback>>>,
}

impl SettingsWindowHandle {
    #[inline]
    pub fn hwnd(&self) -> isize {
        self.hwnd_raw
    }

    /// Brings the existing Settings window to foreground and optionally switches tabs.
    pub fn focus_tab(&self, tab: SettingsTab, auto_download_local: bool) {
        let hwnd = HWND(self.hwnd_raw as *mut c_void);
        if !hwnd.is_invalid() {
            unsafe {
                let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
                let _ = BringWindowToTop(hwnd);
                let _ = SetForegroundWindow(hwnd);
                let _ = PostMessageW(
                    Some(hwnd),
                    WM_APP_SWITCH_TAB,
                    WPARAM(tab as usize),
                    LPARAM(if auto_download_local { 1 } else { 0 }),
                );
            }
        }
    }

    /// Delivers a model status or download progress [`AiEvent`] from `cuttool-ai.exe`.
    pub fn push_ai_event(&self, event: AiEvent) {
        if let Ok(mut q) = self.ai_queue.lock() {
            q.push_back(event);
        }
        let hwnd = HWND(self.hwnd_raw as *mut c_void);
        if !hwnd.is_invalid() {
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_APP_SETTINGS_AI_EVENT, WPARAM(0), LPARAM(0));
            }
        }
    }

    /// Delivers live feedback for `测试翻译连接`.
    pub fn push_test_feedback(&self, feedback: TranslationTestFeedback) {
        if let Ok(mut q) = self.test_queue.lock() {
            q.push_back(feedback);
        }
        let hwnd = HWND(self.hwnd_raw as *mut c_void);
        if !hwnd.is_invalid() {
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_APP_TEST_RESULT, WPARAM(0), LPARAM(0));
            }
        }
    }

    /// Closes the Settings window cleanly.
    pub fn close(&self) {
        let hwnd = HWND(self.hwnd_raw as *mut c_void);
        if !hwnd.is_invalid() {
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
    }
}

#[derive(Debug, Clone)]
struct DownloadUiState {
    downloaded: u64,
    total: Option<u64>,
    status: DownloadStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SettingsHit {
    CloseWin,
    NavTab(SettingsTab),
    SaveBtn,

    // General
    HotkeyRecorder,
    ToggleAutoLaunch,
    ToggleShowTray,
    BrowseSaveDir,
    ImageFormatSeg(usize),
    ToggleShowTranslateWin,
    ToggleOcrAutoCopy,
    TranslateAutoCopySeg(usize),
    ToggleAutoCopyOnSave,
    IdleTtlSeg(usize),

    // OCR
    OcrModeCard(usize),
    ToggleVlmEnabled,
    ToggleVlmKeyReveal,
    VlmProxySeg(usize),

    // Translation
    TranslateEngineSeg(usize),
    LangPairPill(usize),
    ProviderPill(usize),
    ToggleProvKeyReveal,
    ProvProxySeg(usize),
    TestTranslationBtn,

    // Models
    RefreshModelsBtn,
    InstallLocalBundleBtn,
    ModelActionBtn(usize),

    // About
    OpenConfigDirBtn,
    OpenModelsDirBtn,
    OpenSaveDirBtn,
}

#[derive(Debug, Clone, Copy)]
struct SettingsHitRect {
    id: SettingsHit,
    rect: D2D_RECT_F,
}

struct SettingsEdits {
    save_dir: HWND,
    vlm_url: HWND,
    vlm_key: HWND,
    vlm_model: HWND,
    vlm_proxy: HWND,
    prov_key: HWND,
    prov_secret: HWND,
    prov_url: HWND,
    prov_model: HWND,
    prov_region: HWND,
    prov_proxy: HWND,
}

impl Default for SettingsEdits {
    fn default() -> Self {
        let null = HWND(std::ptr::null_mut());
        Self {
            save_dir: null,
            vlm_url: null,
            vlm_key: null,
            vlm_model: null,
            vlm_proxy: null,
            prov_key: null,
            prov_secret: null,
            prov_url: null,
            prov_model: null,
            prov_region: null,
            prov_proxy: null,
        }
    }
}

struct SettingsState {
    hwnd: HWND,
    dpi: u32,
    gfx: GraphicsContext,
    typo: UiTypography,
    surface: Option<AcrylicSurface>,
    edit_bg_brush: OwnedGdiBrush,
    edit_font: OwnedGdiFont,
    edits: SettingsEdits,

    tab: SettingsTab,
    scroll_y: f32,
    content_total_h: f32,

    draft: AppSettings,
    editing_provider_id: String,
    vlm_key_revealed: bool,
    prov_key_revealed: bool,

    recording_hotkey: bool,
    hotkey_error: Option<String>,

    test_in_progress: bool,
    test_feedback: Option<TranslationTestFeedback>,

    model_states: Vec<ModelInstallState>,
    downloads: HashMap<String, DownloadUiState>,
    pulse_tick: u32,

    toast_text: Option<String>,
    toast_color: ColorToken,

    hits: Vec<SettingsHitRect>,
    hovered: Option<SettingsHit>,
    pressed: Option<SettingsHit>,
    tracking_mouse: bool,

    ai_queue: Arc<Mutex<VecDeque<AiEvent>>>,
    test_queue: Arc<Mutex<VecDeque<TranslationTestFeedback>>>,
    on_action: Arc<dyn Fn(SettingsWindowAction) + Send + Sync>,
}

const PROVIDER_PRESET_UI: &[(&str, &str)] = &[
    (PROVIDER_ID_QWEN_MT, "通义 Qwen-MT"),
    (PROVIDER_ID_DEEPSEEK, "DeepSeek"),
    (PROVIDER_ID_GEMINI, "Gemini"),
    (PROVIDER_ID_DEEPL, "DeepL"),
    (PROVIDER_ID_TENCENT_TMT, "腾讯翻译君"),
    (PROVIDER_ID_CUSTOM_OPENAI, "自定义 OpenAI"),
];

/// Spawns the Dark Frosted Glass Settings Window on the current Win32 UI thread.
pub fn spawn_settings_window(
    initial_settings: AppSettings,
    initial_tab: SettingsTab,
    auto_download_local_bundle: bool,
    on_action: Arc<dyn Fn(SettingsWindowAction) + Send + Sync>,
) -> Result<SettingsWindowHandle, PanelError> {
    register_settings_class()?;

    let mut draft = initial_settings;
    draft.normalize();
    let editing_provider_id = draft.active_provider_id.clone();

    let gfx = GraphicsContext::new()?;
    let typo = UiTypography::new(&gfx)?;

    let init_dpi = 96u32;
    let init_w = scale_i32(796.0, init_dpi);
    let init_h = scale_i32(634.0, init_dpi);
    let screen_w = unsafe { GetSystemMetrics(SM_CXSCREEN) }.max(1280);
    let screen_h = unsafe { GetSystemMetrics(SM_CYSCREEN) }.max(720);
    let x = ((screen_w - init_w) / 2).max(24);
    let y = ((screen_h - init_h) / 2).max(24);

    let ai_queue = Arc::new(Mutex::new(VecDeque::new()));
    let test_queue = Arc::new(Mutex::new(VecDeque::new()));
    let model_states = inspect_all_under_local_data(&paths::local_data_dir());

    let state = Box::new(SettingsState {
        hwnd: HWND(std::ptr::null_mut()),
        dpi: init_dpi,
        gfx,
        typo,
        surface: None,
        edit_bg_brush: OwnedGdiBrush::solid(EDIT_SURFACE_COLOR),
        edit_font: OwnedGdiFont::create(12.5, init_dpi, false, false),
        edits: SettingsEdits::default(),
        tab: initial_tab,
        scroll_y: 0.0,
        content_total_h: 520.0,
        draft,
        editing_provider_id,
        vlm_key_revealed: false,
        prov_key_revealed: false,
        recording_hotkey: false,
        hotkey_error: None,
        test_in_progress: false,
        test_feedback: None,
        model_states,
        downloads: HashMap::new(),
        pulse_tick: 0,
        toast_text: None,
        toast_color: colors::STATUS_SUCCESS,
        hits: Vec::new(),
        hovered: None,
        pressed: None,
        tracking_mouse: false,
        ai_queue: Arc::clone(&ai_queue),
        test_queue: Arc::clone(&test_queue),
        on_action: Arc::clone(&on_action),
    });

    let state_ptr = Box::into_raw(state);

    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_APPWINDOW,
            SETTINGS_WIN_CLASS,
            w!("CutTool 设置"),
            WS_POPUP | WS_THICKFRAME | WS_CLIPCHILDREN,
            x,
            y,
            init_w,
            init_h,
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
                "CreateWindowExW(Settings) failed: {e}"
            )));
        }
    };

    // Scale to actual monitor DPI and recenter smoothly, always applying SWP_FRAMECHANGED
    // so WM_NCCALCSIZE strips any Win32 non-client border even at 96 DPI.
    let actual_dpi = dpi_for_window(hwnd);
    if actual_dpi != init_dpi {
        let w = scale_i32(796.0, actual_dpi);
        let h = scale_i32(634.0, actual_dpi);
        let nx = ((screen_w - w) / 2).max(16);
        let ny = ((screen_h - h) / 2).max(16);
        unsafe {
            let state_ref = &mut *state_ptr;
            state_ref.dpi = actual_dpi;
            state_ref.rebuild_dpi_resources();
            let _ = SetWindowPos(hwnd, None, nx, ny, w, h, SWP_NOZORDER | SWP_FRAMECHANGED);
            state_ref.layout_child_edits();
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
    }

    // Query live model status from `cuttool-ai.exe` immediately on open.
    (on_action)(SettingsWindowAction::RequestModelStatus);

    if auto_download_local_bundle {
        unsafe {
            let state_ref = &mut *state_ptr;
            state_ref.trigger_local_bundle_download();
        }
    }

    Ok(SettingsWindowHandle {
        hwnd_raw: hwnd.0 as isize,
        ai_queue,
        test_queue,
    })
}

fn register_settings_class() -> Result<(), PanelError> {
    static REGISTER: Once = Once::new();
    let mut reg_err: Option<PanelError> = None;

    REGISTER.call_once(|| {
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
            lpfnWndProc: Some(settings_wndproc),
            hInstance: current_hinstance(),
            hCursor: unsafe { LoadCursorW(None, IDC_ARROW).unwrap_or_default() },
            lpszClassName: SETTINGS_WIN_CLASS,
            ..Default::default()
        };
        if unsafe { RegisterClassExW(&wc) } == 0 {
            reg_err = Some(PanelError::Win32(
                "RegisterClassExW(CutToolSettingsWindowV3) failed".into(),
            ));
        }
    });

    if let Some(err) = reg_err {
        return Err(err);
    }
    Ok(())
}

/// Opens a modern Win11 COM `IFileOpenDialog` folder picker (`FOS_PICKFOLDERS`).
pub fn browse_folder_dialog(owner: HWND, initial_dir: &str) -> Option<PathBuf> {
    unsafe {
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let opts = dialog.GetOptions().unwrap_or(FILEOPENDIALOGOPTIONS(0));
        let new_opts = FILEOPENDIALOGOPTIONS(opts.0 | FOS_PICKFOLDERS.0 | FOS_FORCEFILESYSTEM.0);
        let _ = dialog.SetOptions(new_opts);
        let _ = dialog.SetTitle(w!("选择 CutTool 截图保存目录"));

        let trimmed = initial_dir.trim();
        if !trimmed.is_empty() && Path::new(trimmed).is_dir() {
            let wide = to_wide_null(trimmed);
            if let Ok(folder_item) =
                SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(wide.as_ptr()), None)
            {
                let _ = dialog.SetFolder(&folder_item);
            }
        }

        if dialog.Show(Some(owner)).is_err() {
            return None;
        }
        let item = dialog.GetResult().ok()?;
        let pwstr = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path_str = pwstr.to_string().ok();
        CoTaskMemFree(Some(pwstr.0.cast::<c_void>()));
        path_str.map(PathBuf::from)
    }
}

/// Opens a folder path in Windows Explorer using `ShellExecuteW`.
fn open_folder_in_explorer(owner: HWND, path: &Path) {
    let _ = fs::create_dir_all(path);
    let wide = to_wide_null(&path.to_string_lossy());
    unsafe {
        let _ = ShellExecuteW(
            Some(owner),
            w!("open"),
            PCWSTR(wide.as_ptr()),
            None,
            None,
            SW_SHOWNORMAL,
        );
    }
}

/// Converts a Win32 virtual key + active modifier state into a validated canonical hotkey string.
pub fn record_hotkey_from_vk(vk_code: u32, modifiers: Modifiers) -> Result<String, String> {
    // Ignore bare modifier keys while user is holding them down.
    let is_bare_modifier = matches!(
        vk_code,
        0x10..=0x12 | 0xA0..=0xA5 | 0x5B | 0x5C
    );
    if is_bare_modifier {
        return Err(String::new());
    }
    let candidate = Hotkey::new(modifiers, vk_code).to_string();
    Hotkey::normalize(&candidate).map_err(|e| format!("无效快捷键 ({candidate}): {e}"))
}

impl SettingsState {
    fn client_dip(&self) -> (f32, f32) {
        let (pw, ph) = client_size(self.hwnd);
        (to_dip(pw as i32, self.dpi), to_dip(ph as i32, self.dpi))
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
            let _ = SetTimer(Some(self.hwnd), TIMER_TOAST_HIDE, 2000, None);
        }
        self.invalidate();
    }

    fn all_edit_hwnds(&self) -> [HWND; 11] {
        [
            self.edits.save_dir,
            self.edits.vlm_url,
            self.edits.vlm_key,
            self.edits.vlm_model,
            self.edits.vlm_proxy,
            self.edits.prov_key,
            self.edits.prov_secret,
            self.edits.prov_url,
            self.edits.prov_model,
            self.edits.prov_region,
            self.edits.prov_proxy,
        ]
    }

    fn rebuild_dpi_resources(&mut self) {
        self.edit_font = OwnedGdiFont::create(12.5, self.dpi, false, false);
        let font_wp = WPARAM(self.edit_font.handle().0 as usize);
        for h in self.all_edit_hwnds() {
            if !h.is_invalid() {
                unsafe {
                    let _ = SendMessageW(h, WM_SETFONT, Some(font_wp), Some(LPARAM(1)));
                }
            }
        }
        let (pw, ph) = client_size(self.hwnd);
        if let Some(ref mut surface) = self.surface {
            let _ = surface.ensure_size(pw, ph, self.dpi);
        }
    }

    fn ensure_surface(&mut self) -> Result<(), PanelError> {
        let (pw, ph) = client_size(self.hwnd);
        if self.surface.is_none() {
            let surface = self.gfx.create_acrylic_surface(pw, ph, self.dpi)?;
            self.surface = Some(surface);
        } else if let Some(ref mut surface) = self.surface {
            surface.ensure_size(pw, ph, self.dpi)?;
        }
        Ok(())
    }

    /// Populates all native `EDIT` controls from `self.draft`.
    fn load_edits_from_draft(&self) {
        set_edit_text(self.edits.save_dir, &self.draft.save_dir);
        set_edit_text(self.edits.vlm_url, &self.draft.vlm_escalation.base_url);
        set_edit_text(self.edits.vlm_key, &self.draft.vlm_escalation.api_key);
        set_edit_text(self.edits.vlm_model, &self.draft.vlm_escalation.model);
        let vlm_proxy_val = match &self.draft.vlm_escalation.proxy_mode {
            ProxyMode::Custom(url) => url.as_str(),
            _ => "",
        };
        set_edit_text(self.edits.vlm_proxy, vlm_proxy_val);
        self.load_active_provider_edits();
    }

    fn load_active_provider_edits(&self) {
        if let Some(p) = self.draft.provider_by_id(&self.editing_provider_id) {
            set_edit_text(self.edits.prov_key, &p.api_key);
            set_edit_text(self.edits.prov_secret, &p.api_secret);
            set_edit_text(self.edits.prov_url, &p.base_url);
            set_edit_text(self.edits.prov_model, &p.model);
            set_edit_text(self.edits.prov_region, &p.region);
            let proxy_val = match &p.proxy_mode {
                ProxyMode::Custom(url) => url.as_str(),
                _ => "",
            };
            set_edit_text(self.edits.prov_proxy, proxy_val);
        }
    }

    /// Commits text from all native `EDIT` controls back into `self.draft`.
    fn sync_edits_to_draft(&mut self) {
        let save_dir = get_edit_text(self.edits.save_dir).trim().to_string();
        if !save_dir.is_empty() {
            self.draft.save_dir = save_dir;
        }
        self.draft.vlm_escalation.base_url = get_edit_text(self.edits.vlm_url).trim().to_string();
        self.draft.vlm_escalation.api_key = get_edit_text(self.edits.vlm_key).trim().to_string();
        self.draft.vlm_escalation.model = get_edit_text(self.edits.vlm_model).trim().to_string();
        if matches!(self.draft.vlm_escalation.proxy_mode, ProxyMode::Custom(_)) {
            self.draft.vlm_escalation.proxy_mode =
                ProxyMode::Custom(get_edit_text(self.edits.vlm_proxy).trim().to_string());
        }
        self.sync_active_provider_edits();
    }

    fn sync_active_provider_edits(&mut self) {
        let key = get_edit_text(self.edits.prov_key).trim().to_string();
        let secret = get_edit_text(self.edits.prov_secret).trim().to_string();
        let url = get_edit_text(self.edits.prov_url).trim().to_string();
        let model = get_edit_text(self.edits.prov_model).trim().to_string();
        let region = get_edit_text(self.edits.prov_region).trim().to_string();
        let proxy_url = get_edit_text(self.edits.prov_proxy).trim().to_string();

        if let Some(p) = self.draft.provider_by_id_mut(&self.editing_provider_id) {
            p.api_key = key;
            p.api_secret = secret;
            p.base_url = url;
            p.model = model;
            p.region = region;
            if matches!(p.proxy_mode, ProxyMode::Custom(_)) {
                p.proxy_mode = ProxyMode::Custom(proxy_url);
            }
        }
    }

    fn hide_all_edits(&self) {
        for h in self.all_edit_hwnds() {
            if !h.is_invalid() {
                unsafe {
                    let _ = ShowWindow(h, SW_HIDE);
                }
            }
        }
    }

    fn place_edit(&self, hwnd: HWND, x: f32, y: f32, w: f32, h: f32) {
        if hwnd.is_invalid() {
            return;
        }
        let (_, win_h) = self.client_dip();
        let clip_top = HEADER_H + 4.0;
        let clip_bot = win_h - FOOTER_H - 4.0;
        if y < clip_top || y + h > clip_bot {
            unsafe {
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
            return;
        }
        unsafe {
            let _ = MoveWindow(
                hwnd,
                scale_i32(x, self.dpi),
                scale_i32(y, self.dpi),
                scale_i32(w.max(20.0), self.dpi),
                scale_i32(h.max(20.0), self.dpi),
                true,
            );
            let _ = ShowWindow(hwnd, SW_SHOW);
        }
    }

    /// Computes exact positions for visible `EDIT` controls matching `paint_*_tab` geometry.
    fn layout_child_edits(&self) {
        self.hide_all_edits();
        let (w_dip, _) = self.client_dip();
        let cx = RAIL_W + 22.0;
        let cw = (w_dip - RAIL_W - 44.0).max(260.0);
        let sy = self.scroll_y;

        match self.tab {
            SettingsTab::General => {
                // Save directory input inside general card (y matches paint_general_tab)
                let y = HEADER_H + 22.0 - sy + 148.0;
                self.place_edit(self.edits.save_dir, cx + 16.0, y + 4.0, cw - 116.0, 22.0);
            }
            SettingsTab::Ocr => {
                let vlm_top = HEADER_H + 22.0 - sy + 244.0;
                let input_x = cx + 114.0;
                let input_w = (cw - 134.0).max(140.0);
                self.place_edit(self.edits.vlm_url, input_x, vlm_top + 48.0, input_w, 22.0);
                self.place_edit(
                    self.edits.vlm_key,
                    input_x,
                    vlm_top + 86.0,
                    (input_w - 38.0).max(100.0),
                    22.0,
                );
                self.place_edit(
                    self.edits.vlm_model,
                    input_x,
                    vlm_top + 124.0,
                    input_w,
                    22.0,
                );
                if matches!(self.draft.vlm_escalation.proxy_mode, ProxyMode::Custom(_)) {
                    self.place_edit(
                        self.edits.vlm_proxy,
                        input_x,
                        vlm_top + 198.0,
                        input_w,
                        22.0,
                    );
                }
            }
            SettingsTab::Translation => {
                let card_top = HEADER_H + 22.0 - sy + 216.0;
                let input_x = cx + 126.0;
                let input_w = (cw - 146.0).max(140.0);
                let kind = self
                    .draft
                    .provider_by_id(&self.editing_provider_id)
                    .map(|p| p.kind)
                    .unwrap_or(TranslateProviderKind::OpenAiCompatible);
                let is_custom_proxy = self
                    .draft
                    .provider_by_id(&self.editing_provider_id)
                    .map(|p| matches!(p.proxy_mode, ProxyMode::Custom(_)))
                    .unwrap_or(false);

                let mut row_y = card_top + 44.0;
                self.place_edit(
                    self.edits.prov_key,
                    input_x,
                    row_y + 4.0,
                    (input_w - 38.0).max(100.0),
                    22.0,
                );
                row_y += 38.0;

                if kind == TranslateProviderKind::TencentTmt {
                    self.place_edit(self.edits.prov_secret, input_x, row_y + 4.0, input_w, 22.0);
                    row_y += 38.0;
                }

                self.place_edit(self.edits.prov_url, input_x, row_y + 4.0, input_w, 22.0);
                row_y += 38.0;

                if kind == TranslateProviderKind::OpenAiCompatible {
                    self.place_edit(self.edits.prov_model, input_x, row_y + 4.0, input_w, 22.0);
                    row_y += 38.0;
                } else if kind == TranslateProviderKind::TencentTmt {
                    self.place_edit(self.edits.prov_region, input_x, row_y + 4.0, input_w, 22.0);
                    row_y += 38.0;
                }

                // ProxyMode segmented row takes 38px; optional custom URL below it
                row_y += 38.0;
                if is_custom_proxy {
                    self.place_edit(self.edits.prov_proxy, input_x, row_y + 4.0, input_w, 22.0);
                }
            }
            SettingsTab::Models | SettingsTab::About => {}
        }
    }

    fn switch_tab(&mut self, next: SettingsTab) {
        if self.tab == next {
            return;
        }
        self.sync_edits_to_draft();
        self.recording_hotkey = false;
        self.tab = next;
        self.scroll_y = 0.0;
        self.load_edits_from_draft();
        if next == SettingsTab::Models {
            self.model_states = inspect_all_under_local_data(&paths::local_data_dir());
            (self.on_action)(SettingsWindowAction::RequestModelStatus);
        }
        self.layout_child_edits();
        self.invalidate();
        unsafe {
            let _ = UpdateWindow(self.hwnd);
        }
    }

    fn trigger_local_bundle_download(&mut self) {
        let local_root = paths::local_data_dir();
        for model_id in [MODEL_ID_LLAMA_SERVER_WIN_X64, MODEL_ID_HY_MT_1_5_1_8B_Q4] {
            let installed = find_model(model_id)
                .map(|spec| {
                    cuttool_common::models::inspect_model_in_dir(
                        spec,
                        &default_install_dir(spec, &local_root),
                    )
                    .status
                        == InstallStatus::Installed
                })
                .unwrap_or(false);
            if !installed {
                self.start_download(model_id);
            }
        }
    }

    fn start_download(&mut self, model_id: &str) {
        self.downloads.insert(
            model_id.to_string(),
            DownloadUiState {
                downloaded: 0,
                total: find_model(model_id).map(|m| m.total_expected_bytes()),
                status: DownloadStatus::Queued,
            },
        );
        unsafe {
            let _ = SetTimer(Some(self.hwnd), TIMER_DOWNLOAD_PULSE, 120, None);
        }
        (self.on_action)(SettingsWindowAction::DownloadModel {
            model_id: model_id.to_string(),
        });
        self.invalidate();
    }

    fn delete_model(&mut self, model_id: &str) {
        if let Some(spec) = find_model(model_id) {
            let dir = default_install_dir(spec, &paths::local_data_dir());
            if dir.exists() {
                let _ = fs::remove_dir_all(&dir);
            }
            self.downloads.remove(model_id);
            self.model_states = inspect_all_under_local_data(&paths::local_data_dir());
            (self.on_action)(SettingsWindowAction::RequestModelStatus);
            self.show_toast(
                format!("已删除 {}", spec.display_name),
                colors::STATUS_WARNING,
            );
        }
    }

    fn save_settings(&mut self) {
        self.persist_draft_now(true);
    }

    /// Persists the current draft immediately to disk and broadcasts `SettingsSaved`.
    /// Called both on explicit "保存设置" click and automatically when toggling discrete
    /// options (like PNG/JPG format) so changes take effect immediately even if the user
    /// closes the Settings window without clicking Save.
    fn persist_draft_now(&mut self, show_toast: bool) {
        self.sync_edits_to_draft();
        self.draft.normalize();
        match SettingsStore::new().save(&self.draft) {
            Ok(()) => {
                (self.on_action)(SettingsWindowAction::SettingsSaved(self.draft.clone()));
                if show_toast {
                    self.show_toast("已保存并生效", colors::STATUS_SUCCESS);
                }
            }
            Err(e) => {
                self.show_toast(format!("保存失败: {e}"), colors::STATUS_DANGER);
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
            match ev {
                AiEvent::ModelStatusResult(states) => {
                    self.model_states = states;
                }
                AiEvent::DownloadProgress {
                    model_id,
                    downloaded_bytes,
                    total_bytes,
                    status,
                } => {
                    let done = matches!(
                        status,
                        DownloadStatus::Completed
                            | DownloadStatus::Cancelled
                            | DownloadStatus::Failed { .. }
                    );
                    if let DownloadStatus::Completed = status {
                        self.downloads.remove(&model_id);
                        self.model_states = inspect_all_under_local_data(&paths::local_data_dir());
                        self.show_toast("模型安装完成", colors::STATUS_SUCCESS);
                    } else if let DownloadStatus::Cancelled = status {
                        self.downloads.remove(&model_id);
                        self.show_toast("已取消下载", colors::STATUS_WARNING);
                    } else if let DownloadStatus::Failed { ref message } = status {
                        self.downloads.remove(&model_id);
                        self.show_toast(format!("下载失败: {message}"), colors::STATUS_DANGER);
                    } else {
                        self.downloads.insert(
                            model_id,
                            DownloadUiState {
                                downloaded: downloaded_bytes,
                                total: total_bytes,
                                status,
                            },
                        );
                    }
                    if done && self.downloads.is_empty() {
                        unsafe {
                            let _ = KillTimer(Some(self.hwnd), TIMER_DOWNLOAD_PULSE);
                        }
                    }
                }
                AiEvent::Error { message, .. } => {
                    self.show_toast(message, colors::STATUS_DANGER);
                }
                _ => {}
            }
        }

        let mut feedbacks = Vec::new();
        if let Ok(mut q) = self.test_queue.lock() {
            while let Some(fb) = q.pop_front() {
                feedbacks.push(fb);
            }
        }
        for fb in feedbacks {
            self.test_in_progress = false;
            self.test_feedback = Some(fb);
        }

        self.invalidate();
    }

    fn handle_click(&mut self, hit: SettingsHit) {
        if hit != SettingsHit::HotkeyRecorder && self.recording_hotkey {
            self.recording_hotkey = false;
        }

        match hit {
            SettingsHit::CloseWin => unsafe {
                let _ = PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            },
            SettingsHit::NavTab(tab) => self.switch_tab(tab),
            SettingsHit::SaveBtn => self.save_settings(),

            // General tab
            SettingsHit::HotkeyRecorder => {
                self.recording_hotkey = !self.recording_hotkey;
                self.hotkey_error = None;
                unsafe {
                    let _ = SetFocus(Some(self.hwnd));
                }
            }
            SettingsHit::ToggleAutoLaunch => {
                self.draft.auto_launch = !self.draft.auto_launch;
                self.persist_draft_now(false);
            }
            SettingsHit::ToggleShowTray => {
                self.draft.show_tray = !self.draft.show_tray;
                self.persist_draft_now(false);
            }
            SettingsHit::BrowseSaveDir => {
                let current = get_edit_text(self.edits.save_dir);
                if let Some(dir) = browse_folder_dialog(self.hwnd, &current) {
                    let s = dir.to_string_lossy().into_owned();
                    self.draft.save_dir = s.clone();
                    set_edit_text(self.edits.save_dir, &s);
                    self.persist_draft_now(false);
                }
            }
            SettingsHit::ImageFormatSeg(i) => {
                self.draft.image_format = if i == 0 {
                    ImageFormat::Png
                } else {
                    ImageFormat::Jpg
                };
                self.persist_draft_now(false);
            }
            SettingsHit::ToggleShowTranslateWin => {
                self.draft.show_translate_window = !self.draft.show_translate_window;
                self.persist_draft_now(false);
            }
            SettingsHit::ToggleOcrAutoCopy => {
                self.draft.ocr_auto_copy = !self.draft.ocr_auto_copy;
                self.persist_draft_now(false);
            }
            SettingsHit::TranslateAutoCopySeg(i) => {
                self.draft.translate_auto_copy_mode = match i {
                    0 => TranslateAutoCopyMode::TranslatedText,
                    1 => TranslateAutoCopyMode::OriginalImage,
                    _ => TranslateAutoCopyMode::None,
                };
                self.persist_draft_now(false);
            }
            SettingsHit::ToggleAutoCopyOnSave => {
                self.draft.auto_copy_on_save = !self.draft.auto_copy_on_save;
                self.persist_draft_now(false);
            }
            SettingsHit::IdleTtlSeg(i) => {
                self.draft.ai_idle_ttl_secs = match i {
                    0 => 0,
                    1 => 45,
                    _ => 120,
                };
                self.persist_draft_now(false);
            }

            // OCR tab
            SettingsHit::OcrModeCard(i) => {
                self.draft.ocr_mode = match i {
                    0 => OcrMode::MobileCpu,
                    1 => OcrMode::ServerGpu,
                    _ => OcrMode::WinRtFallback,
                };
                self.persist_draft_now(false);
            }
            SettingsHit::ToggleVlmEnabled => {
                self.draft.vlm_escalation.enabled = !self.draft.vlm_escalation.enabled;
                self.persist_draft_now(false);
            }
            SettingsHit::ToggleVlmKeyReveal => {
                self.vlm_key_revealed = !self.vlm_key_revealed;
                set_edit_password_masked(self.edits.vlm_key, !self.vlm_key_revealed);
            }
            SettingsHit::VlmProxySeg(i) => {
                self.draft.vlm_escalation.proxy_mode = match i {
                    0 => ProxyMode::System,
                    1 => ProxyMode::Direct,
                    _ => ProxyMode::Custom(get_edit_text(self.edits.vlm_proxy).trim().to_string()),
                };
                self.layout_child_edits();
                self.persist_draft_now(false);
            }

            // Translation tab
            SettingsHit::TranslateEngineSeg(i) => {
                self.draft.default_translate_engine = if i == 0 {
                    TranslateEngine::CloudStream
                } else {
                    TranslateEngine::LocalGpu
                };
                self.persist_draft_now(false);
            }
            SettingsHit::LangPairPill(i) => {
                if let Some(&(from, to)) = QUICK_LANG_PAIRS.get(i) {
                    self.draft.translate_from = from.to_string();
                    self.draft.translate_to = to.to_string();
                    self.persist_draft_now(false);
                }
            }
            SettingsHit::ProviderPill(i) => {
                if let Some(&(id, _)) = PROVIDER_PRESET_UI.get(i) {
                    self.sync_active_provider_edits();
                    self.editing_provider_id = id.to_string();
                    self.draft.active_provider_id = id.to_string();
                    self.test_feedback = None;
                    self.load_active_provider_edits();
                    self.layout_child_edits();
                }
            }
            SettingsHit::ToggleProvKeyReveal => {
                self.prov_key_revealed = !self.prov_key_revealed;
                set_edit_password_masked(self.edits.prov_key, !self.prov_key_revealed);
            }
            SettingsHit::ProvProxySeg(i) => {
                let custom_url = get_edit_text(self.edits.prov_proxy).trim().to_string();
                if let Some(p) = self.draft.provider_by_id_mut(&self.editing_provider_id) {
                    p.proxy_mode = match i {
                        0 => ProxyMode::Direct,
                        1 => ProxyMode::System,
                        _ => ProxyMode::Custom(custom_url),
                    };
                }
                self.layout_child_edits();
            }
            SettingsHit::TestTranslationBtn => {
                self.sync_edits_to_draft();
                self.draft.normalize();
                // Save so `cuttool-ai.exe` picks up latest API key/base_url/proxy cleanly.
                let _ = SettingsStore::new().save(&self.draft);
                self.test_in_progress = true;
                self.test_feedback = Some(TranslationTestFeedback {
                    success: true,
                    message: "正在测试翻译连接…".to_string(),
                });
                (self.on_action)(SettingsWindowAction::TestTranslation {
                    draft: self.draft.clone(),
                });
            }

            // Models tab
            SettingsHit::RefreshModelsBtn => {
                self.model_states = inspect_all_under_local_data(&paths::local_data_dir());
                (self.on_action)(SettingsWindowAction::RequestModelStatus);
                self.show_toast("已刷新模型状态", colors::ACCENT_FOCUS);
            }
            SettingsHit::InstallLocalBundleBtn => {
                self.trigger_local_bundle_download();
            }
            SettingsHit::ModelActionBtn(idx) => {
                if let Some(spec) = all_models().get(idx) {
                    if self.downloads.contains_key(spec.id) {
                        (self.on_action)(SettingsWindowAction::CancelDownload {
                            model_id: spec.id.to_string(),
                        });
                    } else {
                        let installed = self
                            .model_states
                            .iter()
                            .find(|s| s.model_id == spec.id)
                            .map(|s| s.status == InstallStatus::Installed)
                            .unwrap_or(false);
                        if installed {
                            self.delete_model(spec.id);
                        } else {
                            self.start_download(spec.id);
                        }
                    }
                }
            }

            // About tab
            SettingsHit::OpenConfigDirBtn => {
                open_folder_in_explorer(self.hwnd, &paths::app_data_dir());
            }
            SettingsHit::OpenModelsDirBtn => {
                open_folder_in_explorer(self.hwnd, &paths::models_dir());
            }
            SettingsHit::OpenSaveDirBtn => {
                let dir = PathBuf::from(&self.draft.save_dir);
                open_folder_in_explorer(self.hwnd, &dir);
            }
        }
        self.invalidate();
    }

    fn hit_test(&self, x_dip: f32, y_dip: f32) -> Option<SettingsHit> {
        for hr in self.hits.iter().rev() {
            if point_in_rect(x_dip, y_dip, hr.rect) {
                return Some(hr.id);
            }
        }
        None
    }

    fn max_scroll(&self) -> f32 {
        let (_, h_dip) = self.client_dip();
        let viewport_h = (h_dip - HEADER_H - FOOTER_H).max(100.0);
        (self.content_total_h - viewport_h + 24.0).max(0.0)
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
        let rt: &ID2D1RenderTarget = &dc_rt;

        self.hits.clear();

        unsafe {
            rt.BeginDraw();
        }

        self.gfx.draw_acrylic_backdrop(rt, w_dip, h_dip);
        self.paint_header(rt, w_dip);
        self.paint_nav_rail(rt, h_dip);

        // Clip right content viewport cleanly between header and footer.
        let clip_rect = D2D_RECT_F {
            left: RAIL_W + 1.0,
            top: HEADER_H + 1.0,
            right: w_dip,
            bottom: h_dip - FOOTER_H,
        };
        unsafe {
            rt.PushAxisAlignedClip(&clip_rect, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
        }

        let cx = RAIL_W + 22.0;
        let cw = (w_dip - RAIL_W - 44.0).max(260.0);
        let top_y = HEADER_H + 22.0 - self.scroll_y;

        self.content_total_h = match self.tab {
            SettingsTab::General => self.paint_general_tab(rt, cx, top_y, cw),
            SettingsTab::Ocr => self.paint_ocr_tab(rt, cx, top_y, cw),
            SettingsTab::Translation => self.paint_translation_tab(rt, cx, top_y, cw),
            SettingsTab::Models => self.paint_models_tab(rt, cx, top_y, cw),
            SettingsTab::About => self.paint_about_tab(rt, cx, top_y, cw),
        };

        unsafe {
            rt.PopAxisAlignedClip();
        }

        self.paint_footer(rt, w_dip, h_dip);

        if let Some(ref toast) = self.toast_text {
            self.gfx
                .draw_toast_pill(rt, w_dip, h_dip, toast, self.toast_color, &self.typo.button);
        }

        let end_res = unsafe { rt.EndDraw(None, None) };
        match end_res {
            Ok(()) => {
                if let Some(ref surface) = self.surface {
                    surface.present(target_hdc);
                }
            }
            Err(err) if err.code() == D2DERR_RECREATE_TARGET => {
                self.surface = None;
            }
            Err(_) => {}
        }
    }

    fn paint_header(&mut self, rt: &ID2D1RenderTarget, w_dip: f32) {
        if let Ok(div) = self.gfx.brush(rt, color_f(colors::BORDER_SPECULAR)) {
            let b: ID2D1Brush = div.into();
            unsafe {
                rt.DrawLine(vec2(0.0, HEADER_H), vec2(w_dip, HEADER_H), &b, 1.0, None);
            }
        }

        // Accent dot + title
        self.gfx.draw_text(
            rt,
            "CutTool 设置",
            &self.typo.title,
            rect_f(20.0, 0.0, 140.0, HEADER_H),
            color_f(colors::TEXT_PRIMARY),
        );

        let ver_rect = rect_f(114.0, (HEADER_H - 20.0) * 0.5, 58.0, 20.0);
        self.gfx.draw_surface_card(
            rt,
            ver_rect,
            DARK_FROSTED_GLASS.metrics.badge_radius,
            color_f_alpha(colors::ACCENT_FOCUS, 0.12),
            color_f_alpha(colors::ACCENT_FOCUS, 0.35),
        );
        self.gfx.draw_text(
            rt,
            "v3.0.0",
            &self.typo.button,
            ver_rect,
            color_f(colors::ACCENT_FOCUS),
        );

        let close_rect = rect_f(w_dip - 42.0, (HEADER_H - 28.0) * 0.5, 28.0, 28.0);
        let close_style = if self.hovered == Some(SettingsHit::CloseWin) {
            PillButtonStyle::Danger
        } else {
            PillButtonStyle::Ghost
        };
        self.gfx.draw_pill_button(
            rt,
            close_rect,
            "",
            Some(IconKind::Close),
            close_style,
            self.hovered == Some(SettingsHit::CloseWin),
            self.pressed == Some(SettingsHit::CloseWin),
            false,
            &self.typo.button,
        );
        self.hits.push(SettingsHitRect {
            id: SettingsHit::CloseWin,
            rect: close_rect,
        });
    }

    fn paint_nav_rail(&mut self, rt: &ID2D1RenderTarget, h_dip: f32) {
        let rail_rect = D2D_RECT_F {
            left: 0.0,
            top: HEADER_H,
            right: RAIL_W,
            bottom: h_dip - FOOTER_H,
        };
        if let Ok(bg) = self
            .gfx
            .brush(rt, color_f_alpha(ColorToken::rgb(0x0E, 0x10, 0x15), 0.45))
        {
            let b: ID2D1Brush = bg.into();
            unsafe {
                rt.FillRectangle(&rail_rect, &b);
            }
        }
        if let Ok(div) = self.gfx.brush(rt, color_f(colors::BORDER_SPECULAR)) {
            let b: ID2D1Brush = div.into();
            unsafe {
                rt.DrawLine(
                    vec2(RAIL_W, HEADER_H),
                    vec2(RAIL_W, h_dip - FOOTER_H),
                    &b,
                    1.0,
                    None,
                );
            }
        }

        let mut y = HEADER_H + 16.0;
        for tab in SettingsTab::ALL {
            let r = rect_f(12.0, y, RAIL_W - 24.0, 34.0);
            let active = self.tab == tab;
            self.gfx.draw_pill_button(
                rt,
                r,
                tab.label(),
                Some(tab.icon()),
                PillButtonStyle::Ghost,
                self.hovered == Some(SettingsHit::NavTab(tab)),
                self.pressed == Some(SettingsHit::NavTab(tab)),
                active,
                &self.typo.button_left,
            );
            self.hits.push(SettingsHitRect {
                id: SettingsHit::NavTab(tab),
                rect: r,
            });
            y += 40.0;
        }
    }

    fn paint_footer(&mut self, rt: &ID2D1RenderTarget, w_dip: f32, h_dip: f32) {
        let top = h_dip - FOOTER_H;
        if let Ok(div) = self.gfx.brush(rt, color_f(colors::BORDER_SPECULAR)) {
            let b: ID2D1Brush = div.into();
            unsafe {
                rt.DrawLine(vec2(0.0, top), vec2(w_dip, top), &b, 1.0, None);
            }
        }

        let hint = format!("配置文件: {}", paths::settings_path().display());
        self.gfx.draw_text(
            rt,
            &hint,
            &self.typo.caption,
            rect_f(20.0, top, (w_dip - 160.0).max(120.0), FOOTER_H),
            color_f(colors::TEXT_MUTED),
        );

        let save_rect = rect_f(w_dip - 122.0, top + (FOOTER_H - 32.0) * 0.5, 102.0, 32.0);
        self.gfx.draw_pill_button(
            rt,
            save_rect,
            "保存设置",
            Some(IconKind::Check),
            PillButtonStyle::Accent,
            self.hovered == Some(SettingsHit::SaveBtn),
            self.pressed == Some(SettingsHit::SaveBtn),
            false,
            &self.typo.button,
        );
        self.hits.push(SettingsHitRect {
            id: SettingsHit::SaveBtn,
            rect: save_rect,
        });
    }

    fn paint_general_tab(&mut self, rt: &ID2D1RenderTarget, x: f32, y0: f32, w: f32) -> f32 {
        let mut y = y0;

        // Card 1: Hotkey, Auto-launch, Tray, Save Dir, Format
        let card1_h = 236.0;
        self.gfx.draw_surface_card(
            rt,
            rect_f(x, y, w, card1_h),
            12.0,
            color_f(colors::SURFACE_CARD),
            color_f(colors::BORDER_SPECULAR),
        );

        // Row 1: Hotkey recorder
        self.gfx.draw_text(
            rt,
            "全局截图快捷键",
            &self.typo.section,
            rect_f(x + 16.0, y + 12.0, 160.0, 28.0),
            color_f(colors::TEXT_PRIMARY),
        );
        let hk_w = 210.0;
        let hk_rect = rect_f(x + w - hk_w - 16.0, y + 12.0, hk_w, 28.0);
        let hk_label = if self.recording_hotkey {
            "请按下组合键… (Esc 取消)".to_string()
        } else {
            self.draft.hotkey.clone()
        };
        self.gfx.draw_pill_button(
            rt,
            hk_rect,
            &hk_label,
            None,
            PillButtonStyle::Subtle,
            self.hovered == Some(SettingsHit::HotkeyRecorder),
            self.pressed == Some(SettingsHit::HotkeyRecorder),
            self.recording_hotkey,
            &self.typo.mono,
        );
        self.hits.push(SettingsHitRect {
            id: SettingsHit::HotkeyRecorder,
            rect: hk_rect,
        });
        if let Some(ref err) = self.hotkey_error {
            self.gfx.draw_text(
                rt,
                err,
                &self.typo.caption,
                rect_f(x + 16.0, y + 36.0, w - 32.0, 16.0),
                color_f(colors::STATUS_DANGER),
            );
        }

        // Row 2: Auto-launch toggle
        self.paint_toggle_row(
            rt,
            x,
            y + 56.0,
            w,
            "开机自动启动 CutTool",
            self.draft.auto_launch,
            SettingsHit::ToggleAutoLaunch,
        );

        // Row 3: Show tray toggle
        self.paint_toggle_row(
            rt,
            x,
            y + 92.0,
            w,
            "显示系统托盘图标",
            self.draft.show_tray,
            SettingsHit::ToggleShowTray,
        );

        // Row 4: Save Directory (native EDIT at y + 148 + 4)
        self.gfx.draw_text(
            rt,
            "默认截图保存目录",
            &self.typo.caption,
            rect_f(x + 16.0, y + 126.0, 180.0, 18.0),
            color_f(colors::TEXT_SECONDARY),
        );
        let dir_box = rect_f(x + 14.0, y + 148.0, w - 112.0, 30.0);
        self.gfx.draw_surface_card(
            rt,
            dir_box,
            8.0,
            color_f(EDIT_SURFACE_COLOR),
            color_f(colors::BORDER_SPECULAR),
        );
        let browse_rect = rect_f(x + w - 90.0, y + 148.0, 74.0, 30.0);
        self.gfx.draw_pill_button(
            rt,
            browse_rect,
            "浏览…",
            Some(IconKind::Folder),
            PillButtonStyle::Subtle,
            self.hovered == Some(SettingsHit::BrowseSaveDir),
            self.pressed == Some(SettingsHit::BrowseSaveDir),
            false,
            &self.typo.button,
        );
        self.hits.push(SettingsHitRect {
            id: SettingsHit::BrowseSaveDir,
            rect: browse_rect,
        });

        // Row 5: Image format
        self.gfx.draw_text(
            rt,
            "截图导出格式",
            &self.typo.body,
            rect_f(x + 16.0, y + 190.0, 160.0, 28.0),
            color_f(colors::TEXT_PRIMARY),
        );
        let fmt_rect = rect_f(x + w - 196.0, y + 190.0, 180.0, 28.0);
        let fmt_active = match self.draft.image_format {
            ImageFormat::Png => 0,
            ImageFormat::Jpg => 1,
        };
        let fmt_hover = match self.hovered {
            Some(SettingsHit::ImageFormatSeg(i)) => Some(i),
            _ => None,
        };
        for (i, r) in self
            .gfx
            .draw_segmented_control(
                rt,
                fmt_rect,
                &["PNG 无损", "JPG 压缩"],
                fmt_active,
                fmt_hover,
                &self.typo.badge_center,
            )
            .into_iter()
            .enumerate()
        {
            self.hits.push(SettingsHitRect {
                id: SettingsHit::ImageFormatSeg(i),
                rect: r,
            });
        }

        y += card1_h + 14.0;

        // Card 2: Result Window & Auto-Copy + AI Idle TTL
        let card2_h = 224.0;
        self.gfx.draw_surface_card(
            rt,
            rect_f(x, y, w, card2_h),
            12.0,
            color_f(colors::SURFACE_CARD),
            color_f(colors::BORDER_SPECULAR),
        );

        self.paint_toggle_row(
            rt,
            x,
            y + 12.0,
            w,
            "启用文字结果窗口（关闭后翻译静默复制）",
            self.draft.show_translate_window,
            SettingsHit::ToggleShowTranslateWin,
        );
        self.paint_toggle_row(
            rt,
            x,
            y + 50.0,
            w,
            "OCR 识别完成后自动复制原文",
            self.draft.ocr_auto_copy,
            SettingsHit::ToggleOcrAutoCopy,
        );
        self.paint_toggle_row(
            rt,
            x,
            y + 88.0,
            w,
            "保存截图时自动复制到剪贴板",
            self.draft.auto_copy_on_save,
            SettingsHit::ToggleAutoCopyOnSave,
        );

        // Translate auto copy mode
        self.gfx.draw_text(
            rt,
            "翻译后自动复制",
            &self.typo.body,
            rect_f(x + 16.0, y + 130.0, 150.0, 28.0),
            color_f(colors::TEXT_PRIMARY),
        );
        let tac_rect = rect_f(x + w - 236.0, y + 130.0, 220.0, 28.0);
        let tac_active = match self.draft.translate_auto_copy_mode {
            TranslateAutoCopyMode::TranslatedText => 0,
            TranslateAutoCopyMode::OriginalImage => 1,
            TranslateAutoCopyMode::None => 2,
        };
        let tac_hover = match self.hovered {
            Some(SettingsHit::TranslateAutoCopySeg(i)) => Some(i),
            _ => None,
        };
        for (i, r) in self
            .gfx
            .draw_segmented_control(
                rt,
                tac_rect,
                &["译文", "原图", "不复制"],
                tac_active,
                tac_hover,
                &self.typo.badge_center,
            )
            .into_iter()
            .enumerate()
        {
            self.hits.push(SettingsHitRect {
                id: SettingsHit::TranslateAutoCopySeg(i),
                rect: r,
            });
        }

        // AI Worker Idle TTL
        self.gfx.draw_text(
            rt,
            "AI 引擎闲置退出时长",
            &self.typo.body,
            rect_f(x + 16.0, y + 174.0, 160.0, 28.0),
            color_f(colors::TEXT_PRIMARY),
        );
        let ttl_rect = rect_f(x + w - 296.0, y + 174.0, 280.0, 28.0);
        let ttl_active = match self.draft.ai_idle_ttl_secs {
            0 => 0,
            1..=75 => 1,
            _ => 2,
        };
        let ttl_hover = match self.hovered {
            Some(SettingsHit::IdleTtlSeg(i)) => Some(i),
            _ => None,
        };
        for (i, r) in self
            .gfx
            .draw_segmented_control(
                rt,
                ttl_rect,
                &["0 秒 零残留", "45 秒 推荐", "120 秒"],
                ttl_active,
                ttl_hover,
                &self.typo.badge_center,
            )
            .into_iter()
            .enumerate()
        {
            self.hits.push(SettingsHitRect {
                id: SettingsHit::IdleTtlSeg(i),
                rect: r,
            });
        }

        y + card2_h - y0 + 24.0
    }

    fn paint_ocr_tab(&mut self, rt: &ID2D1RenderTarget, x: f32, y0: f32, w: f32) -> f32 {
        let mut y = y0;

        self.gfx.draw_text(
            rt,
            "本地 OCR 识别引擎",
            &self.typo.section,
            rect_f(x, y, w, 24.0),
            color_f(colors::TEXT_PRIMARY),
        );
        y += 28.0;

        let modes = [
            (
                OcrMode::MobileCpu,
                "PP-OCRv5 Mobile · 7940HX CPU 推荐",
                "超轻量 ~21 MB · 0 MB 显存 · 约 30ms 中英日混排高精度识别",
                "CPU 极速",
            ),
            (
                OcrMode::ServerGpu,
                "PP-OCRv5 Server · RTX 4060 GPU",
                "旗舰精度 ~171 MB · DirectML GPU 加速 · 复杂密集排版 / 小字最优",
                "GPU 旗舰",
            ),
            (
                OcrMode::WinRtFallback,
                "WinRT 系统兜底",
                "零下载 · 直接调用 Windows 内置 OCR 引擎（离线可用）",
                "免模型",
            ),
        ];

        for (i, (mode, title, desc, tag)) in modes.into_iter().enumerate() {
            let active = self.draft.ocr_mode == mode;
            let hovered = self.hovered == Some(SettingsHit::OcrModeCard(i));
            let r = rect_f(x, y, w, 62.0);
            let fill = if active {
                color_f_alpha(colors::ACCENT_FOCUS, 0.12)
            } else if hovered {
                color_f(colors::SURFACE_HOVER)
            } else {
                color_f(colors::SURFACE_CARD)
            };
            let border = if active {
                color_f_alpha(colors::ACCENT_FOCUS, 0.55)
            } else {
                color_f(colors::BORDER_SPECULAR)
            };
            self.gfx.draw_surface_card(rt, r, 10.0, fill, border);

            // Radio indicator
            let dot_r = rect_f(x + 14.0, y + 23.0, 14.0, 14.0);
            self.gfx.draw_surface_card(
                rt,
                dot_r,
                7.0,
                if active {
                    color_f(colors::ACCENT_FOCUS)
                } else {
                    color_f_alpha(colors::SURFACE_HOVER, 0.8)
                },
                if active {
                    color_f(colors::ACCENT_FOCUS)
                } else {
                    color_f(colors::BORDER_SPECULAR)
                },
            );

            self.gfx.draw_text(
                rt,
                title,
                &self.typo.section,
                rect_f(x + 38.0, y + 10.0, w - 124.0, 22.0),
                if active {
                    color_f(colors::ACCENT_FOCUS)
                } else {
                    color_f(colors::TEXT_PRIMARY)
                },
            );
            self.gfx.draw_text(
                rt,
                desc,
                &self.typo.caption,
                rect_f(x + 38.0, y + 34.0, w - 54.0, 18.0),
                color_f(colors::TEXT_SECONDARY),
            );
            let tag_r = rect_f(x + w - 76.0, y + 12.0, 62.0, 20.0);
            self.gfx.draw_surface_card(
                rt,
                tag_r,
                6.0,
                color_f_alpha(colors::SURFACE_ACTIVE, 0.8),
                color_f(colors::BORDER_SPECULAR),
            );
            self.gfx.draw_text(
                rt,
                tag,
                &self.typo.button,
                tag_r,
                color_f(colors::TEXT_SECONDARY),
            );

            self.hits.push(SettingsHitRect {
                id: SettingsHit::OcrModeCard(i),
                rect: r,
            });
            y += 70.0;
        }

        // Cloud VLM Escalation Card (top starts at y0 + 244.0 to match layout_child_edits!)
        let vlm_top = y0 + 244.0;
        let is_custom = matches!(self.draft.vlm_escalation.proxy_mode, ProxyMode::Custom(_));
        let vlm_h = if is_custom { 244.0 } else { 206.0 };
        self.gfx.draw_surface_card(
            rt,
            rect_f(x, vlm_top, w, vlm_h),
            12.0,
            color_f(colors::SURFACE_CARD),
            color_f(colors::BORDER_SPECULAR),
        );

        self.paint_toggle_row(
            rt,
            x,
            vlm_top + 10.0,
            w,
            "云端 VLM 一键精修（复杂公式 / 手写 / 表格）",
            self.draft.vlm_escalation.enabled,
            SettingsHit::ToggleVlmEnabled,
        );

        let input_x = x + 112.0;
        let input_w = (w - 130.0).max(140.0);

        self.paint_edit_row_chrome(rt, x, vlm_top + 44.0, "Base URL", input_x, input_w);
        self.paint_edit_row_chrome(
            rt,
            x,
            vlm_top + 82.0,
            "API Key",
            input_x,
            (input_w - 38.0).max(100.0),
        );
        let eye_r = rect_f(input_x + input_w - 32.0, vlm_top + 82.0, 32.0, 30.0);
        self.gfx.draw_pill_button(
            rt,
            eye_r,
            "",
            Some(IconKind::Eye),
            PillButtonStyle::Subtle,
            self.hovered == Some(SettingsHit::ToggleVlmKeyReveal),
            self.pressed == Some(SettingsHit::ToggleVlmKeyReveal),
            self.vlm_key_revealed,
            &self.typo.button,
        );
        self.hits.push(SettingsHitRect {
            id: SettingsHit::ToggleVlmKeyReveal,
            rect: eye_r,
        });

        self.paint_edit_row_chrome(rt, x, vlm_top + 120.0, "Model", input_x, input_w);

        self.gfx.draw_text(
            rt,
            "代理策略",
            &self.typo.body,
            rect_f(x + 16.0, vlm_top + 160.0, 90.0, 28.0),
            color_f(colors::TEXT_SECONDARY),
        );
        let proxy_seg = rect_f(input_x, vlm_top + 160.0, 240.0, 28.0);
        let p_active = match self.draft.vlm_escalation.proxy_mode {
            ProxyMode::System => 0,
            ProxyMode::Direct => 1,
            ProxyMode::Custom(_) => 2,
        };
        let p_hover = match self.hovered {
            Some(SettingsHit::VlmProxySeg(i)) => Some(i),
            _ => None,
        };
        for (i, r) in self
            .gfx
            .draw_segmented_control(
                rt,
                proxy_seg,
                &["系统代理", "直连", "自定义"],
                p_active,
                p_hover,
                &self.typo.badge_center,
            )
            .into_iter()
            .enumerate()
        {
            self.hits.push(SettingsHitRect {
                id: SettingsHit::VlmProxySeg(i),
                rect: r,
            });
        }

        if is_custom {
            self.paint_edit_row_chrome(rt, x, vlm_top + 194.0, "自定义代理", input_x, input_w);
        }

        vlm_top + vlm_h - y0 + 24.0
    }

    fn paint_translation_tab(&mut self, rt: &ID2D1RenderTarget, x: f32, y0: f32, w: f32) -> f32 {
        // Section 1: Engine & Default Language Pair
        self.gfx.draw_surface_card(
            rt,
            rect_f(x, y0, w, 108.0),
            12.0,
            color_f(colors::SURFACE_CARD),
            color_f(colors::BORDER_SPECULAR),
        );
        self.gfx.draw_text(
            rt,
            "默认翻译引擎",
            &self.typo.section,
            rect_f(x + 16.0, y0 + 14.0, 120.0, 28.0),
            color_f(colors::TEXT_PRIMARY),
        );
        let eng_rect = rect_f(x + 136.0, y0 + 14.0, (w - 152.0).min(340.0), 28.0);
        let eng_active = match self.draft.default_translate_engine {
            TranslateEngine::CloudStream => 0,
            TranslateEngine::LocalGpu => 1,
        };
        let eng_hover = match self.hovered {
            Some(SettingsHit::TranslateEngineSeg(i)) => Some(i),
            _ => None,
        };
        for (i, r) in self
            .gfx
            .draw_segmented_control(
                rt,
                eng_rect,
                &["云端流式 API", "本地 RTX 4060 离线 HY-MT"],
                eng_active,
                eng_hover,
                &self.typo.badge_center,
            )
            .into_iter()
            .enumerate()
        {
            self.hits.push(SettingsHitRect {
                id: SettingsHit::TranslateEngineSeg(i),
                rect: r,
            });
        }

        // Quick Language Pairs
        self.gfx.draw_text(
            rt,
            "默认语言方向",
            &self.typo.body,
            rect_f(x + 16.0, y0 + 62.0, 110.0, 28.0),
            color_f(colors::TEXT_SECONDARY),
        );
        let mut lx = x + 136.0;
        for (i, &(from, to)) in QUICK_LANG_PAIRS.iter().enumerate() {
            let active = self.draft.translate_from.eq_ignore_ascii_case(from)
                && self.draft.translate_to.eq_ignore_ascii_case(to);
            let bw = 78.0;
            if lx + bw > x + w - 8.0 {
                break;
            }
            let r = rect_f(lx, y0 + 62.0, bw, 28.0);
            self.gfx.draw_pill_button(
                rt,
                r,
                &format_lang_pair(from, to),
                None,
                PillButtonStyle::Subtle,
                self.hovered == Some(SettingsHit::LangPairPill(i)),
                self.pressed == Some(SettingsHit::LangPairPill(i)),
                active,
                &self.typo.badge_center,
            );
            self.hits.push(SettingsHitRect {
                id: SettingsHit::LangPairPill(i),
                rect: r,
            });
            lx += bw + 6.0;
        }

        // Section 2: 6 Preset Provider Pills (2 rows of 3)
        let pills_y = y0 + 122.0;
        self.gfx.draw_text(
            rt,
            "云端翻译服务商（选择即设为默认）",
            &self.typo.section,
            rect_f(x, pills_y, w, 22.0),
            color_f(colors::TEXT_PRIMARY),
        );
        let pill_w = ((w - 16.0) / 3.0).max(110.0);
        for (i, &(id, label)) in PROVIDER_PRESET_UI.iter().enumerate() {
            let row = i / 3;
            let col = i % 3;
            let px = x + (col as f32) * (pill_w + 8.0);
            let py = pills_y + 26.0 + (row as f32) * 34.0;
            let r = rect_f(px, py, pill_w, 28.0);
            let active = self.editing_provider_id == id;
            let has_key = self
                .draft
                .provider_by_id(id)
                .map(|p| !p.api_key.trim().is_empty())
                .unwrap_or(false);
            let display = if has_key {
                format!("{label} ✓")
            } else {
                label.to_string()
            };
            self.gfx.draw_pill_button(
                rt,
                r,
                &display,
                None,
                PillButtonStyle::Subtle,
                self.hovered == Some(SettingsHit::ProviderPill(i)),
                self.pressed == Some(SettingsHit::ProviderPill(i)),
                active,
                &self.typo.button,
            );
            self.hits.push(SettingsHitRect {
                id: SettingsHit::ProviderPill(i),
                rect: r,
            });
        }

        // Section 3: Active Provider Configuration Card (y0 + 216.0 matches layout_child_edits!)
        let card_top = y0 + 216.0;
        let provider_snap = self
            .draft
            .provider_by_id(&self.editing_provider_id)
            .cloned();
        let kind = provider_snap
            .as_ref()
            .map(|p| p.kind)
            .unwrap_or(TranslateProviderKind::OpenAiCompatible);
        let proxy_mode = provider_snap
            .as_ref()
            .map(|p| p.proxy_mode.clone())
            .unwrap_or(ProxyMode::System);
        let prov_title = provider_snap
            .as_ref()
            .map(|p| p.display_name.clone())
            .unwrap_or_else(|| self.editing_provider_id.clone());
        let is_custom_proxy = matches!(proxy_mode, ProxyMode::Custom(_));

        let extra_rows = match kind {
            TranslateProviderKind::OpenAiCompatible => 3, // key, url, model
            TranslateProviderKind::DeepL => 2,            // key, url
            TranslateProviderKind::TencentTmt => 4,       // key, secret, url, region
        } + 1 // proxy seg
            + usize::from(is_custom_proxy);

        let has_err_feedback = self
            .test_feedback
            .as_ref()
            .map(|f| !f.success && !self.test_in_progress)
            .unwrap_or(false);
        let card_h = 44.0 + (extra_rows as f32) * 38.0 + if has_err_feedback { 96.0 } else { 52.0 };
        self.gfx.draw_surface_card(
            rt,
            rect_f(x, card_top, w, card_h),
            12.0,
            color_f(colors::SURFACE_CARD),
            color_f(colors::BORDER_SPECULAR),
        );

        self.gfx.draw_text(
            rt,
            &format!("服务商配置 · {prov_title}"),
            &self.typo.section,
            rect_f(x + 16.0, card_top + 12.0, w - 32.0, 22.0),
            color_f(colors::ACCENT_FOCUS),
        );

        let input_x = x + 124.0;
        let input_w = (w - 142.0).max(140.0);
        let mut row_y = card_top + 44.0;

        let key_label = if kind == TranslateProviderKind::TencentTmt {
            "SecretId / Key"
        } else {
            "API Key"
        };
        self.paint_edit_row_chrome(
            rt,
            x,
            row_y,
            key_label,
            input_x,
            (input_w - 38.0).max(100.0),
        );
        let eye_r = rect_f(input_x + input_w - 32.0, row_y, 32.0, 30.0);
        self.gfx.draw_pill_button(
            rt,
            eye_r,
            "",
            Some(IconKind::Eye),
            PillButtonStyle::Subtle,
            self.hovered == Some(SettingsHit::ToggleProvKeyReveal),
            self.pressed == Some(SettingsHit::ToggleProvKeyReveal),
            self.prov_key_revealed,
            &self.typo.button,
        );
        self.hits.push(SettingsHitRect {
            id: SettingsHit::ToggleProvKeyReveal,
            rect: eye_r,
        });
        row_y += 38.0;

        if kind == TranslateProviderKind::TencentTmt {
            self.paint_edit_row_chrome(rt, x, row_y, "SecretKey", input_x, input_w);
            row_y += 38.0;
        }

        self.paint_edit_row_chrome(rt, x, row_y, "Base URL", input_x, input_w);
        row_y += 38.0;

        if kind == TranslateProviderKind::OpenAiCompatible {
            self.paint_edit_row_chrome(rt, x, row_y, "Model", input_x, input_w);
            row_y += 38.0;
        } else if kind == TranslateProviderKind::TencentTmt {
            self.paint_edit_row_chrome(rt, x, row_y, "Region", input_x, input_w);
            row_y += 38.0;
        }

        // Per-provider ProxyMode
        self.gfx.draw_text(
            rt,
            "代理模式",
            &self.typo.body,
            rect_f(x + 16.0, row_y, 100.0, 28.0),
            color_f(colors::TEXT_SECONDARY),
        );
        let p_rect = rect_f(input_x, row_y, 240.0, 28.0);
        let p_active = match proxy_mode {
            ProxyMode::Direct => 0,
            ProxyMode::System => 1,
            ProxyMode::Custom(_) => 2,
        };
        let p_hover = match self.hovered {
            Some(SettingsHit::ProvProxySeg(i)) => Some(i),
            _ => None,
        };
        for (i, r) in self
            .gfx
            .draw_segmented_control(
                rt,
                p_rect,
                &["直连", "系统代理", "自定义"],
                p_active,
                p_hover,
                &self.typo.badge_center,
            )
            .into_iter()
            .enumerate()
        {
            self.hits.push(SettingsHitRect {
                id: SettingsHit::ProvProxySeg(i),
                rect: r,
            });
        }
        row_y += 38.0;

        if is_custom_proxy {
            self.paint_edit_row_chrome(rt, x, row_y, "代理地址", input_x, input_w);
            row_y += 38.0;
        }

        // Test connection button + live status feedback
        let test_btn = rect_f(x + 16.0, row_y + 6.0, 128.0, 30.0);
        self.gfx.draw_pill_button(
            rt,
            test_btn,
            if self.test_in_progress {
                "测试中…"
            } else {
                "测试翻译连接"
            },
            Some(IconKind::Globe),
            PillButtonStyle::AccentTinted,
            self.hovered == Some(SettingsHit::TestTranslationBtn),
            self.pressed == Some(SettingsHit::TestTranslationBtn),
            self.test_in_progress,
            &self.typo.button,
        );
        self.hits.push(SettingsHitRect {
            id: SettingsHit::TestTranslationBtn,
            rect: test_btn,
        });

        if let Some(ref fb) = self.test_feedback {
            if !fb.success && !self.test_in_progress {
                // Full-width wrapped error box beneath the test button so HTTP 401/403/network
                // details are completely readable instead of getting truncated on a single line.
                let err_box = rect_f(x + 16.0, row_y + 42.0, w - 32.0, 44.0);
                self.gfx.draw_surface_card(
                    rt,
                    err_box,
                    8.0,
                    color_f_alpha(colors::STATUS_DANGER, 0.12),
                    color_f_alpha(colors::STATUS_DANGER, 0.42),
                );
                self.gfx.draw_text(
                    rt,
                    &fb.message,
                    &self.typo.caption,
                    rect_f(
                        err_box.left + 10.0,
                        err_box.top + 4.0,
                        err_box.right - err_box.left - 20.0,
                        36.0,
                    ),
                    color_f(colors::STATUS_DANGER),
                );
            } else {
                let color = if self.test_in_progress {
                    colors::ACCENT_FOCUS
                } else {
                    colors::STATUS_SUCCESS
                };
                self.gfx.draw_text(
                    rt,
                    &fb.message,
                    &self.typo.caption,
                    rect_f(x + 154.0, row_y + 6.0, w - 170.0, 30.0),
                    color_f(color),
                );
            }
        }

        card_top + card_h - y0 + 24.0
    }

    fn paint_models_tab(&mut self, rt: &ID2D1RenderTarget, x: f32, y0: f32, w: f32) -> f32 {
        let mut y = y0;

        // Top summary + quick action bar
        self.gfx.draw_text(
            rt,
            "离线 AI 模型管理",
            &self.typo.section,
            rect_f(x, y, 180.0, 28.0),
            color_f(colors::TEXT_PRIMARY),
        );

        let bundle_rect = rect_f(x + w - 274.0, y, 192.0, 28.0);
        self.gfx.draw_pill_button(
            rt,
            bundle_rect,
            "一键安装本地离线翻译套件",
            Some(IconKind::Download),
            PillButtonStyle::AccentTinted,
            self.hovered == Some(SettingsHit::InstallLocalBundleBtn),
            self.pressed == Some(SettingsHit::InstallLocalBundleBtn),
            false,
            &self.typo.badge_center,
        );
        self.hits.push(SettingsHitRect {
            id: SettingsHit::InstallLocalBundleBtn,
            rect: bundle_rect,
        });

        let refresh_rect = rect_f(x + w - 74.0, y, 74.0, 28.0);
        self.gfx.draw_pill_button(
            rt,
            refresh_rect,
            "刷新",
            Some(IconKind::Retry),
            PillButtonStyle::Subtle,
            self.hovered == Some(SettingsHit::RefreshModelsBtn),
            self.pressed == Some(SettingsHit::RefreshModelsBtn),
            false,
            &self.typo.badge_center,
        );
        self.hits.push(SettingsHitRect {
            id: SettingsHit::RefreshModelsBtn,
            rect: refresh_rect,
        });

        y += 38.0;

        for (i, spec) in all_models().iter().enumerate() {
            let state = self.model_states.iter().find(|s| s.model_id == spec.id);
            let dl = self.downloads.get(spec.id);
            let card_h = if dl.is_some() { 104.0 } else { 88.0 };
            let r = rect_f(x, y, w, card_h);

            self.gfx.draw_surface_card(
                rt,
                r,
                10.0,
                color_f(colors::SURFACE_CARD),
                if dl.is_some() {
                    color_f_alpha(colors::ACCENT_FOCUS, 0.45)
                } else {
                    color_f(colors::BORDER_SPECULAR)
                },
            );

            self.gfx.draw_text(
                rt,
                spec.display_name,
                &self.typo.section,
                rect_f(x + 14.0, y + 10.0, w - 210.0, 22.0),
                color_f(colors::TEXT_PRIMARY),
            );

            let meta = format!(
                "{} · 后端 {} · 约 {}",
                format_bytes(spec.total_expected_bytes()),
                spec.recommended_ep.to_uppercase(),
                if spec.approx_vram_mb > 0 {
                    format!("{} MB VRAM", spec.approx_vram_mb)
                } else {
                    format!("{} MB RAM", spec.approx_ram_mb)
                }
            );
            self.gfx.draw_text(
                rt,
                &meta,
                &self.typo.caption,
                rect_f(x + 14.0, y + 34.0, w - 120.0, 18.0),
                color_f(colors::TEXT_MUTED),
            );
            self.gfx.draw_text(
                rt,
                spec.description,
                &self.typo.caption,
                rect_f(x + 14.0, y + 54.0, w - 120.0, 18.0),
                color_f(colors::TEXT_SECONDARY),
            );

            // Status badge
            let (status_label, status_color) = if let Some(d) = dl {
                let pct = d
                    .total
                    .filter(|&t| t > 0)
                    .map(|t| ((d.downloaded as f64 / t as f64) * 100.0).min(100.0))
                    .unwrap_or(0.0);
                let lbl = match d.status {
                    DownloadStatus::Queued => "排队中…".to_string(),
                    DownloadStatus::Verifying => "校验 SHA-256…".to_string(),
                    _ => format!("下载中 {pct:.0}%"),
                };
                (lbl, colors::ACCENT_FOCUS)
            } else {
                match state
                    .map(|s| s.status)
                    .unwrap_or(InstallStatus::NotInstalled)
                {
                    InstallStatus::Installed => ("已安装".to_string(), colors::STATUS_SUCCESS),
                    InstallStatus::PartiallyInstalled => {
                        ("未完成".to_string(), colors::STATUS_WARNING)
                    }
                    InstallStatus::Corrupted => ("文件损坏".to_string(), colors::STATUS_DANGER),
                    InstallStatus::NotInstalled => ("未安装".to_string(), colors::TEXT_MUTED),
                }
            };

            let badge_r = rect_f(x + w - 196.0, y + 10.0, 96.0, 22.0);
            self.gfx.draw_status_badge(
                rt,
                badge_r,
                &status_label,
                status_color,
                1.0,
                &self.typo.badge,
            );

            // Action button (`下载` / `取消` / `删除`)
            let is_installed = state
                .map(|s| s.status == InstallStatus::Installed)
                .unwrap_or(false);
            let (btn_lbl, btn_icon, btn_style) = if dl.is_some() {
                ("取消", IconKind::Cancel, PillButtonStyle::Danger)
            } else if is_installed {
                ("删除", IconKind::Trash, PillButtonStyle::Danger)
            } else {
                ("下载", IconKind::Download, PillButtonStyle::AccentTinted)
            };
            let btn_r = rect_f(x + w - 92.0, y + 10.0, 78.0, 28.0);
            self.gfx.draw_pill_button(
                rt,
                btn_r,
                btn_lbl,
                Some(btn_icon),
                btn_style,
                self.hovered == Some(SettingsHit::ModelActionBtn(i)),
                self.pressed == Some(SettingsHit::ModelActionBtn(i)),
                false,
                &self.typo.button,
            );
            self.hits.push(SettingsHitRect {
                id: SettingsHit::ModelActionBtn(i),
                rect: btn_r,
            });

            // Live progress bar when downloading
            if let Some(d) = dl {
                let frac = d
                    .total
                    .filter(|&t| t > 0)
                    .map(|t| (d.downloaded as f32) / (t as f32));
                let phase = (self.pulse_tick as f32) * 0.08;
                let bar_r = rect_f(x + 14.0, y + 80.0, w - 150.0, 8.0);
                self.gfx.draw_progress_bar(rt, bar_r, frac, phase);

                let bytes_lbl = match d.total {
                    Some(t) if t > 0 => {
                        format!("{} / {}", format_bytes(d.downloaded), format_bytes(t))
                    }
                    _ => format_bytes(d.downloaded),
                };
                self.gfx.draw_text(
                    rt,
                    &bytes_lbl,
                    &self.typo.caption,
                    rect_f(x + w - 130.0, y + 74.0, 118.0, 18.0),
                    color_f(colors::TEXT_SECONDARY),
                );
            }

            y += card_h + 10.0;
        }

        y - y0 + 24.0
    }

    fn paint_about_tab(&mut self, rt: &ID2D1RenderTarget, x: f32, y0: f32, w: f32) -> f32 {
        let mut y = y0;

        // Architecture Card
        self.gfx.draw_surface_card(
            rt,
            rect_f(x, y, w, 134.0),
            12.0,
            color_f(colors::SURFACE_CARD),
            color_f(colors::BORDER_SPECULAR),
        );
        self.gfx.draw_text(
            rt,
            "CutTool v3.0.0 · Rust Native 零闲置内存架构",
            &self.typo.title,
            rect_f(x + 16.0, y + 14.0, w - 32.0, 24.0),
            color_f(colors::ACCENT_FOCUS),
        );
        let arch_lines = [
            "• cuttool.exe — 纯 Win32 托盘常驻进程（~2 MB 物理内存，零 GPU / Zero GC）",
            "• cuttool-ui.exe — Direct2D / DXGI / Win11 Acrylic 界面宿主（关闭即退出，0 MB 残留）",
            "• cuttool-ai.exe — 按需拉起 PP-OCRv5 + 流式翻译 / HY-MT 本地 GPU（闲置自动释放显存）",
        ];
        for (idx, line) in arch_lines.iter().enumerate() {
            self.gfx.draw_text(
                rt,
                line,
                &self.typo.caption,
                rect_f(x + 16.0, y + 48.0 + (idx as f32) * 24.0, w - 32.0, 20.0),
                color_f(colors::TEXT_SECONDARY),
            );
        }
        y += 148.0;

        // Hotkey Cheatsheet Card
        self.gfx.draw_surface_card(
            rt,
            rect_f(x, y, w, 146.0),
            12.0,
            color_f(colors::SURFACE_CARD),
            color_f(colors::BORDER_SPECULAR),
        );
        self.gfx.draw_text(
            rt,
            "截图快捷键速查",
            &self.typo.section,
            rect_f(x + 16.0, y + 12.0, w - 32.0, 22.0),
            color_f(colors::TEXT_PRIMARY),
        );
        let shortcuts = [
            ("Enter / Ctrl+C", "复制截图到剪贴板"),
            ("P", "贴图置顶（滚轮缩放 / Ctrl+滚轮透明度）"),
            ("O / T", "立即 OCR 识别 / 流式翻译与原位译图"),
            ("Ctrl+S / C", "快速保存截图 / 复制放大镜十六进制色值"),
            ("方向键 / Esc", "1px 微调选区（Shift 10px）/ 退出截图"),
        ];
        for (idx, (k, desc)) in shortcuts.iter().enumerate() {
            let ry = y + 40.0 + (idx as f32) * 20.0;
            self.gfx.draw_text(
                rt,
                k,
                &self.typo.badge,
                rect_f(x + 16.0, ry, 128.0, 18.0),
                color_f(colors::ACCENT_FOCUS),
            );
            self.gfx.draw_text(
                rt,
                desc,
                &self.typo.caption,
                rect_f(x + 148.0, ry, w - 164.0, 18.0),
                color_f(colors::TEXT_SECONDARY),
            );
        }
        y += 160.0;

        // Quick directory link buttons
        let bw = 136.0;
        let links = [
            (SettingsHit::OpenConfigDirBtn, "打开配置目录"),
            (SettingsHit::OpenModelsDirBtn, "打开模型目录"),
            (SettingsHit::OpenSaveDirBtn, "打开截图目录"),
        ];
        for (i, (id, label)) in links.into_iter().enumerate() {
            let r = rect_f(x + (i as f32) * (bw + 10.0), y, bw, 32.0);
            self.gfx.draw_pill_button(
                rt,
                r,
                label,
                Some(IconKind::Folder),
                PillButtonStyle::Subtle,
                self.hovered == Some(id),
                self.pressed == Some(id),
                false,
                &self.typo.button,
            );
            self.hits.push(SettingsHitRect { id, rect: r });
        }

        y + 52.0 - y0
    }

    fn paint_toggle_row(
        &mut self,
        rt: &ID2D1RenderTarget,
        card_x: f32,
        row_y: f32,
        card_w: f32,
        label: &str,
        value: bool,
        id: SettingsHit,
    ) {
        self.gfx.draw_text(
            rt,
            label,
            &self.typo.body,
            rect_f(card_x + 16.0, row_y, card_w - 86.0, 26.0),
            color_f(colors::TEXT_PRIMARY),
        );
        let toggle_rect = self.gfx.draw_toggle_switch(
            rt,
            card_x + card_w - 56.0,
            row_y + 2.0,
            value,
            self.hovered == Some(id),
        );
        self.hits.push(SettingsHitRect {
            id,
            rect: toggle_rect,
        });
    }

    fn paint_edit_row_chrome(
        &self,
        rt: &ID2D1RenderTarget,
        card_x: f32,
        row_y: f32,
        label: &str,
        input_x: f32,
        input_w: f32,
    ) {
        self.gfx.draw_text(
            rt,
            label,
            &self.typo.body,
            rect_f(card_x + 16.0, row_y, input_x - card_x - 24.0, 30.0),
            color_f(colors::TEXT_SECONDARY),
        );
        self.gfx.draw_surface_card(
            rt,
            rect_f(input_x - 2.0, row_y, input_w + 4.0, 30.0),
            DARK_FROSTED_GLASS.metrics.button_radius,
            color_f(EDIT_SURFACE_COLOR),
            color_f(colors::BORDER_SPECULAR),
        );
    }
}

unsafe extern "system" fn settings_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // Handle WM_NCCALCSIZE before GWLP_USERDATA is initialized so CreateWindowExW strips
    // the standard Win32 non-client border on the very first frame.
    if msg == WM_NCCALCSIZE {
        if wparam.0 != 0 {
            return LRESULT(0);
        }
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    if msg == WM_NCACTIVATE {
        // Prevent DefWindowProcW from painting a thick legacy white WS_THICKFRAME
        // border when the borderless Acrylic window loses or regains focus.
        let _ = InvalidateRect(Some(hwnd), None, false);
        return LRESULT(1);
    }
    if msg == WM_NCPAINT {
        return LRESULT(0);
    }

    if msg == WM_CREATE {
        let cs = &*(lparam.0 as *const CREATESTRUCTW);
        let state_ptr = cs.lpCreateParams as *mut SettingsState;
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
            state.edit_font = OwnedGdiFont::create(12.5, state.dpi, false, false);
            let font = state.edit_font.handle();
            let dpi = state.dpi;

            let mk = |id: usize, password: bool, cue: &str| {
                create_dark_edit_control(
                    hwnd,
                    font,
                    dpi,
                    DarkEditOptions {
                        control_id: id,
                        multiline: false,
                        read_only: false,
                        password,
                        vscroll: false,
                        cue_banner: Some(cue),
                    },
                )
                .unwrap_or(HWND(std::ptr::null_mut()))
            };

            state.edits = SettingsEdits {
                save_dir: mk(EDIT_ID_SAVE_DIR, false, "选择截图保存目录…"),
                vlm_url: mk(
                    EDIT_ID_VLM_URL,
                    false,
                    "https://dashscope.aliyuncs.com/compatible-mode/v1",
                ),
                vlm_key: mk(EDIT_ID_VLM_KEY, true, "输入云端 VLM API Key"),
                vlm_model: mk(EDIT_ID_VLM_MODEL, false, "qwen-vl-max / gpt-4o"),
                vlm_proxy: mk(EDIT_ID_VLM_PROXY, false, "http://127.0.0.1:7897"),
                prov_key: mk(EDIT_ID_PROV_KEY, true, "输入 API Key"),
                prov_secret: mk(EDIT_ID_PROV_SECRET, true, "输入 SecretKey (可选)"),
                prov_url: mk(EDIT_ID_PROV_URL, false, "https://api.example.com/v1"),
                prov_model: mk(EDIT_ID_PROV_MODEL, false, "qwen-mt-flash"),
                prov_region: mk(EDIT_ID_PROV_REGION, false, "ap-beijing"),
                prov_proxy: mk(EDIT_ID_PROV_PROXY, false, "http://127.0.0.1:7897"),
            };

            state.load_edits_from_draft();
            state.layout_child_edits();
        }
        return LRESULT(0);
    }

    let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut SettingsState;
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
            mmi.ptMinTrackSize.x = scale_i32(680.0, state.dpi);
            mmi.ptMinTrackSize.y = scale_i32(520.0, state.dpi);
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_CTLCOLOREDIT | WM_CTLCOLORSTATIC => {
            let hdc = HDC(wparam.0 as *mut c_void);
            handle_ctlcolor_dark_edit(
                hdc,
                EDIT_SURFACE_COLOR,
                colors::TEXT_PRIMARY,
                state.edit_bg_brush.handle(),
            )
        }
        WM_SIZE => {
            let (pw, ph) = client_size(hwnd);
            if let Some(ref mut surface) = state.surface {
                let _ = surface.ensure_size(pw, ph, state.dpi);
            }
            state.scroll_y = state.scroll_y.clamp(0.0, state.max_scroll());
            state.layout_child_edits();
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
            state.layout_child_edits();
            state.invalidate();
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) as i16) as f32;
            let max_s = state.max_scroll();
            if max_s > 0.0 {
                state.scroll_y = (state.scroll_y - delta * 0.35).clamp(0.0, max_s);
                state.layout_child_edits();
                state.invalidate();
            }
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
            let next = state.hit_test(x_dip, y_dip);
            if next != state.hovered {
                state.hovered = next;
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
                let cur_id = if state.hovered.is_some() {
                    IDC_HAND
                } else {
                    IDC_ARROW
                };
                if let Ok(cur) = LoadCursorW(None, cur_id) {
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
            if hit.is_some() {
                let _ = SetCapture(hwnd);
            }
            state.invalidate();
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let _ = ReleaseCapture();
            let x_dip = to_dip((lparam.0 & 0xFFFF) as i16 as i32, state.dpi);
            let y_dip = to_dip(((lparam.0 >> 16) & 0xFFFF) as i16 as i32, state.dpi);
            let was_pressed = state.pressed.take();
            if let Some(hit) = was_pressed {
                if state.hit_test(x_dip, y_dip) == Some(hit) {
                    state.handle_click(hit);
                }
            }
            state.invalidate();
            LRESULT(0)
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            let vk_code = wparam.0 as u32;
            if state.recording_hotkey {
                if vk_code == VK_ESCAPE.0 as u32 {
                    state.recording_hotkey = false;
                    state.hotkey_error = None;
                    state.invalidate();
                    return LRESULT(0);
                }
                let mut mods = Modifiers::NONE;
                if (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0 {
                    mods |= Modifiers::CONTROL;
                }
                if (GetKeyState(VK_MENU.0 as i32) as u16 & 0x8000) != 0 {
                    mods |= Modifiers::ALT;
                }
                if (GetKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0 {
                    mods |= Modifiers::SHIFT;
                }
                if (GetKeyState(VK_LWIN.0 as i32) as u16 & 0x8000) != 0
                    || (GetKeyState(VK_RWIN.0 as i32) as u16 & 0x8000) != 0
                {
                    mods |= Modifiers::WIN;
                }

                match record_hotkey_from_vk(vk_code, mods) {
                    Ok(canonical) => {
                        state.draft.hotkey = canonical;
                        state.recording_hotkey = false;
                        state.hotkey_error = None;
                        state.invalidate();
                    }
                    Err(msg) if !msg.is_empty() => {
                        state.hotkey_error = Some(msg);
                        state.invalidate();
                    }
                    Err(_) => {}
                }
                return LRESULT(0);
            }

            if vk_code == vk::ESCAPE {
                let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                return LRESULT(0);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_TIMER => {
            match wparam.0 {
                TIMER_DOWNLOAD_PULSE => {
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
        WM_APP_SETTINGS_AI_EVENT | WM_APP_TEST_RESULT => {
            state.drain_queues();
            LRESULT(0)
        }
        WM_APP_SWITCH_TAB => {
            let tab = SettingsTab::from_index(wparam.0);
            state.switch_tab(tab);
            if lparam.0 != 0 {
                state.trigger_local_bundle_download();
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = KillTimer(Some(hwnd), TIMER_DOWNLOAD_PULSE);
            let _ = KillTimer(Some(hwnd), TIMER_TOAST_HIDE);
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_NCDESTROY => {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            let boxed = Box::from_raw(state_ptr);
            let on_action = Arc::clone(&boxed.on_action);
            drop(boxed);
            (on_action)(SettingsWindowAction::Closed);
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hotkey_recorder_validates_and_normalizes_combinations() {
        let recorded =
            record_hotkey_from_vk(vk::KEY_A, Modifiers::CONTROL | Modifiers::SHIFT).unwrap();
        assert_eq!(recorded, "Ctrl+Shift+A");

        let standalone_f1 = record_hotkey_from_vk(vk::F1, Modifiers::NONE).unwrap();
        assert_eq!(standalone_f1, "F1");

        // Bare letter without modifier is rejected with user-facing validation message.
        let err = record_hotkey_from_vk(vk::KEY_A, Modifiers::NONE).unwrap_err();
        assert!(!err.is_empty());

        // Holding bare Ctrl returns empty ignored error while waiting for main key.
        let ignored = record_hotkey_from_vk(0x11, Modifiers::CONTROL).unwrap_err();
        assert!(ignored.is_empty());
    }
}
