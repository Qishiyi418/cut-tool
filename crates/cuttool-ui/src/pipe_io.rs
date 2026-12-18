//! Synchronous Win32 Named Pipe client/server helpers wrapping `HANDLE` in
//! `std::io::{Read, Write}` for zero-overhead length-prefixed JSON IPC.

use std::io::{self, Read, Write};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use cuttool_common::ipc::{
    read_frame, write_frame, TrayCommand, TrayResponse, UiCommand, UiResponse, TRAY_PIPE_NAME,
    UI_PIPE_NAME,
};
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_BROKEN_PIPE, ERROR_FILE_NOT_FOUND, ERROR_PIPE_BUSY,
    ERROR_PIPE_CONNECTED, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FlushFileBuffers, ReadFile, WriteFile, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_NONE,
    OPEN_EXISTING, PIPE_ACCESS_DUPLEX,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, WaitNamedPipeW, PIPE_READMODE_BYTE,
    PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
};
use windows_core::PCWSTR;

/// Encodes a `&str` to NUL-terminated UTF-16 for Win32 wide APIs.
pub fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// RAII Win32 Named Pipe handle implementing `std::io::{Read, Write}`.
pub struct PipeStream {
    handle: HANDLE,
    is_server: bool,
}

impl PipeStream {
    fn client(handle: HANDLE) -> Self {
        Self {
            handle,
            is_server: false,
        }
    }

    fn server(handle: HANDLE) -> Self {
        Self {
            handle,
            is_server: true,
        }
    }
}

impl Read for PipeStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let mut read_bytes: u32 = 0;
        let res = unsafe { ReadFile(self.handle, Some(buf), Some(&mut read_bytes), None) };
        match res {
            Ok(()) => Ok(read_bytes as usize),
            Err(e) => {
                let code = unsafe { GetLastError() };
                if code == ERROR_BROKEN_PIPE {
                    Ok(0)
                } else {
                    Err(io::Error::new(
                        io::ErrorKind::BrokenPipe,
                        format!("ReadFile failed: {e}"),
                    ))
                }
            }
        }
    }
}

impl Write for PipeStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let mut written: u32 = 0;
        unsafe { WriteFile(self.handle, Some(buf), Some(&mut written), None) }.map_err(|e| {
            io::Error::new(io::ErrorKind::BrokenPipe, format!("WriteFile failed: {e}"))
        })?;
        Ok(written as usize)
    }

    fn flush(&mut self) -> io::Result<()> {
        unsafe { FlushFileBuffers(self.handle) }.map_err(|e| {
            io::Error::new(
                io::ErrorKind::BrokenPipe,
                format!("FlushFileBuffers failed: {e}"),
            )
        })
    }
}

impl Drop for PipeStream {
    fn drop(&mut self) {
        if !self.handle.is_invalid() && self.handle != INVALID_HANDLE_VALUE {
            unsafe {
                if self.is_server {
                    let _ = FlushFileBuffers(self.handle);
                    let _ = DisconnectNamedPipe(self.handle);
                }
                let _ = CloseHandle(self.handle);
            }
            self.handle = INVALID_HANDLE_VALUE;
        }
    }
}

/// Connects to an existing Win32 Named Pipe, retrying briefly on `ERROR_PIPE_BUSY`.
pub fn connect_pipe(pipe_name: &str, timeout_ms: u32) -> io::Result<PipeStream> {
    let wide = to_wide_null(pipe_name);
    let deadline = Instant::now() + Duration::from_millis(timeout_ms as u64);

    loop {
        let opened = unsafe {
            CreateFileW(
                PCWSTR(wide.as_ptr()),
                GENERIC_READ.0 | GENERIC_WRITE.0,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
        };

        match opened {
            Ok(handle) if !handle.is_invalid() && handle != INVALID_HANDLE_VALUE => {
                return Ok(PipeStream::client(handle));
            }
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::Other,
                    "CreateFileW returned invalid handle",
                ));
            }
            Err(err) => {
                let code = unsafe { GetLastError() };
                if code == ERROR_FILE_NOT_FOUND {
                    return Err(io::Error::new(
                        io::ErrorKind::NotFound,
                        format!("named pipe {pipe_name} not found"),
                    ));
                }
                if code == ERROR_PIPE_BUSY && Instant::now() < deadline {
                    let rem = deadline
                        .saturating_duration_since(Instant::now())
                        .as_millis()
                        .clamp(10, 500) as u32;
                    unsafe {
                        let _ = WaitNamedPipeW(PCWSTR(wide.as_ptr()), rem);
                    }
                    continue;
                }
                return Err(io::Error::new(
                    io::ErrorKind::ConnectionRefused,
                    format!("failed to connect to {pipe_name}: {err}"),
                ));
            }
        }
    }
}

