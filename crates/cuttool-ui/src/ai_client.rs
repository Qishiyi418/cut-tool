//! On-demand IPC client for `cuttool-ai.exe` over `\\.\pipe\cuttool-ai-v3`.
//!
//! Automatically launches sibling `cuttool-ai.exe` with `CREATE_NO_WINDOW` whenever
//! the AI pipe is not yet listening, retries connection smoothly for up to 3 seconds,
//! and streams every [`AiEvent`] frame back to callers on a background worker thread.

use std::io;
use std::mem::size_of;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use cuttool_common::ipc::{
    error_codes, read_frame_opt, write_frame, AiEvent, AiRequest, DownloadStatus, AI_PIPE_NAME,
};
use cuttool_common::paths;
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Threading::{
    CreateProcessW, CREATE_NO_WINDOW, PROCESS_INFORMATION, STARTUPINFOW,
};
use windows_core::{PCWSTR, PWSTR};

use crate::pipe_io::{connect_pipe, to_wide_null, PipeStream};

const AI_CONNECT_RETRY_TIMEOUT: Duration = Duration::from_secs(3);
const AI_CONNECT_POLL_INTERVAL: Duration = Duration::from_millis(50);

/// Connects to `cuttool-ai.exe` over [`AI_PIPE_NAME`], spawning the sibling worker
/// process automatically (`CREATE_NO_WINDOW`) if it is currently asleep.
pub fn connect_or_spawn_ai_worker() -> Result<PipeStream, String> {
    match connect_pipe(AI_PIPE_NAME, 150) {
        Ok(stream) => return Ok(stream),
        Err(err) if err.kind() != io::ErrorKind::NotFound => {
            // Pipe exists but may still be spinning up; retry cleanly below.
            tracing::debug!("initial AI pipe connect returned {err}; retrying");
        }
        Err(_) => {
            spawn_ai_worker_process()?;
        }
    }

    let deadline = Instant::now() + AI_CONNECT_RETRY_TIMEOUT;
    let mut last_err = String::from("timed out waiting for cuttool-ai.exe pipe");

    while Instant::now() < deadline {
        match connect_pipe(AI_PIPE_NAME, 150) {
            Ok(stream) => return Ok(stream),
            Err(err) => {
                last_err = err.to_string();
                thread::sleep(AI_CONNECT_POLL_INTERVAL);
            }
        }
    }

    Err(format!("无法连接本地 AI 引擎 (cuttool-ai.exe): {last_err}"))
}

/// Spawns sibling `cuttool-ai.exe` hidden (`CREATE_NO_WINDOW`).
fn spawn_ai_worker_process() -> Result<(), String> {
    let exe_path = paths::sibling_binary_path("cuttool-ai.exe");
    if !exe_path.is_file() {
        return Err(format!("未找到 AI 工作进程文件: {}", exe_path.display()));
    }

    spawn_hidden_process(&exe_path)
}

fn spawn_hidden_process(exe_path: &Path) -> Result<(), String> {
    let mut cmd_wide = to_wide_null(&format!("\"{}\"", exe_path.display()));
    let app_wide = to_wide_null(&exe_path.to_string_lossy());
    let work_dir = exe_path
        .parent()
        .map(|p| to_wide_null(&p.to_string_lossy()));

    let si = STARTUPINFOW {
        cb: size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    let mut pi = PROCESS_INFORMATION::default();

    unsafe {
        CreateProcessW(
            PCWSTR(app_wide.as_ptr()),
            Some(PWSTR(cmd_wide.as_mut_ptr())),
            None,
            None,
            false,
            CREATE_NO_WINDOW,
            None,
            work_dir
                .as_ref()
                .map(|w| PCWSTR(w.as_ptr()))
                .unwrap_or(PCWSTR::null()),
            &si,
            &mut pi,
        )
        .map_err(|e| format!("启动 cuttool-ai.exe 失败: {e}"))?;

        if !pi.hThread.is_invalid() {
            let _ = CloseHandle(pi.hThread);
        }
        if !pi.hProcess.is_invalid() {
            let _ = CloseHandle(pi.hProcess);
        }
    }

    Ok(())
}

/// Sends an [`AiRequest`] to `cuttool-ai.exe` synchronously on the current thread,
/// forwarding each streamed [`AiEvent`] frame to `on_event` until a terminal event or EOF.
pub fn send_request_sync(req: &AiRequest, mut on_event: impl FnMut(AiEvent)) -> Result<(), String> {
    let mut stream = connect_or_spawn_ai_worker()?;
    write_frame(&mut stream, req).map_err(|e| format!("发送 AI 请求失败: {e}"))?;

    loop {
        match read_frame_opt::<_, AiEvent>(&mut stream) {
            Ok(Some(event)) => {
                let is_terminal = is_terminal_ai_event(&event);
                on_event(event);
                if is_terminal {
                    break;
                }
            }
            Ok(None) => break,
            Err(err) => {
                return Err(format!("读取 AI 响应流失败: {err}"));
            }
        }
    }

    Ok(())
}

/// Spawns a background worker thread to send `req` and stream every [`AiEvent`] to `on_event`.
///
/// Any transport/launch error is delivered as `AiEvent::Error` so UI panels never hang.
pub fn send_request_async(req: AiRequest, mut on_event: impl FnMut(AiEvent) + Send + 'static) {
    thread::spawn(move || {
        if let Err(err) = send_request_sync(&req, |ev| on_event(ev)) {
            on_event(AiEvent::error(error_codes::INTERNAL_ERROR, err));
        }
    });
}

/// Returns `true` when `event` concludes a single request/response stream.
pub fn is_terminal_ai_event(event: &AiEvent) -> bool {
    match event {
        AiEvent::Pong { .. }
        | AiEvent::OcrDone(_)
        | AiEvent::TranslateDone { .. }
        | AiEvent::ModelStatusResult(_)
        | AiEvent::Error { .. } => true,
        AiEvent::TranslateDelta { .. } => false,
        AiEvent::DownloadProgress { status, .. } => matches!(
            status,
            DownloadStatus::Completed | DownloadStatus::Cancelled | DownloadStatus::Failed { .. }
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifies_streaming_vs_terminal_ai_events() {
        assert!(!is_terminal_ai_event(&AiEvent::TranslateDelta {
            delta: "你".into(),
            accumulated: "你".into(),
        }));
        assert!(!is_terminal_ai_event(&AiEvent::DownloadProgress {
            model_id: "ppocr-v5-mobile".into(),
            downloaded_bytes: 1024,
            total_bytes: Some(2048),
            status: DownloadStatus::Downloading,
        }));
        assert!(is_terminal_ai_event(&AiEvent::DownloadProgress {
            model_id: "ppocr-v5-mobile".into(),
            downloaded_bytes: 2048,
            total_bytes: Some(2048),
            status: DownloadStatus::Completed,
        }));
        assert!(is_terminal_ai_event(&AiEvent::TranslateDone {
            translated: "你好".into(),
            lines: None,
            provider: "qwen-mt".into(),
            cached: false,
            latency_ms: 120,
        }));
        assert!(is_terminal_ai_event(&AiEvent::error(
            error_codes::NETWORK_ERROR,
            "timeout"
        )));
    }
}
