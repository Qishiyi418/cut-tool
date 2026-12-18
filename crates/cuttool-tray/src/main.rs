//! Ultra-lean pure Win32 resident tray & global hotkey daemon (`cuttool.exe`).
//!
//! Intentionally depends ONLY on `cuttool-common` and minimal Win32 APIs (zero
//! D3D11, D2D1, DXGI, DirectWrite, tokio, reqwest, ort, or SQLite) so the idle
//! Private Working Set stays at the Windows physical floor (~1.5–3 MB).

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod autostart;
mod child;
mod cli;
mod icon;
mod pipe;
mod single_instance;
mod tray;
mod winutil;

use std::cell::RefCell;
use std::env;
use std::mem;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;

use cuttool_common::hotkey::Hotkey;
use cuttool_common::settings::{AppSettings, SettingsStore};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
    GetWindowLongPtrW, PostMessageW, PostQuitMessage, RegisterClassExW, RegisterWindowMessageW,
    SetWindowLongPtrW, TranslateMessage, UnregisterClassW, GWLP_USERDATA, MSG, WM_APP, WM_CLOSE,
    WM_CONTEXTMENU, WM_DESTROY, WM_ENDSESSION, WM_HOTKEY, WM_LBUTTONDBLCLK, WM_QUERYENDSESSION,
    WM_RBUTTONUP, WNDCLASSEXW, WS_EX_TOOLWINDOW, WS_POPUP,
};

use crate::child::ChildJob;
use crate::cli::CliOptions;
use crate::pipe::{TrayPipeServer, TrayWindowMessages};
use crate::single_instance::SingleInstanceOutcome;
use crate::tray::{TrayIcon, TrayMenuAction};

const WINDOW_CLASS_NAME: PCWSTR = w!("CutToolV3TrayMessageWindow");
const PROBE_CLASS_NAME: PCWSTR = w!("CutToolV3MemoryProbeWindow");

const HOTKEY_ID_CAPTURE: i32 = 1;

const WM_APP_TRAY_ICON: u32 = WM_APP + 1;
const WM_APP_TRIGGER_CAPTURE: u32 = WM_APP + 2;
const WM_APP_OPEN_SETTINGS: u32 = WM_APP + 3;
const WM_APP_RELOAD_SETTINGS: u32 = WM_APP + 4;
const WM_APP_QUIT: u32 = WM_APP + 5;

struct TrayAppState {
    hwnd: HWND,
    store: SettingsStore,
    settings: AppSettings,
    active_hotkey: String,
    hotkey_registered: bool,
    tray: TrayIcon,
    child_job: Arc<ChildJob>,
    taskbar_created_msg: u32,
    menu_open: bool,
    shutting_down: bool,
}

impl TrayAppState {
    fn new(
        hwnd: HWND,
        store: SettingsStore,
        settings: AppSettings,
        child_job: Arc<ChildJob>,
    ) -> Self {
        let taskbar_created_msg = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
        let active_hotkey = settings.hotkey.clone();
        Self {
            hwnd,
            store,
            settings,
            active_hotkey,
            hotkey_registered: false,
            tray: TrayIcon::new(hwnd, WM_APP_TRAY_ICON),
            child_job,
            taskbar_created_msg,
            menu_open: false,
            shutting_down: false,
        }
    }

    fn apply_initial_state(&mut self) {
        let _ = autostart::sync_auto_launch(self.settings.auto_launch);
        self.register_current_hotkey();
        self.tray.sync_visibility(self.settings.show_tray);
    }

    fn register_current_hotkey(&mut self) {
        self.unregister_hotkey();

        let parsed =
            Hotkey::parse(&self.settings.hotkey).unwrap_or_else(|_| Hotkey::default_capture());
        self.active_hotkey = parsed.to_string();

        let modifiers = HOT_KEY_MODIFIERS(parsed.win32_modifiers(true));
        let vk = parsed.win32_vk();
        let ok =
            unsafe { RegisterHotKey(Some(self.hwnd), HOTKEY_ID_CAPTURE, modifiers, vk).is_ok() };
        self.hotkey_registered = ok;
    }

    fn unregister_hotkey(&mut self) {
        if self.hotkey_registered {
            unsafe {
                let _ = UnregisterHotKey(Some(self.hwnd), HOTKEY_ID_CAPTURE);
            }
            self.hotkey_registered = false;
        }
    }

    fn reload_settings(&mut self) {
        self.settings = self.store.load_or_default();
        self.register_current_hotkey();
        self.tray.sync_visibility(self.settings.show_tray);
        let _ = autostart::sync_auto_launch(self.settings.auto_launch);
        winutil::trim_working_set();
    }

    fn trigger_capture(&self) {
        child::dispatch_ui_capture(&self.child_job);
    }

    fn open_settings(&self) {
        child::dispatch_ui_settings(&self.child_job);
    }

    fn save_dir_path(&self) -> PathBuf {
        PathBuf::from(&self.settings.save_dir)
    }

