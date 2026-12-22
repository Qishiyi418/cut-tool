//! Ephemeral Direct2D / Win11 Acrylic UI host binary (`cuttool-ui.exe`).
//!
//! Responsibilities:
//! - Single-instance Named Pipe host on `\\.\pipe\cuttool-ui-v3` (forwards CLI actions to an
//!   existing host instance and exits 0 immediately when already running)
//! - Hosts the DXGI/Direct2D capture overlay, Screen Pin windows, Smart-Anchored Result Cards,
//!   and Dark Frosted Glass Settings window
//! - On-demand `cuttool-ai.exe` launcher and streaming IPC bridge (`\\.\pipe\cuttool-ai-v3`)
//! - Strict zero-idle-RAM exit: tracks `active_windows` and exits cleanly the moment the last
//!   window and background clipboard/headless task completes.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod ai_client;
mod pipe_io;

use std::collections::{HashMap, VecDeque};
use std::ffi::c_void;
use std::mem::size_of;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use cuttool_capture::{
    copy_image_to_clipboard_with_format, copy_text_to_clipboard, quick_save_image,
    run_capture_overlay, save_image_as_dialog, spawn_pin_window, CaptureAction, CaptureOutcome,
    CapturedImage, ImageFormat, PinAction, PinHandle, ScreenRect,
};
use cuttool_common::ipc::{
    error_codes, AiEvent, AiRequest, ImagePayload, TrayCommand, UiCommand, UiResponse,
};
use cuttool_common::settings::{
    AppSettings, SettingsStore, TranslateAutoCopyMode, TranslateEngine,
};
use cuttool_panels::{
    spawn_result_card, spawn_settings_window, ResultCardAction, ResultCardConfig, ResultCardHandle,
    ResultCardMode, SettingsTab, SettingsWindowAction, SettingsWindowHandle,
    TranslationTestFeedback,
};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
    GetSystemMetrics, GetWindowLongPtrW, PostMessageW, PostQuitMessage, RegisterClassExW,
    SetWindowLongPtrW, TranslateMessage, CREATESTRUCTW, GWLP_USERDATA, HWND_MESSAGE, MSG,
    SM_CXSCREEN, SM_CYSCREEN, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_CREATE, WM_NCDESTROY,
    WNDCLASSEXW,
};
use windows_core::w;

const HOST_WINDOW_CLASS: windows_core::PCWSTR = w!("CutToolUiHostCoordinatorV3");
const WM_APP_HOST_EVENT: u32 = WM_APP + 1;

/// Events delivered asynchronously to the single STA UI thread inside `host_wndproc`.
enum HostEvent {
    UiCommand(UiCommand),
    Pin {
        pin_id: u64,
        action: PinAction,
    },
    Card {
        card_id: u64,
        action: ResultCardAction,
    },
    Settings(SettingsWindowAction),
    BackgroundTaskFinished,
}

/// Thread-safe event bridge posting work back to the hidden coordinator window.
#[derive(Clone)]
struct HostDispatcher {
    hwnd_raw: isize,
    queue: Arc<Mutex<VecDeque<HostEvent>>>,
}

impl HostDispatcher {
    fn post(&self, event: HostEvent) {
        if let Ok(mut q) = self.queue.lock() {
            q.push_back(event);
        }
        let hwnd = HWND(self.hwnd_raw as *mut c_void);
        if !hwnd.is_invalid() {
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_APP_HOST_EVENT, WPARAM(0), LPARAM(0));
            }
        }
    }
}

struct CardRecord {
    handle: ResultCardHandle,
    source_pin_id: Option<u64>,
}

struct UiHostState {
    hwnd: HWND,
    dispatcher: HostDispatcher,
    queue: Arc<Mutex<VecDeque<HostEvent>>>,
    settings: AppSettings,
    active_count: Arc<AtomicUsize>,
    capture_active: Arc<AtomicBool>,
    next_id: AtomicU64,
    pins: HashMap<u64, PinHandle>,
    cards: HashMap<u64, CardRecord>,
    settings_win: Option<SettingsWindowHandle>,
    shutting_down: bool,
}

