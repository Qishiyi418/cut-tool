//! Minimal pure-Win32 utility helpers: UTF-16 encoding, RAII handles, DPI,
//! dark Win11 context menu enablement, directory opening, and working-set trimming.

use std::ffi::OsStr;
use std::mem;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use cuttool_common::paths;
use windows::core::{w, PCSTR, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, FreeLibrary, HANDLE, HMODULE};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::ProcessStatus::EmptyWorkingSet;
use windows::Win32::System::Threading::GetCurrentProcess;
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

/// Encodes a Rust string slice as a NUL-terminated UTF-16 vector for Win32 `*W` APIs.
pub fn to_wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Encodes an [`OsStr`] (such as a [`Path`]) as a NUL-terminated UTF-16 vector.
pub fn os_str_to_wide(value: &OsStr) -> Vec<u16> {
    value.encode_wide().chain(std::iter::once(0)).collect()
}

/// Copies UTF-16 text into a fixed-size Win32 NUL-terminated buffer without
/// splitting UTF-16 surrogate pairs.
pub fn write_wide_fixed<const N: usize>(dst: &mut [u16; N], text: &str) {
    dst.fill(0);
    if N <= 1 {
        return;
    }

    let max_units = N - 1;
    let mut written = 0usize;
    let mut scratch = [0u16; 2];

    for ch in text.chars() {
        let units = ch.encode_utf16(&mut scratch);
        if written + units.len() > max_units {
            break;
        }
        dst[written..written + units.len()].copy_from_slice(units);
        written += units.len();
    }
}

/// RAII wrapper for a Win32 kernel `HANDLE` that closes it on drop.
#[derive(Debug)]
pub struct OwnedHandle(HANDLE);

// Win32 kernel object handles (mutex, event, job object, pipe) are process-wide
// and safe to move or share across threads when synchronization is respected.
unsafe impl Send for OwnedHandle {}
unsafe impl Sync for OwnedHandle {}

impl OwnedHandle {
    /// Wraps a valid kernel handle. Returns `None` if the handle is null or `INVALID_HANDLE_VALUE`.
    pub fn new(handle: HANDLE) -> Option<Self> {
        if handle.is_invalid() {
            None
        } else {
            Some(Self(handle))
        }
    }

    /// Returns the underlying raw `HANDLE`.
    #[inline]
    pub fn raw(&self) -> HANDLE {
        self.0
    }
}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
            self.0 = HANDLE::default();
        }
    }
}

/// RAII guard for single-threaded COM initialization (`COINIT_APARTMENTTHREADED`).
pub struct ComGuard {
    initialized: bool,
}

impl ComGuard {
    pub fn init_apartment() -> Self {
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        Self {
            initialized: hr.is_ok(),
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.initialized {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

/// RAII handle keeping `uxtheme.dll` pinned while native Win11 dark menus are active.
pub struct DarkMenuGuard {
    module: Option<HMODULE>,
}

impl Drop for DarkMenuGuard {
    fn drop(&mut self) {
        if let Some(module) = self.module.take() {
            if !module.is_invalid() {
                unsafe {
                    let _ = FreeLibrary(module);
                }
            }
        }
    }
}

/// Enables Per-Monitor V2 DPI awareness before any window or metric query.
pub fn enable_per_monitor_dpi() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

/// Enables native Windows 11 dark context menus via optional dynamic lookup of
/// `uxtheme.dll` ordinal 135 (`SetPreferredAppMode`) and ordinal 136 (`FlushMenuThemes`).
///
/// Passes `PreferredAppMode::ForceDark` (`2`) so the tray menu always matches
/// CutTool's Dark Frosted Glass theme even if Windows is in Light Mode.
pub fn enable_dark_menus() -> DarkMenuGuard {
    const ORDINAL_SET_PREFERRED_APP_MODE: usize = 135;
    const ORDINAL_FLUSH_MENU_THEMES: usize = 136;
    const PREFERRED_APP_MODE_FORCE_DARK: i32 = 2;

    type SetPreferredAppModeFn = unsafe extern "system" fn(i32) -> i32;
    type FlushMenuThemesFn = unsafe extern "system" fn();

    unsafe {
        let Ok(module) = LoadLibraryW(w!("uxtheme.dll")) else {
            return DarkMenuGuard { module: None };
        };

        if let Some(proc_addr) =
            GetProcAddress(module, PCSTR(ORDINAL_SET_PREFERRED_APP_MODE as *const u8))
        {
            let set_mode: SetPreferredAppModeFn = mem::transmute(proc_addr);
            let _ = set_mode(PREFERRED_APP_MODE_FORCE_DARK);
        }

        if let Some(flush_addr) =
            GetProcAddress(module, PCSTR(ORDINAL_FLUSH_MENU_THEMES as *const u8))
        {
            let flush: FlushMenuThemesFn = mem::transmute(flush_addr);
            flush();
        }

        DarkMenuGuard {
            module: Some(module),
        }
    }
}

/// Trims the current process working set so idle memory stays near the Windows physical floor.
pub fn trim_working_set() {
    unsafe {
        let _ = EmptyWorkingSet(GetCurrentProcess());
    }
}

/// Ensures `dir` exists and opens it in Windows Explorer via `ShellExecuteW`.
pub fn open_directory(dir: &Path) {
    let _ = paths::ensure_dir(dir);
    let wide_dir = os_str_to_wide(dir.as_os_str());
    unsafe {
        let _ = ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(wide_dir.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn to_wide_appends_nul_terminator() {
        let wide = to_wide("CutTool 截图");
        assert_eq!(wide.last(), Some(&0));
        let decoded = String::from_utf16(&wide[..wide.len() - 1]).unwrap();
        assert_eq!(decoded, "CutTool 截图");
    }

    #[test]
    fn write_wide_fixed_truncates_cleanly_without_splitting_surrogates() {
        let mut buf = [0xFFFFu16; 6];
        // "ab" (2 units) + emoji U+1F680 (2 units) + "cd" (2 units) => 5 units max before NUL.
        write_wide_fixed(&mut buf, "ab\u{1F680}cd");
        assert_eq!(buf[5], 0);
        let nul_pos = buf.iter().position(|&u| u == 0).unwrap();
        let decoded = String::from_utf16(&buf[..nul_pos]).unwrap();
        assert_eq!(decoded, "ab\u{1F680}c");

        // Tight boundary where emoji would straddle the limit: must drop entire emoji.
        let mut tight = [0u16; 4]; // max 3 UTF-16 units
        write_wide_fixed(&mut tight, "ab\u{1F680}");
        let nul_pos = tight.iter().position(|&u| u == 0).unwrap();
        let decoded = String::from_utf16(&tight[..nul_pos]).unwrap();
        assert_eq!(decoded, "ab");
    }
}