    fn release_ai_memory(&self) {
        let _ = thread::Builder::new()
            .name("cuttool-ai-shutdown".to_string())
            .spawn(|| {
                let _ = pipe::try_shutdown_ai_worker();
                winutil::trim_working_set();
            });
    }

    fn request_quit(&mut self) {
        if self.shutting_down {
            return;
        }
        self.shutting_down = true;
        let _ = pipe::try_shutdown_ai_worker();
        self.unregister_hotkey();
        self.tray.hide();
        unsafe {
            PostQuitMessage(0);
        }
    }
}

fn main() {
    let cli = cli::parse_args(env::args().skip(1));

    winutil::enable_per_monitor_dpi();
    let _com_guard = winutil::ComGuard::init_apartment();

    if cli.memory_probe {
        run_memory_probe();
        return;
    }

    run_tray_daemon(&cli);
}

/// Minimal idle-memory benchmark loop (`--memory-probe`):
/// skips tray icon, hotkey registration, auto-launch sync, single-instance lock, and IPC.
fn run_memory_probe() {
    let Ok(hinstance) = current_hinstance() else {
        return;
    };

    if !register_window_class(hinstance, PROBE_CLASS_NAME, Some(probe_wnd_proc)) {
        return;
    }

    let Ok(hwnd) = create_hidden_window(hinstance, PROBE_CLASS_NAME) else {
        unsafe {
            let _ = UnregisterClassW(PROBE_CLASS_NAME, Some(hinstance));
        }
        return;
    };

    winutil::trim_working_set();
    run_message_loop();

    unsafe {
        let _ = DestroyWindow(hwnd);
        let _ = UnregisterClassW(PROBE_CLASS_NAME, Some(hinstance));
    }
}

fn run_tray_daemon(cli: &CliOptions) {
    let mut instance_guard = match single_instance::acquire_or_signal(cli) {
        Ok(SingleInstanceOutcome::Primary(guard)) => guard,
        Ok(SingleInstanceOutcome::AlreadyRunning) => return,
        Err(_) => return,
    };

    if cli.quit_existing {
        return;
    }

    let _dark_menu_guard = winutil::enable_dark_menus();

    let Ok(hinstance) = current_hinstance() else {
        return;
    };

    if !register_window_class(hinstance, WINDOW_CLASS_NAME, Some(tray_wnd_proc)) {
        return;
    }

    let Ok(hwnd) = create_hidden_window(hinstance, WINDOW_CLASS_NAME) else {
        unsafe {
            let _ = UnregisterClassW(WINDOW_CLASS_NAME, Some(hinstance));
        }
        return;
    };

    let store = SettingsStore::new();
    let settings = store.load_or_default();
    let child_job = Arc::new(ChildJob::new());

    let mut initial_state = TrayAppState::new(hwnd, store, settings, child_job);
    initial_state.apply_initial_state();

    // Store behind RefCell so re-entrant Win32 callbacks during TrackPopupMenuEx never alias `&mut`.
    let state_ptr = Box::into_raw(Box::new(RefCell::new(initial_state)));
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);
    }

    instance_guard.start_capture_watcher(hwnd, WM_APP_TRIGGER_CAPTURE);

    let mut pipe_server = TrayPipeServer::start(
        hwnd,
        TrayWindowMessages {
            trigger_capture: WM_APP_TRIGGER_CAPTURE,
            open_settings: WM_APP_OPEN_SETTINGS,
            reload_settings: WM_APP_RELOAD_SETTINGS,
            quit: WM_APP_QUIT,
        },
    );

    if cli.trigger_capture {
        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_APP_TRIGGER_CAPTURE, WPARAM(0), LPARAM(0));
        }
    } else if cli.open_settings {
        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_APP_OPEN_SETTINGS, WPARAM(0), LPARAM(0));
        }
    }

    winutil::trim_working_set();
    run_message_loop();

    // Stop background threads before detaching/freeing window state.
    pipe_server.stop();
    instance_guard.stop_watcher();

    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        let recovered = Box::from_raw(state_ptr);
        {
            let mut state = recovered.borrow_mut();
            state.unregister_hotkey();
            state.tray.hide();
        }
        drop(recovered);

        let _ = DestroyWindow(hwnd);
        let _ = UnregisterClassW(WINDOW_CLASS_NAME, Some(hinstance));
    }
}

fn current_hinstance() -> windows::core::Result<HINSTANCE> {
    let hmodule = unsafe { GetModuleHandleW(PCWSTR::null())? };
    Ok(HINSTANCE::from(hmodule))
}

fn register_window_class(
    hinstance: HINSTANCE,
    class_name: PCWSTR,
    wnd_proc: windows::Win32::UI::WindowsAndMessaging::WNDPROC,
) -> bool {
    let wc = WNDCLASSEXW {
        cbSize: mem::size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: wnd_proc,
        hInstance: hinstance,
        lpszClassName: class_name,
        ..Default::default()
    };

    unsafe { RegisterClassExW(&wc) != 0 }
}

