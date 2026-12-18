//! Pure Win32 synchronous Named Pipe client and server over `cuttool_common::ipc` framing.
//!
//! Uses only `kernel32.dll` (`CreateNamedPipeW`, `ConnectNamedPipe`, `WaitNamedPipeW`,
//! `CreateFileW`, `ReadFile`, `WriteFile`, `FlushFileBuffers`, `DisconnectNamedPipe`)
//! with zero async runtime overhead.

use std::io::{self, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};

use cuttool_common::ipc::{
    read_frame, read_frame_opt, write_frame, AiRequest, TrayCommand, TrayResponse, UiCommand,
    UiResponse, AI_PIPE_NAME, TRAY_PIPE_NAME, UI_PIPE_NAME,
};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    ERROR_BROKEN_PIPE, ERROR_NO_DATA, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED,
    ERROR_PIPE_NOT_CONNECTED, GENERIC_READ, GENERIC_WRITE, HANDLE, HWND, LPARAM, WIN32_ERROR,
    WPARAM,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FlushFileBuffers, ReadFile, WriteFile, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_NONE,
    OPEN_EXISTING, PIPE_ACCESS_DUPLEX,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, WaitNamedPipeW, PIPE_READMODE_BYTE,
    PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

use crate::winutil::{self, OwnedHandle};

/// Messages posted by the pipe server thread to the daemon's hidden Win32 message window.
#[derive(Debug, Clone, Copy)]
pub struct TrayWindowMessages {
    pub trigger_capture: u32,
    pub open_settings: u32,
    pub reload_settings: u32,
    pub quit: u32,
}

/// Synchronous `Read`/`Write` adapter over a Win32 Named Pipe `HANDLE`.
pub struct Win32PipeStream {
    handle: OwnedHandle,
    is_server: bool,
}

impl Win32PipeStream {
    fn client(handle: OwnedHandle) -> Self {
        Self {
            handle,
            is_server: false,
        }
    }

    fn server(handle: OwnedHandle) -> Self {
        Self {
            handle,
            is_server: true,
        }
    }

    fn disconnect_if_server(&self) {
        if self.is_server {
            unsafe {
                let _ = FlushFileBuffers(self.handle.raw());
                let _ = DisconnectNamedPipe(self.handle.raw());
            }
        }
    }
}

impl Drop for Win32PipeStream {
    fn drop(&mut self) {
        self.disconnect_if_server();
    }
}

impl Read for Win32PipeStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let mut bytes_read = 0u32;
        let res = unsafe { ReadFile(self.handle.raw(), Some(buf), Some(&mut bytes_read), None) };
        match res {
            Ok(()) => Ok(bytes_read as usize),
            Err(err) => {
                if matches!(
                    WIN32_ERROR::from_error(&err),
                    Some(ERROR_BROKEN_PIPE | ERROR_PIPE_NOT_CONNECTED | ERROR_NO_DATA)
                ) {
                    return Ok(0);
                }
                Err(win_err_to_io(err))
            }
        }
    }
}

impl Write for Win32PipeStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let mut bytes_written = 0u32;
        let res =
            unsafe { WriteFile(self.handle.raw(), Some(buf), Some(&mut bytes_written), None) };
        res.map(|()| bytes_written as usize).map_err(win_err_to_io)
    }

    fn flush(&mut self) -> io::Result<()> {
        unsafe { FlushFileBuffers(self.handle.raw()) }.map_err(win_err_to_io)
    }
}

/// Probes whether a Named Pipe server is currently listening using `WaitNamedPipeW`.
pub fn is_pipe_available(pipe_name: &str, timeout_ms: u32) -> bool {
    let wide = winutil::to_wide(pipe_name);
    unsafe { WaitNamedPipeW(PCWSTR(wide.as_ptr()), timeout_ms).as_bool() }
}