/// Attempts to forward a [`UiCommand`] to an already running `cuttool-ui.exe` instance.
pub fn try_send_ui_command(cmd: &UiCommand) -> Result<UiResponse, io::Error> {
    let mut stream = connect_pipe(UI_PIPE_NAME, 250)?;
    write_frame(&mut stream, cmd)
        .map_err(|e| io::Error::new(io::ErrorKind::BrokenPipe, e.to_string()))?;
    read_frame::<_, UiResponse>(&mut stream)
        .map_err(|e| io::Error::new(io::ErrorKind::BrokenPipe, e.to_string()))
}

/// Sends a control command (such as `TrayCommand::ReloadSettings`) to `cuttool.exe` over [`TRAY_PIPE_NAME`].
pub fn send_tray_command(cmd: &TrayCommand) -> Result<TrayResponse, String> {
    let mut stream = connect_pipe(TRAY_PIPE_NAME, 400).map_err(|e| e.to_string())?;
    write_frame(&mut stream, cmd).map_err(|e| e.to_string())?;
    read_frame::<_, TrayResponse>(&mut stream).map_err(|e| e.to_string())
}

/// Unblocks a waiting `ConnectNamedPipe` server thread cleanly during shutdown.
pub fn poke_ui_pipe_for_shutdown() {
    let _ = connect_pipe(UI_PIPE_NAME, 50);
}

/// Spawns the single-instance Named Pipe server on [`UI_PIPE_NAME`].
///
/// Each accepted `UiCommand` is passed to `on_command`, which returns the immediate
/// [`UiResponse`] (`Ok`, `Busy`, or `Error`) written back before disconnecting.
pub fn spawn_ui_pipe_server(
    shutdown: std::sync::Arc<std::sync::atomic::AtomicBool>,
    on_command: std::sync::Arc<dyn Fn(UiCommand) -> UiResponse + Send + Sync>,
) -> JoinHandle<()> {
    thread::spawn(move || {
        let pipe_w = to_wide_null(UI_PIPE_NAME);

        while !shutdown.load(std::sync::atomic::Ordering::SeqCst) {
            let handle = unsafe {
                CreateNamedPipeW(
                    PCWSTR(pipe_w.as_ptr()),
                    PIPE_ACCESS_DUPLEX,
                    PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                    PIPE_UNLIMITED_INSTANCES,
                    65_536,
                    65_536,
                    0,
                    None,
                )
            };

            if handle.is_invalid() || handle == INVALID_HANDLE_VALUE {
                tracing::warn!("CreateNamedPipeW(UI_PIPE_NAME) failed; retrying briefly");
                thread::sleep(Duration::from_millis(120));
                continue;
            }

            let connected = match unsafe { ConnectNamedPipe(handle, None) } {
                Ok(()) => true,
                Err(_) => unsafe { GetLastError() == ERROR_PIPE_CONNECTED },
            };

            if shutdown.load(std::sync::atomic::Ordering::SeqCst) {
                unsafe {
                    let _ = DisconnectNamedPipe(handle);
                    let _ = CloseHandle(handle);
                }
                break;
            }

            if !connected {
                unsafe {
                    let _ = CloseHandle(handle);
                }
                continue;
            }

            let mut stream = PipeStream::server(handle);
            match read_frame::<_, UiCommand>(&mut stream) {
                Ok(cmd) => {
                    let resp = (on_command)(cmd);
                    let _ = write_frame(&mut stream, &resp);
                }
                Err(err) => {
                    tracing::debug!("UI pipe read error (likely shutdown probe): {err}");
                }
            }
        }
    })
}