fn main() {
    init_tracing();

    // PerMonitorV2 DPI awareness MUST be set before creating any window or querying screen metrics.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    let initial_cmd = match parse_cli_args(std::env::args().skip(1)) {
        Ok(cmd) => cmd,
        Err(msg) => {
            tracing::error!("CLI parse error: {msg}");
            return;
        }
    };

    // Single-instance check: forward command to an already-running `cuttool-ui.exe` host and exit 0.
    match pipe_io::try_send_ui_command(&initial_cmd) {
        Ok(resp) => {
            tracing::debug!(
                "forwarded {:?} to running cuttool-ui host -> {:?}",
                initial_cmd,
                resp
            );
            return;
        }
        Err(_) => {
            // No existing host listening; become the active UI host for this session.
        }
    }

    // If caller only sent `--ping` and no host was running, exit cleanly without lingering.
    if initial_cmd == UiCommand::Ping {
        return;
    }

    let com_hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    let _com_guard = ComGuard(com_hr.is_ok());

    if let Err(err) = run_ui_host(initial_cmd) {
        tracing::error!("cuttool-ui host exited with error: {err}");
    }
}

fn init_tracing() {
    let _ = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .with_target(false)
        .try_init();
}

/// Parses `cuttool-ui.exe` CLI flags into a canonical [`UiCommand`].
pub fn parse_cli_args<I, S>(args: I) -> Result<UiCommand, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut iter = args.into_iter();
    let Some(first) = iter.next() else {
        return Ok(UiCommand::Capture);
    };

    match first.as_ref() {
        "--capture" => Ok(UiCommand::Capture),
        "--settings" => Ok(UiCommand::OpenSettings),
        "--ping" => Ok(UiCommand::Ping),
        "--pin" => {
            let path = iter
                .next()
                .ok_or_else(|| "--pin requires an image file path".to_string())?;
            Ok(UiCommand::PinImage {
                path: PathBuf::from(path.as_ref()),
            })
        }
        "--ocr" => {
            let path = iter
                .next()
                .ok_or_else(|| "--ocr requires an image file path".to_string())?;
            Ok(UiCommand::OcrImage {
                path: PathBuf::from(path.as_ref()),
            })
        }
        "--translate" => {
            let path = iter
                .next()
                .ok_or_else(|| "--translate requires an image file path".to_string())?;
            Ok(UiCommand::TranslateImage {
                path: PathBuf::from(path.as_ref()),
            })
        }
        other => Err(format!("unknown argument '{other}'")),
    }
}

