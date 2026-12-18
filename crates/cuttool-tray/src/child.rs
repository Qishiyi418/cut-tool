//! Child process lifecycle management using a Win32 Job Object (`KILL_ON_JOB_CLOSE`)
//! and smart IPC-first UI dispatch to `cuttool-ui.exe`.

use std::ffi::c_void;
use std::mem;
use std::path::Path;
use std::sync::Arc;
use std::thread;

use cuttool_common::ipc::{UiCommand, UiResponse};
use cuttool_common::paths;
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};
use windows::Win32::System::Threading::{
    CreateProcessW, ResumeThread, CREATE_NO_WINDOW, CREATE_SUSPENDED, PROCESS_INFORMATION,
    STARTUPINFOW,
};

use crate::pipe;
use crate::winutil::{self, OwnedHandle};

/// Companion UI host executable filename.
pub const UI_BINARY_NAME: &str = "cuttool-ui.exe";

/// Win32 Job Object configured with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` so all
/// spawned UI child processes terminate cleanly if the tray daemon exits.
pub struct ChildJob {
    handle: Option<OwnedHandle>,
}

impl ChildJob {
    /// Creates and configures the child-process Job Object.
    pub fn new() -> Self {
        let handle = create_kill_on_close_job().ok();
        Self { handle }
    }

    /// Spawns `exe` with `args` using `CreateProcessW(CREATE_NO_WINDOW)` and assigns
    /// the child process to this Job Object before resuming its primary thread.
    pub fn spawn_hidden(&self, exe: &Path, args: &[&str]) -> Result<(), String> {
        let exe_wide = winutil::os_str_to_wide(exe.as_os_str());
        let cmd_line = build_command_line(exe, args);
        let mut cmd_wide = winutil::to_wide(&cmd_line);

        let si = STARTUPINFOW {
            cb: mem::size_of::<STARTUPINFOW>() as u32,
            ..Default::default()
        };
        let mut pi = PROCESS_INFORMATION::default();

        // Start suspended so AssignProcessToJobObject executes before child user code runs.
        let flags = if self.handle.is_some() {
            CREATE_NO_WINDOW | CREATE_SUSPENDED
        } else {
            CREATE_NO_WINDOW
        };

        unsafe {
            CreateProcessW(
                PCWSTR(exe_wide.as_ptr()),
                Some(PWSTR(cmd_wide.as_mut_ptr())),
                None,
                None,
                false,
                flags,
                None,
                PCWSTR::null(),
                &si,
                &mut pi,
            )
            .map_err(|e| format!("CreateProcessW({}) failed: {e}", exe.display()))?;

            if let Some(ref job) = self.handle {
                let _ = AssignProcessToJobObject(job.raw(), pi.hProcess);
                let _ = ResumeThread(pi.hThread);
            }

            let _ = CloseHandle(pi.hThread);
            let _ = CloseHandle(pi.hProcess);
        }

        Ok(())
    }
}

/// Dispatches a capture action on a background worker thread so the tray message
/// loop stays non-blocking: tries `UI_PIPE_NAME` first and falls back to spawning
/// sibling `cuttool-ui.exe --capture`.
pub fn dispatch_ui_capture(job: &Arc<ChildJob>) {
    dispatch_ui_action(Arc::clone(job), UiCommand::Capture, "--capture");
}

/// Dispatches an open-settings action on a background worker thread: tries
/// `UI_PIPE_NAME` first and falls back to spawning sibling `cuttool-ui.exe --settings`.
pub fn dispatch_ui_settings(job: &Arc<ChildJob>) {
    dispatch_ui_action(Arc::clone(job), UiCommand::OpenSettings, "--settings");
}

fn dispatch_ui_action(job: Arc<ChildJob>, cmd: UiCommand, cli_flag: &'static str) {
    let _ = thread::Builder::new()
        .name("cuttool-ui-dispatch".to_string())
        .spawn(move || {
            let handled_over_pipe = match pipe::try_send_ui_command(&cmd) {
                Ok(UiResponse::Ok | UiResponse::Busy) => true,
                Ok(UiResponse::Error(_)) | Err(_) => false,
            };

            if !handled_over_pipe {
                let ui_exe = paths::sibling_binary_path(UI_BINARY_NAME);
                let _ = job.spawn_hidden(&ui_exe, &[cli_flag]);
            }

            winutil::trim_working_set();
        });
}

fn create_kill_on_close_job() -> Result<OwnedHandle, String> {
    let raw = unsafe { CreateJobObjectW(None, PCWSTR::null()) }
        .map_err(|e| format!("CreateJobObjectW failed: {e}"))?;
    let owned = OwnedHandle::new(raw)
        .ok_or_else(|| "CreateJobObjectW returned invalid handle".to_string())?;

    let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;

    unsafe {
        SetInformationJobObject(
            owned.raw(),
            JobObjectExtendedLimitInformation,
            &info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION as *const c_void,
            mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
        .map_err(|e| format!("SetInformationJobObject failed: {e}"))?;
    }

    Ok(owned)
}

/// Quotes a single Win32 command-line argument according to Microsoft `CommandLineToArgvW` rules.
pub fn quote_win32_arg(arg: &str) -> String {
    let needs_quotes = arg.is_empty()
        || arg
            .bytes()
            .any(|b| b == b' ' || b == b'\t' || b == b'"' || b == b'\n' || b == b'\r');
    if !needs_quotes {
        return arg.to_string();
    }

    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    let mut backslashes = 0usize;

    for ch in arg.chars() {
        match ch {
            '\\' => backslashes += 1,
            '"' => {
                for _ in 0..(backslashes * 2 + 1) {
                    out.push('\\');
                }
                out.push('"');
                backslashes = 0;
            }
            _ => {
                for _ in 0..backslashes {
                    out.push('\\');
                }
                backslashes = 0;
                out.push(ch);
            }
        }
    }

    for _ in 0..(backslashes * 2) {
        out.push('\\');
    }
    out.push('"');
    out
}

/// Builds a properly quoted Win32 `CreateProcessW` command line for `exe` and `args`.
pub fn build_command_line(exe: &Path, args: &[&str]) -> String {
    let exe_str = exe.to_string_lossy();
    let mut cmd = format!("\"{}\"", exe_str.trim_matches('"'));
    for arg in args {
        cmd.push(' ');
        cmd.push_str(&quote_win32_arg(arg));
    }
    cmd
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn builds_quoted_command_line_for_ui_spawn() {
        let exe = PathBuf::from(r"D:\VS code\cuttool\target\release\cuttool-ui.exe");
        assert_eq!(
            build_command_line(&exe, &["--capture"]),
            r#""D:\VS code\cuttool\target\release\cuttool-ui.exe" --capture"#
        );
        assert_eq!(
            build_command_line(&exe, &["--pin", r"C:\My Shots\a b.png"]),
            r#""D:\VS code\cuttool\target\release\cuttool-ui.exe" --pin "C:\My Shots\a b.png""#
        );
    }

    #[test]
    fn quotes_tricky_win32_arguments_per_msvcrt_rules() {
        assert_eq!(quote_win32_arg("--settings"), "--settings");
        assert_eq!(quote_win32_arg(""), "\"\"");
        assert_eq!(quote_win32_arg(r#"a "b" c"#), r#""a \"b\" c""#);
        assert_eq!(
            quote_win32_arg(r"C:\Dir With Space\"),
            r#""C:\Dir With Space\\""#
        );
    }
}