fn create_hidden_window(hinstance: HINSTANCE, class_name: PCWSTR) -> windows::core::Result<HWND> {
    // Hidden 0x0 top-level tool window (never shown): supports Shell_NotifyIconW,
    // RegisterHotKey, TrackPopupMenuEx focus dismissal, and TaskbarCreated broadcasts.
    unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            class_name,
            w!("CutTool"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinstance),
            None,
        )
    }
}

fn run_message_loop() {
    let mut msg = MSG::default();
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

fn handle_tray_icon_message(hwnd: HWND, cell: &RefCell<TrayAppState>, lparam: LPARAM) {
    let event = (lparam.0 as u32) & 0xFFFF;
    match event {
        WM_LBUTTONDBLCLK => {
            if let Ok(state) = cell.try_borrow() {
                state.trigger_capture();
            }
        }
        WM_RBUTTONUP | WM_CONTEXTMENU => {
            // Copy hotkey label and mark menu open, then release borrow BEFORE TrackPopupMenuEx
            // runs its nested modal message loop so re-entrant messages remain sound.
            let hotkey_label = match cell.try_borrow_mut() {
                Ok(mut state) => {
                    if state.menu_open || state.shutting_down {
                        return;
                    }
                    state.menu_open = true;
                    state.active_hotkey.clone()
                }
                Err(_) => return,
            };

            let action = tray::show_context_menu(hwnd, &hotkey_label);

            if let Ok(mut state) = cell.try_borrow_mut() {
                state.menu_open = false;
            }

            if let Some(action) = action {
                match action {
                    TrayMenuAction::Capture => {
                        if let Ok(state) = cell.try_borrow() {
                            state.trigger_capture();
                        }
                    }
                    TrayMenuAction::OpenSettings => {
                        if let Ok(state) = cell.try_borrow() {
                            state.open_settings();
                        }
                    }
                    TrayMenuAction::OpenSaveDir => {
                        let save_dir = cell.try_borrow().ok().map(|s| s.save_dir_path());
                        if let Some(dir) = save_dir {
                            winutil::open_directory(&dir);
                        }
                    }
                    TrayMenuAction::ReleaseAiMemory => {
                        if let Ok(state) = cell.try_borrow() {
                            state.release_ai_memory();
                        }
                    }
                    TrayMenuAction::Quit => {
                        if let Ok(mut state) = cell.try_borrow_mut() {
                            state.request_quit();
                        }
                    }
                }
            }

            winutil::trim_working_set();
        }
        _ => {}
    }
}

unsafe extern "system" fn probe_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_CLOSE | WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe extern "system" fn tray_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<TrayAppState>;
    if let Some(cell) = ptr.as_ref() {
        let is_taskbar_created = cell
            .try_borrow()
            .map(|s| s.taskbar_created_msg != 0 && msg == s.taskbar_created_msg)
            .unwrap_or(false);

        if is_taskbar_created {
            if let Ok(mut state) = cell.try_borrow_mut() {
                state.tray.handle_taskbar_recreated();
            }
            winutil::trim_working_set();
            return LRESULT(0);
        }

        match msg {
            WM_HOTKEY => {
                if wparam.0 as i32 == HOTKEY_ID_CAPTURE {
                    if let Ok(state) = cell.try_borrow() {
                        state.trigger_capture();
                    }
                }
                return LRESULT(0);
            }
            WM_APP_TRAY_ICON => {
                handle_tray_icon_message(hwnd, cell, lparam);
                return LRESULT(0);
            }
            WM_APP_TRIGGER_CAPTURE => {
                if let Ok(state) = cell.try_borrow() {
                    state.trigger_capture();
                }
                return LRESULT(0);
            }
            WM_APP_OPEN_SETTINGS => {
                if let Ok(state) = cell.try_borrow() {
                    state.open_settings();
                }
                return LRESULT(0);
            }
            WM_APP_RELOAD_SETTINGS => {
                if let Ok(mut state) = cell.try_borrow_mut() {
                    state.reload_settings();
                }
                return LRESULT(0);
            }
            WM_APP_QUIT | WM_CLOSE => {
                if let Ok(mut state) = cell.try_borrow_mut() {
                    state.request_quit();
                }
                return LRESULT(0);
            }
            WM_QUERYENDSESSION => {
                return LRESULT(1);
            }
            WM_ENDSESSION => {
                if wparam.0 != 0 {
                    if let Ok(mut state) = cell.try_borrow_mut() {
                        state.request_quit();
                    }
                }
                return LRESULT(0);
            }
            WM_DESTROY => {
                if let Ok(mut state) = cell.try_borrow_mut() {
                    state.unregister_hotkey();
                    state.tray.hide();
                }
                PostQuitMessage(0);
                return LRESULT(0);
            }
            _ => {}
        }
    }

    DefWindowProcW(hwnd, msg, wparam, lparam)
}