fn run_ui_host(initial_cmd: UiCommand) -> Result<(), String> {
    let hinstance = unsafe {
        GetModuleHandleW(None)
            .map(HINSTANCE::from)
            .unwrap_or(HINSTANCE(std::ptr::null_mut()))
    };

    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(host_wndproc),
        hInstance: hinstance,
        lpszClassName: HOST_WINDOW_CLASS,
        ..Default::default()
    };
    if unsafe { RegisterClassExW(&wc) } == 0 {
        return Err("RegisterClassExW(CutToolUiHostCoordinatorV3) failed".into());
    }

    let queue = Arc::new(Mutex::new(VecDeque::new()));
    let active_count = Arc::new(AtomicUsize::new(0));
    let capture_active = Arc::new(AtomicBool::new(false));
    let settings = SettingsStore::new().load_or_default();

    let state = Box::new(UiHostState {
        hwnd: HWND(std::ptr::null_mut()),
        dispatcher: HostDispatcher {
            hwnd_raw: 0,
            queue: Arc::clone(&queue),
        },
        queue: Arc::clone(&queue),
        settings,
        active_count: Arc::clone(&active_count),
        capture_active: Arc::clone(&capture_active),
        next_id: AtomicU64::new(1),
        pins: HashMap::new(),
        cards: HashMap::new(),
        settings_win: None,
        shutting_down: false,
    });
    let state_ptr = Box::into_raw(state);

    let host_hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            HOST_WINDOW_CLASS,
            w!("CutTool UI Host"),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(hinstance),
            Some(state_ptr.cast::<c_void>()),
        )
    };

    let host_hwnd = match host_hwnd {
        Ok(h) => h,
        Err(e) => {
            unsafe {
                drop(Box::from_raw(state_ptr));
            }
            return Err(format!("CreateWindowExW(host) failed: {e}"));
        }
    };

    let dispatcher = HostDispatcher {
        hwnd_raw: host_hwnd.0 as isize,
        queue: Arc::clone(&queue),
    };
    unsafe {
        (*state_ptr).dispatcher = dispatcher.clone();
    }

    // Start single-instance UI Named Pipe server (`\\.\pipe\cuttool-ui-v3`).
    let pipe_shutdown = Arc::new(AtomicBool::new(false));
    let server_disp = dispatcher.clone();
    let server_capture_flag = Arc::clone(&capture_active);
    let pipe_thread = pipe_io::spawn_ui_pipe_server(
        Arc::clone(&pipe_shutdown),
        Arc::new(move |cmd| {
            if cmd == UiCommand::Ping {
                return UiResponse::Ok;
            }
            if cmd == UiCommand::Capture && server_capture_flag.load(Ordering::SeqCst) {
                return UiResponse::Busy;
            }
            server_disp.post(HostEvent::UiCommand(cmd));
            UiResponse::Ok
        }),
    );

    // Queue the initial CLI command onto the message loop.
    dispatcher.post(HostEvent::UiCommand(initial_cmd));

    // Standard Win32 STA message pump — runs until `PostQuitMessage(0)` when `active_count == 0`.
    let mut msg = MSG::default();
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    // Tear down pipe listener and coordinator window cleanly so 0 handles remain.
    pipe_shutdown.store(true, Ordering::SeqCst);
    pipe_io::poke_ui_pipe_for_shutdown();
    let _ = pipe_thread.join();

    unsafe {
        let _ = DestroyWindow(host_hwnd);
    }

    Ok(())
}

impl UiHostState {
    fn alloc_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    fn inc_active(&self) {
        self.active_count.fetch_add(1, Ordering::SeqCst);
    }

    fn dec_active_and_check_idle(&mut self) {
        let prev = self.active_count.fetch_sub(1, Ordering::SeqCst);
        if prev <= 1 {
            self.check_idle();
        }
    }

    fn check_idle(&mut self) {
        if self.shutting_down {
            return;
        }
        let has_queued = self.queue.lock().map(|q| !q.is_empty()).unwrap_or(false);
        if self.active_count.load(Ordering::SeqCst) == 0 && !has_queued {
            self.shutting_down = true;
            tracing::debug!(
                "all UI windows and tasks closed; exiting cuttool-ui cleanly (0 MB RAM)"
            );
            unsafe {
                PostQuitMessage(0);
            }
        }
    }

    fn drain_events(&mut self) {
        loop {
            let next = self.queue.lock().ok().and_then(|mut q| q.pop_front());
            let Some(ev) = next else {
                break;
            };
            match ev {
                HostEvent::UiCommand(cmd) => self.handle_ui_command(cmd),
                HostEvent::Pin { pin_id, action } => self.handle_pin_action(pin_id, action),
                HostEvent::Card { card_id, action } => self.handle_card_action(card_id, action),
                HostEvent::Settings(action) => self.handle_settings_action(action),
                HostEvent::BackgroundTaskFinished => self.dec_active_and_check_idle(),
            }
        }
        self.check_idle();
    }

