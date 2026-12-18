//! Single-instance enforcement (`Local\CutTool.V3.SingleInstance`) and
//! re-launch capture signaling (`Local\CutTool.V3.Capture`).

use std::thread::{self, JoinHandle};

use cuttool_common::ipc::TrayCommand;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    GetLastError, ERROR_ALREADY_EXISTS, HANDLE, HWND, LPARAM, WAIT_OBJECT_0, WPARAM,
};
use windows::Win32::System::Threading::{
    CreateEventW, CreateMutexW, OpenEventW, SetEvent, WaitForMultipleObjects, EVENT_MODIFY_STATE,
    INFINITE,
};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

use crate::cli::CliOptions;
use crate::pipe;
use crate::winutil::{self, OwnedHandle};

/// Named per-session mutex ensuring only one `cuttool.exe` daemon runs per user session.
pub const SINGLE_INSTANCE_MUTEX_NAME: &str = r"Local\CutTool.V3.SingleInstance";

/// Named auto-reset event signaled when a second launch requests immediate screen capture.
pub const CAPTURE_EVENT_NAME: &str = r"Local\CutTool.V3.Capture";

/// Outcome of single-instance acquisition at daemon startup.
pub enum SingleInstanceOutcome {
    /// This process owns the single-instance mutex and should run as the resident daemon.
    Primary(InstanceGuard),
    /// Another instance is already running and has been signaled appropriately; exit 0.
    AlreadyRunning,
}

/// Holds the single-instance mutex and capture/shutdown event handles for the primary daemon.
pub struct InstanceGuard {
    _mutex: OwnedHandle,
    capture_event: OwnedHandle,
    stop_event: OwnedHandle,
    watcher: Option<JoinHandle<()>>,
}

impl InstanceGuard {
    /// Spawns a lightweight background thread waiting on `Local\CutTool.V3.Capture`
    /// and posting `trigger_capture_msg` to `hwnd` whenever signaled.
    pub fn start_capture_watcher(&mut self, hwnd: HWND, trigger_capture_msg: u32) {
        if self.watcher.is_some() {
            return;
        }

        let stop_raw = self.stop_event.raw().0 as usize;
        let capture_raw = self.capture_event.raw().0 as usize;
        let hwnd_raw = hwnd.0 as usize;

        self.watcher = thread::Builder::new()
            .name("cuttool-capture-event".to_string())
            .spawn(move || {
                let handles = [
                    HANDLE(stop_raw as *mut core::ffi::c_void),
                    HANDLE(capture_raw as *mut core::ffi::c_void),
                ];
                let target_hwnd = HWND(hwnd_raw as *mut core::ffi::c_void);

                loop {
                    let wait = unsafe { WaitForMultipleObjects(&handles, false, INFINITE) };
                    if wait == WAIT_OBJECT_0 {
                        // Stop event signaled during clean shutdown.
                        break;
                    } else if wait.0 == WAIT_OBJECT_0.0 + 1 {
                        if !target_hwnd.is_invalid() {
                            unsafe {
                                let _ = PostMessageW(
                                    Some(target_hwnd),
                                    trigger_capture_msg,
                                    WPARAM(0),
                                    LPARAM(0),
                                );
                            }
                        }
                    } else {
                        break;
                    }
                }
            })
            .ok();
    }

    /// Signals the stop event and joins the capture-event watcher thread cleanly.
    pub fn stop_watcher(&mut self) {
        unsafe {
            let _ = SetEvent(self.stop_event.raw());
        }
        if let Some(handle) = self.watcher.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for InstanceGuard {
    fn drop(&mut self) {
        self.stop_watcher();
    }
}

/// Acquires the single-instance mutex or signals the existing instance according to `cli`.
pub fn acquire_or_signal(cli: &CliOptions) -> Result<SingleInstanceOutcome, String> {
    let mutex_wide = winutil::to_wide(SINGLE_INSTANCE_MUTEX_NAME);
    let raw_mutex = unsafe { CreateMutexW(None, false, PCWSTR(mutex_wide.as_ptr())) }
        .map_err(|e| format!("CreateMutexW failed: {e}"))?;
    let already_exists = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;

    let Some(mutex) = OwnedHandle::new(raw_mutex) else {
        return Err("CreateMutexW returned an invalid handle".to_string());
    };

    if already_exists {
        drop(mutex);
        signal_running_instance(cli);
        return Ok(SingleInstanceOutcome::AlreadyRunning);
    }

    let event_wide = winutil::to_wide(CAPTURE_EVENT_NAME);
    let raw_capture = unsafe { CreateEventW(None, false, false, PCWSTR(event_wide.as_ptr())) }
        .map_err(|e| format!("CreateEventW(Capture) failed: {e}"))?;
    let capture_event = OwnedHandle::new(raw_capture)
        .ok_or_else(|| "CreateEventW(Capture) returned an invalid handle".to_string())?;

    let raw_stop = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }
        .map_err(|e| format!("CreateEventW(Stop) failed: {e}"))?;
    let stop_event = OwnedHandle::new(raw_stop)
        .ok_or_else(|| "CreateEventW(Stop) returned an invalid handle".to_string())?;

    Ok(SingleInstanceOutcome::Primary(InstanceGuard {
        _mutex: mutex,
        capture_event,
        stop_event,
        watcher: None,
    }))
}

fn signal_running_instance(cli: &CliOptions) {
    if cli.quit_existing {
        let _ = pipe::send_tray_command(&TrayCommand::Quit);
        return;
    }

    if cli.open_settings {
        let _ = pipe::send_tray_command(&TrayCommand::OpenSettings);
        return;
    }

    // Default re-launch or explicit `--capture`: signal the low-latency named capture event.
    if !signal_capture_event() {
        // Fallback to named pipe if the event isn't openable yet.
        let _ = pipe::send_tray_command(&TrayCommand::TriggerCapture);
    }
}

fn signal_capture_event() -> bool {
    let event_wide = winutil::to_wide(CAPTURE_EVENT_NAME);
    let Ok(raw_handle) =
        (unsafe { OpenEventW(EVENT_MODIFY_STATE, false, PCWSTR(event_wide.as_ptr())) })
    else {
        return false;
    };

    let Some(owned) = OwnedHandle::new(raw_handle) else {
        return false;
    };

    unsafe { SetEvent(owned.raw()).is_ok() }
}