/// Connects to an existing Win32 Named Pipe, waiting up to `wait_ms` if all instances are busy.
pub fn connect_pipe(pipe_name: &str, wait_ms: u32) -> io::Result<Win32PipeStream> {
    let wide = winutil::to_wide(pipe_name);
    let desired_access = (GENERIC_READ | GENERIC_WRITE).0;

    for attempt in 0..2 {
        let open = unsafe {
            CreateFileW(
                PCWSTR(wide.as_ptr()),
                desired_access,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
        };

        match open {
            Ok(handle) => {
                let owned = OwnedHandle::new(handle)
                    .ok_or_else(|| io::Error::other("CreateFileW returned invalid pipe handle"))?;
                return Ok(Win32PipeStream::client(owned));
            }
            Err(err) => {
                if attempt == 0
                    && wait_ms > 0
                    && WIN32_ERROR::from_error(&err) == Some(ERROR_PIPE_BUSY)
                {
                    let waited =
                        unsafe { WaitNamedPipeW(PCWSTR(wide.as_ptr()), wait_ms).as_bool() };
                    if waited {
                        continue;
                    }
                }
                return Err(win_err_to_io(err));
            }
        }
    }

    Err(io::Error::new(
        io::ErrorKind::TimedOut,
        "timed out waiting for named pipe",
    ))
}

/// Sends a [`TrayCommand`] to an already-running `cuttool.exe` daemon over [`TRAY_PIPE_NAME`].
pub fn send_tray_command(cmd: &TrayCommand) -> Option<TrayResponse> {
    let mut stream = connect_pipe(TRAY_PIPE_NAME, 200).ok()?;
    write_frame(&mut stream, cmd).ok()?;
    read_frame::<_, TrayResponse>(&mut stream).ok()
}

/// Attempts to send a [`UiCommand`] to a running `cuttool-ui.exe` host over [`UI_PIPE_NAME`].
pub fn try_send_ui_command(cmd: &UiCommand) -> io::Result<UiResponse> {
    let mut stream = connect_pipe(UI_PIPE_NAME, 50)?;
    write_frame(&mut stream, cmd).map_err(|e| io::Error::other(e.to_string()))?;
    read_frame::<_, UiResponse>(&mut stream).map_err(|e| io::Error::other(e.to_string()))
}

/// If `cuttool-ai.exe` is currently running (`AI_PIPE_NAME` available), sends
/// [`AiRequest::Shutdown`] so it immediately releases 100% of its RAM/VRAM.
pub fn try_shutdown_ai_worker() -> bool {
    if !is_pipe_available(AI_PIPE_NAME, 10) {
        return false;
    }

    let Ok(mut stream) = connect_pipe(AI_PIPE_NAME, 100) else {
        return false;
    };

    write_frame(&mut stream, &AiRequest::Shutdown).is_ok()
}

/// Background server listening on [`TRAY_PIPE_NAME`] (`\\.\pipe\cuttool-tray-v3`).
pub struct TrayPipeServer {
    stop_flag: Arc<AtomicBool>,
    join_handle: Option<JoinHandle<()>>,
}

impl TrayPipeServer {
    /// Starts the named pipe server on a dedicated background thread.
    pub fn start(hwnd: HWND, messages: TrayWindowMessages) -> Self {
        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_clone = Arc::clone(&stop_flag);
        // Pass HWND as usize to cross the thread boundary cleanly.
        let hwnd_raw = hwnd.0 as usize;

        let join_handle = thread::Builder::new()
            .name("cuttool-tray-pipe".to_string())
            .spawn(move || {
                let target_hwnd = HWND(hwnd_raw as *mut core::ffi::c_void);
                run_pipe_server_loop(target_hwnd, messages, stop_clone);
            })
            .ok();

        Self {
            stop_flag,
            join_handle,
        }
    }

    /// Signals the pipe server thread to stop and wakes any blocking `ConnectNamedPipe`.
    pub fn stop(&mut self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        // Open and immediately drop a dummy connection to unblock `ConnectNamedPipe`.
        let _ = connect_pipe(TRAY_PIPE_NAME, 25);

        if let Some(handle) = self.join_handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for TrayPipeServer {
    fn drop(&mut self) {
        self.stop();
    }
}

fn run_pipe_server_loop(hwnd: HWND, messages: TrayWindowMessages, stop_flag: Arc<AtomicBool>) {
    let pipe_wide = winutil::to_wide(TRAY_PIPE_NAME);
    let pipe_mode = PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS;

    while !stop_flag.load(Ordering::Acquire) {
        let raw_handle: HANDLE = unsafe {
            CreateNamedPipeW(
                PCWSTR(pipe_wide.as_ptr()),
                PIPE_ACCESS_DUPLEX,
                pipe_mode,
                PIPE_UNLIMITED_INSTANCES,
                4096,
                4096,
                0,
                None,
            )
        };

        let Some(owned) = OwnedHandle::new(raw_handle) else {
            // Brief backoff before retrying if pipe creation fails transiently.
            thread::sleep(std::time::Duration::from_millis(50));
            continue;
        };

        let connect_res = unsafe { ConnectNamedPipe(owned.raw(), None) };
        let connected = match connect_res {
            Ok(()) => true,
            Err(err) => WIN32_ERROR::from_error(&err) == Some(ERROR_PIPE_CONNECTED),
        };

        if !connected || stop_flag.load(Ordering::Acquire) {
            continue;
        }

        let mut stream = Win32PipeStream::server(owned);
        handle_tray_client(&mut stream, hwnd, messages, &stop_flag);
    }
}

fn handle_tray_client(
    stream: &mut Win32PipeStream,
    hwnd: HWND,
    messages: TrayWindowMessages,
    stop_flag: &AtomicBool,
) {
    match read_frame_opt::<_, TrayCommand>(stream) {
        Ok(Some(cmd)) => match cmd {
            TrayCommand::Ping => {
                let _ = write_frame(
                    stream,
                    &TrayResponse::Pong {
                        pid: std::process::id(),
                    },
                );
            }
            TrayCommand::TriggerCapture => {
                post_to_tray_window(hwnd, messages.trigger_capture);
                let _ = write_frame(stream, &TrayResponse::Ok);
            }
            TrayCommand::OpenSettings => {
                post_to_tray_window(hwnd, messages.open_settings);
                let _ = write_frame(stream, &TrayResponse::Ok);
            }
            TrayCommand::ReloadSettings => {
                post_to_tray_window(hwnd, messages.reload_settings);
                let _ = write_frame(stream, &TrayResponse::Ok);
            }
            TrayCommand::Quit => {
                let _ = write_frame(stream, &TrayResponse::Ok);
                stop_flag.store(true, Ordering::SeqCst);
                post_to_tray_window(hwnd, messages.quit);
            }
        },
        Ok(None) => {}
        Err(err) => {
            let _ = write_frame(
                stream,
                &TrayResponse::Error {
                    message: err.to_string(),
                },
            );
        }
    }
}

fn post_to_tray_window(hwnd: HWND, msg: u32) {
    if !hwnd.is_invalid() {
        unsafe {
            let _ = PostMessageW(Some(hwnd), msg, WPARAM(0), LPARAM(0));
        }
    }
}

fn win_err_to_io(err: windows::core::Error) -> io::Error {
    if let Some(code) = WIN32_ERROR::from_error(&err) {
        io::Error::from_raw_os_error(code.0 as i32)
    } else {
        io::Error::other(err.to_string())
    }
}