    fn handle_ui_command(&mut self, cmd: UiCommand) {
        self.settings = SettingsStore::new().load_or_default();

        match cmd {
            UiCommand::Ping => {}
            UiCommand::Capture => self.run_capture(),
            UiCommand::OpenSettings => self.open_settings(SettingsTab::General, false),
            UiCommand::PinImage { path } => match CapturedImage::from_file(&path) {
                Ok(img) => {
                    let rect = centered_rect_for_image(&img);
                    self.open_pin(img, None, rect);
                }
                Err(e) => tracing::error!("failed to load pin image {}: {e}", path.display()),
            },
            UiCommand::OcrImage { path } => match CapturedImage::from_file(&path) {
                Ok(img) => {
                    let rect = centered_rect_for_image(&img);
                    self.open_result_card(ResultCardMode::Ocr, img, rect, None);
                }
                Err(e) => tracing::error!("failed to load OCR image {}: {e}", path.display()),
            },
            UiCommand::TranslateImage { path } => match CapturedImage::from_file(&path) {
                Ok(img) => {
                    let rect = centered_rect_for_image(&img);
                    self.dispatch_translate(img, rect, None);
                }
                Err(e) => tracing::error!("failed to load translate image {}: {e}", path.display()),
            },
        }
    }

    fn run_capture(&mut self) {
        if self
            .capture_active
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return;
        }
        self.inc_active();

        let outcome = run_capture_overlay(&self.settings);
        self.capture_active.store(false, Ordering::SeqCst);

        match outcome {
            Ok(out) => self.handle_capture_outcome(out),
            Err(err) => tracing::error!("capture overlay failed: {err}"),
        }

        self.dec_active_and_check_idle();
    }

    fn handle_capture_outcome(&mut self, outcome: CaptureOutcome) {
        let Some(image) = outcome.image else {
            return;
        };

        match outcome.action {
            CaptureAction::Cancel => {}
            CaptureAction::Copy => {
                self.copy_image_tracked(image);
            }
            CaptureAction::Save => match quick_save_image(&image, &self.settings) {
                Ok(saved) => {
                    tracing::info!("quick-saved screenshot to {}", saved.display());
                    if self.settings.auto_copy_on_save {
                        self.copy_image_tracked(image);
                    }
                }
                Err(e) => tracing::error!("quick_save_image failed: {e}"),
            },
            CaptureAction::SaveAs => {
                match save_image_as_dialog(self.hwnd, &image, &self.settings) {
                    Ok(Some(saved)) => {
                        tracing::info!("saved screenshot via dialog to {}", saved.display());
                        if self.settings.auto_copy_on_save {
                            let saved_fmt = saved
                                .extension()
                                .and_then(|e| e.to_str())
                                .map(ImageFormat::from_str_lossy)
                                .unwrap_or(self.settings.image_format);
                            self.copy_image_tracked_with_format(image, saved_fmt);
                        }
                    }
                    Ok(None) => {}
                    Err(e) => tracing::error!("save_image_as_dialog failed: {e}"),
                }
            }
            CaptureAction::Pin => {
                self.open_pin(image, None, outcome.selection_rect);
            }
            CaptureAction::Ocr => {
                self.open_result_card(ResultCardMode::Ocr, image, outcome.selection_rect, None);
            }
            CaptureAction::Translate => {
                self.dispatch_translate(image, outcome.selection_rect, None);
            }
        }
    }

    /// Runs multi-format clipboard copy off the UI thread while keeping `active_count > 0`
    /// so `cuttool-ui.exe` never exits before clipboard data is safely committed.
    fn copy_image_tracked(&self, image: CapturedImage) {
        self.copy_image_tracked_with_format(image, self.settings.image_format);
    }

    fn copy_image_tracked_with_format(&self, image: CapturedImage, format: ImageFormat) {
        self.inc_active();
        let disp = self.dispatcher.clone();
        thread::spawn(move || {
            if let Err(err) = copy_image_to_clipboard_with_format(&image, format) {
                tracing::error!("clipboard image copy failed: {err}");
            }
            disp.post(HostEvent::BackgroundTaskFinished);
        });
    }

    fn dispatch_translate(
        &mut self,
        image: CapturedImage,
        selection_rect: ScreenRect,
        source_pin_id: Option<u64>,
    ) {
        if !self.settings.show_translate_window && source_pin_id.is_none() {
            self.run_headless_translate(image);
        } else {
            self.open_result_card(
                ResultCardMode::Translate,
                image,
                selection_rect,
                source_pin_id,
            );
        }
    }

    /// Executes OCR + Translation headlessly when `settings.show_translate_window == false`
    /// and auto-copies according to `settings.translate_auto_copy_mode`.
    fn run_headless_translate(&self, image: CapturedImage) {
        self.inc_active();
        let settings = self.settings.clone();
        let disp = self.dispatcher.clone();

        thread::spawn(move || {
            let png_bytes = match image.to_png_bytes() {
                Ok(b) => b,
                Err(e) => {
                    tracing::error!("headless translate PNG encode failed: {e}");
                    disp.post(HostEvent::BackgroundTaskFinished);
                    return;
                }
            };

            let ocr_req = AiRequest::Ocr {
                image_png_path_or_bytes: ImagePayload::Bytes(png_bytes),
                mode: settings.ocr_mode,
                lang_hint: settings.ocr_lang_hint.clone(),
            };

            let mut ocr_text = String::new();
            if let Err(err) = ai_client::send_request_sync(&ocr_req, |ev| {
                if let AiEvent::OcrDone(res) = ev {
                    ocr_text = res.text;
                }
            }) {
                tracing::error!("headless OCR failed: {err}");
                disp.post(HostEvent::BackgroundTaskFinished);
                return;
            }

            if !ocr_text.trim().is_empty() {
                let provider_id =
                    if settings.default_translate_engine == TranslateEngine::CloudStream {
                        Some(settings.active_provider_id.clone())
                    } else {
                        None
                    };
                let tr_req = AiRequest::TranslateStream {
                    text: ocr_text,
                    from: settings.translate_from.clone(),
                    to: settings.translate_to.clone(),
                    engine: settings.default_translate_engine,
                    provider_id,
                    lines_for_inplace: None,
                    bypass_cache: false,
                    override_provider: None,
                };
                let mut translated = String::new();
                if let Err(err) = ai_client::send_request_sync(&tr_req, |ev| {
                    if let AiEvent::TranslateDone { translated: t, .. } = ev {
                        translated = t;
                    }
                }) {
                    tracing::error!("headless translate failed: {err}");
                }

                match settings.translate_auto_copy_mode {
                    TranslateAutoCopyMode::TranslatedText => {
                        if !translated.trim().is_empty() {
                            let _ = copy_text_to_clipboard(&translated);
                        }
                    }
                    TranslateAutoCopyMode::OriginalImage => {
                        let _ = copy_image_to_clipboard_with_format(&image, settings.image_format);
                    }
                    TranslateAutoCopyMode::None => {}
                }
            }

            disp.post(HostEvent::BackgroundTaskFinished);
        });
    }

    fn open_pin(
        &mut self,
        image: CapturedImage,
        translated_image: Option<CapturedImage>,
        initial_rect: ScreenRect,
    ) {
        let pin_id = self.alloc_id();
        let disp = self.dispatcher.clone();
        self.inc_active();

        let res = spawn_pin_window(
            image,
            translated_image,
            initial_rect,
            Box::new(move |action| {
                disp.post(HostEvent::Pin { pin_id, action });
            }),
        );

        match res {
            Ok(handle) => {
                self.pins.insert(pin_id, handle);
            }
            Err(err) => {
                tracing::error!("spawn_pin_window failed: {err}");
                self.dec_active_and_check_idle();
            }
        }
    }

    fn handle_pin_action(&mut self, pin_id: u64, action: PinAction) {
        match action {
            PinAction::Ocr(img, rect) => {
                self.open_result_card(ResultCardMode::Ocr, img, rect, Some(pin_id));
            }
            PinAction::Translate(img, rect) => {
                self.dispatch_translate(img, rect, Some(pin_id));
            }
            PinAction::Copy(img) => {
                self.copy_image_tracked(img);
            }
            PinAction::Save(img) => {
                if let Err(e) = quick_save_image(&img, &self.settings) {
                    tracing::error!("pin quick_save_image failed: {e}");
                } else if self.settings.auto_copy_on_save {
                    self.copy_image_tracked(img);
                }
            }
            PinAction::ToggleInPlace => {}
            PinAction::Closed => {
                if self.pins.remove(&pin_id).is_some() {
                    self.dec_active_and_check_idle();
                }
            }
        }
    }

    fn open_result_card(
        &mut self,
        mode: ResultCardMode,
        image: CapturedImage,
        selection_rect: ScreenRect,
        source_pin_id: Option<u64>,
    ) {
        let card_id = self.alloc_id();
        let disp = self.dispatcher.clone();
        self.inc_active();

        let config = ResultCardConfig {
            mode,
            image,
            selection_rect,
            settings: self.settings.clone(),
            from_pin: source_pin_id.is_some(),
        };

        let res = spawn_result_card(
            config,
            Arc::new(move |action| {
                disp.post(HostEvent::Card { card_id, action });
            }),
        );

        match res {
            Ok(handle) => {
                self.cards.insert(
                    card_id,
                    CardRecord {
                        handle,
                        source_pin_id,
                    },
                );
            }
            Err(err) => {
                tracing::error!("spawn_result_card failed: {err}");
                self.dec_active_and_check_idle();
            }
        }
    }

    fn handle_card_action(&mut self, card_id: u64, action: ResultCardAction) {
        match action {
            ResultCardAction::RequestOcr {
                image,
                mode,
                lang_hint,
            } => {
                let Some(card) = self.cards.get(&card_id) else {
                    return;
                };
                let handle = card.handle.clone();
                match image.to_png_bytes() {
                    Ok(bytes) => {
                        let req = AiRequest::Ocr {
                            image_png_path_or_bytes: ImagePayload::Bytes(bytes),
                            mode,
                            lang_hint,
                        };
                        ai_client::send_request_async(req, move |ev| handle.push_ai_event(ev));
                    }
                    Err(e) => handle.push_ai_event(AiEvent::error(
                        error_codes::OCR_FAILED,
                        format!("PNG 编码失败: {e}"),
                    )),
                }
            }
            ResultCardAction::RequestVlmOcr { image } => {
                let Some(card) = self.cards.get(&card_id) else {
                    return;
                };
                let handle = card.handle.clone();
                let vlm_cfg = self.settings.vlm_escalation.clone();
                if vlm_cfg.api_key.trim().is_empty() {
                    handle.push_ai_event(AiEvent::error(
                        error_codes::AUTH_FAILED,
                        "未配置云端 VLM API Key，请在「设置 → 识别 OCR」中填写",
                    ));
                    return;
                }
                match image.to_png_bytes() {
                    Ok(bytes) => {
                        let req = AiRequest::OcrVlm {
                            image_png_bytes: bytes,
                            config: vlm_cfg,
                        };
                        ai_client::send_request_async(req, move |ev| handle.push_ai_event(ev));
                    }
                    Err(e) => handle.push_ai_event(AiEvent::error(
                        error_codes::VLM_FAILED,
                        format!("PNG 编码失败: {e}"),
                    )),
                }
            }
            ResultCardAction::RequestTranslate {
                text,
                from,
                to,
                engine,
                provider_id,
                lines_for_inplace,
            } => {
                let Some(card) = self.cards.get(&card_id) else {
                    return;
                };
                let handle = card.handle.clone();
                let req = AiRequest::TranslateStream {
                    text,
                    from,
                    to,
                    engine,
                    provider_id,
                    lines_for_inplace,
                    bypass_cache: false,
                    override_provider: None,
                };
                ai_client::send_request_async(req, move |ev| handle.push_ai_event(ev));
            }
            ResultCardAction::PinImage {
                image,
                translated_image,
                anchor_rect,
            } => {
                let initial_rect = ScreenRect {
                    left: anchor_rect.left + 28,
                    top: anchor_rect.top + 28,
                    right: anchor_rect.left + 28 + image.width.max(120) as i32,
                    bottom: anchor_rect.top + 28 + image.height.max(80) as i32,
                };
                self.open_pin(image, translated_image, initial_rect);
            }
            ResultCardAction::PushInPlaceToPin { translated_image } => {
                if let Some(pin_id) = self.cards.get(&card_id).and_then(|c| c.source_pin_id) {
                    if let Some(pin) = self.pins.get(&pin_id) {
                        pin.set_translated_image(translated_image);
                        pin.set_show_translated(true);
                    }
                }
            }
            ResultCardAction::OpenSettings {
                initial_tab,
                auto_download_local_bundle,
            } => {
                self.open_settings(initial_tab, auto_download_local_bundle);
            }
            ResultCardAction::Closed => {
                if self.cards.remove(&card_id).is_some() {
                    self.dec_active_and_check_idle();
                }
            }
        }
    }

    fn open_settings(&mut self, initial_tab: SettingsTab, auto_download_local_bundle: bool) {
        if let Some(ref existing) = self.settings_win {
            existing.focus_tab(initial_tab, auto_download_local_bundle);
            return;
        }

        self.settings = SettingsStore::new().load_or_default();
        let disp = self.dispatcher.clone();
        self.inc_active();

        let res = spawn_settings_window(
            self.settings.clone(),
            initial_tab,
            auto_download_local_bundle,
            Arc::new(move |action| {
                disp.post(HostEvent::Settings(action));
            }),
        );

        match res {
            Ok(handle) => {
                self.settings_win = Some(handle);
            }
            Err(err) => {
                tracing::error!("spawn_settings_window failed: {err}");
                self.dec_active_and_check_idle();
            }
        }
    }

    fn handle_settings_action(&mut self, action: SettingsWindowAction) {
        match action {
            SettingsWindowAction::SettingsSaved(updated) => {
                self.settings = updated.clone();
                for card in self.cards.values() {
                    card.handle.update_settings(updated.clone());
                }
                // Notify resident `cuttool.exe` tray daemon to hot-reload hotkey / startup / tray.
                thread::spawn(|| {
                    if let Err(err) = pipe_io::send_tray_command(&TrayCommand::ReloadSettings) {
                        tracing::debug!("tray ReloadSettings notify skipped: {err}");
                    }
                });
            }
            SettingsWindowAction::RequestModelStatus => {
                if let Some(ref handle) = self.settings_win {
                    let h = handle.clone();
                    ai_client::send_request_async(AiRequest::ModelStatus, move |ev| {
                        h.push_ai_event(ev);
                    });
                }
            }
            SettingsWindowAction::DownloadModel { model_id } => {
                if let Some(ref handle) = self.settings_win {
                    let h = handle.clone();
                    ai_client::send_request_async(
                        AiRequest::DownloadModel { model_id },
                        move |ev| {
                            h.push_ai_event(ev);
                        },
                    );
                }
            }
            SettingsWindowAction::CancelDownload { model_id } => {
                ai_client::send_request_async(AiRequest::CancelDownload { model_id }, |_| {});
            }
            SettingsWindowAction::TestTranslation { draft } => {
                if let Some(ref handle) = self.settings_win {
                    let h = handle.clone();
                    let (provider_id, override_provider) =
                        if draft.default_translate_engine == TranslateEngine::CloudStream {
                            (
                                Some(draft.active_provider_id.clone()),
                                draft.active_provider().cloned(),
                            )
                        } else {
                            (None, None)
                        };
                    let req = AiRequest::TranslateStream {
                        text: "Hello, CutTool!".to_string(),
                        from: "en".to_string(),
                        to: "zh-CN".to_string(),
                        engine: draft.default_translate_engine,
                        provider_id,
                        lines_for_inplace: None,
                        bypass_cache: true,
                        override_provider,
                    };
                    ai_client::send_request_async(req, move |ev| match ev {
                        AiEvent::TranslateDone {
                            translated,
                            latency_ms,
                            ..
                        } => {
                            h.push_test_feedback(TranslationTestFeedback {
                                success: true,
                                message: format!(
                                    "连接成功 · {latency_ms}ms (实时): {}",
                                    translated.trim()
                                ),
                            });
                        }
                        AiEvent::Error { message, .. } => {
                            h.push_test_feedback(TranslationTestFeedback {
                                success: false,
                                message,
                            });
                        }
                        _ => {}
                    });
                }
            }
            SettingsWindowAction::Closed => {
                if self.settings_win.take().is_some() {
                    self.dec_active_and_check_idle();
                }
            }
        }
    }
}

fn centered_rect_for_image(img: &CapturedImage) -> ScreenRect {
    let sw = unsafe { GetSystemMetrics(SM_CXSCREEN) }.max(1280);
    let sh = unsafe { GetSystemMetrics(SM_CYSCREEN) }.max(720);
    let w = (img.width as i32).clamp(120, (sw * 3) / 4);
    let h = (img.height as i32).clamp(80, (sh * 3) / 4);
    let left = ((sw - w) / 2).max(20);
    let top = ((sh - h) / 2).max(20);
    ScreenRect {
        left,
        top,
        right: left + w,
        bottom: top + h,
    }
}

unsafe extern "system" fn host_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_CREATE {
        let cs = &*(lparam.0 as *const CREATESTRUCTW);
        let state_ptr = cs.lpCreateParams as *mut UiHostState;
        if !state_ptr.is_null() {
            (*state_ptr).hwnd = hwnd;
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);
        }
        return LRESULT(0);
    }

    let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut UiHostState;
    if state_ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }

    match msg {
        WM_APP_HOST_EVENT => {
            (*state_ptr).drain_events();
            LRESULT(0)
        }
        WM_NCDESTROY => {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            drop(Box::from_raw(state_ptr));
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

struct ComGuard(bool);

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_all_ui_host_cli_flags() {
        assert_eq!(
            parse_cli_args::<[&str; 0], &str>([]).unwrap(),
            UiCommand::Capture
        );
        assert_eq!(parse_cli_args(["--capture"]).unwrap(), UiCommand::Capture);
        assert_eq!(
            parse_cli_args(["--settings"]).unwrap(),
            UiCommand::OpenSettings
        );
        assert_eq!(parse_cli_args(["--ping"]).unwrap(), UiCommand::Ping);
        assert_eq!(
            parse_cli_args(["--pin", r"C:\tmp\a.png"]).unwrap(),
            UiCommand::PinImage {
                path: PathBuf::from(r"C:\tmp\a.png")
            }
        );
        assert_eq!(
            parse_cli_args(["--ocr", r"C:\tmp\b.png"]).unwrap(),
            UiCommand::OcrImage {
                path: PathBuf::from(r"C:\tmp\b.png")
            }
        );
        assert_eq!(
            parse_cli_args(["--translate", r"C:\tmp\c.png"]).unwrap(),
            UiCommand::TranslateImage {
                path: PathBuf::from(r"C:\tmp\c.png")
            }
        );
        assert!(parse_cli_args(["--pin"]).is_err());
        assert!(parse_cli_args(["--unknown"]).is_err());
    }
}
