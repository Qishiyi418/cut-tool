//! Pure Win32 system tray icon (`Shell_NotifyIconW`) and native dark popup menu
//! (`TrackPopupMenuEx`).

use std::mem;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, GetCursorPos, PostMessageW, SetForegroundWindow,
    TrackPopupMenuEx, MF_SEPARATOR, MF_STRING, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON,
    WM_NULL,
};

use crate::icon::{self, OwnedIcon};
use crate::winutil;

/// Tray icon identifier passed in `NOTIFYICONDATAW::uID`.
const TRAY_ICON_ID: u32 = 1;

/// Tray icon tooltip text.
pub const TRAY_TOOLTIP: &str = "CutTool v3 — 截图 / OCR / 翻译";

const IDM_CAPTURE: usize = 1001;
const IDM_SETTINGS: usize = 1002;
const IDM_OPEN_SAVE_DIR: usize = 1003;
const IDM_RELEASE_AI: usize = 1004;
const IDM_QUIT: usize = 1005;

/// Actions returned when the user selects an item from the tray context menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayMenuAction {
    Capture,
    OpenSettings,
    OpenSaveDir,
    ReleaseAiMemory,
    Quit,
}

/// Owns the notification-area tray icon and ensures clean `NIM_DELETE` on drop.
pub struct TrayIcon {
    hwnd: HWND,
    callback_msg: u32,
    icon: Option<OwnedIcon>,
    visible: bool,
}

impl TrayIcon {
    /// Creates a new `TrayIcon` manager bound to `hwnd` and `callback_msg` (initially hidden).
    pub fn new(hwnd: HWND, callback_msg: u32) -> Self {
        Self {
            hwnd,
            callback_msg,
            icon: None,
            visible: false,
        }
    }

    /// Ensures the tray icon matches `should_show`.
    pub fn sync_visibility(&mut self, should_show: bool) {
        if should_show {
            self.show();
        } else {
            self.hide();
        }
    }

    /// Adds the procedural high-DPI icon to the Windows taskbar notification area.
    pub fn show(&mut self) {
        if self.visible {
            return;
        }
        if self.icon.is_none() {
            self.icon = icon::create_tray_icon_for_system();
        }

        let nid = self.build_notify_data(true);
        let ok = unsafe { Shell_NotifyIconW(NIM_ADD, &nid).as_bool() };
        if ok {
            self.visible = true;
        }
    }

    /// Re-adds the tray icon after Explorer restarts (`TaskbarCreated` broadcast).
    pub fn handle_taskbar_recreated(&mut self) {
        if !self.visible {
            return;
        }
        // Rebuild the icon in case taskbar DPI also changed across Explorer restart.
        self.icon = icon::create_tray_icon_for_system();
        let nid = self.build_notify_data(true);
        unsafe {
            let _ = Shell_NotifyIconW(NIM_ADD, &nid);
        }
    }

    /// Removes the icon from the notification area if currently shown.
    pub fn hide(&mut self) {
        if !self.visible {
            return;
        }
        let nid = self.build_notify_data(false);
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
        }
        self.visible = false;
    }

    fn build_notify_data(&self, include_icon_and_tip: bool) -> NOTIFYICONDATAW {
        let mut nid = NOTIFYICONDATAW {
            cbSize: mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: TRAY_ICON_ID,
            ..Default::default()
        };

        if include_icon_and_tip {
            nid.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
            nid.uCallbackMessage = self.callback_msg;
            if let Some(ref owned_icon) = self.icon {
                nid.hIcon = owned_icon.raw();
            }
            winutil::write_wide_fixed(&mut nid.szTip, TRAY_TOOLTIP);
        }

        nid
    }
}

impl Drop for TrayIcon {
    fn drop(&mut self) {
        self.hide();
    }
}

/// Displays the native dark Win32 tray context menu at the current cursor position
/// and returns the chosen [`TrayMenuAction`], if any.
pub fn show_context_menu(hwnd: HWND, hotkey_label: &str) -> Option<TrayMenuAction> {
    unsafe {
        let hmenu = CreatePopupMenu().ok()?;

        let capture_text = winutil::to_wide(&format!("截图 ({hotkey_label})"));
        let settings_text = winutil::to_wide("打开设置");
        let save_dir_text = winutil::to_wide("打开保存目录");
        let release_ai_text = winutil::to_wide("释放 AI 引擎内存");
        let quit_text = winutil::to_wide("退出 CutTool");

        let _ = AppendMenuW(hmenu, MF_STRING, IDM_CAPTURE, PCWSTR(capture_text.as_ptr()));
        let _ = AppendMenuW(
            hmenu,
            MF_STRING,
            IDM_SETTINGS,
            PCWSTR(settings_text.as_ptr()),
        );
        let _ = AppendMenuW(
            hmenu,
            MF_STRING,
            IDM_OPEN_SAVE_DIR,
            PCWSTR(save_dir_text.as_ptr()),
        );
        let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(
            hmenu,
            MF_STRING,
            IDM_RELEASE_AI,
            PCWSTR(release_ai_text.as_ptr()),
        );
        let _ = AppendMenuW(hmenu, MF_STRING, IDM_QUIT, PCWSTR(quit_text.as_ptr()));

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);

        // Required Win32 sequence so clicking outside dismisses the tray popup menu cleanly.
        let _ = SetForegroundWindow(hwnd);
        let flags = (TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY).0;
        let selected = TrackPopupMenuEx(hmenu, flags, pt.x, pt.y, hwnd, None);
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(hmenu);

        if selected.0 <= 0 {
            return None;
        }
        map_menu_command(selected.0 as usize)
    }
}

fn map_menu_command(cmd_id: usize) -> Option<TrayMenuAction> {
    match cmd_id {
        IDM_CAPTURE => Some(TrayMenuAction::Capture),
        IDM_SETTINGS => Some(TrayMenuAction::OpenSettings),
        IDM_OPEN_SAVE_DIR => Some(TrayMenuAction::OpenSaveDir),
        IDM_RELEASE_AI => Some(TrayMenuAction::ReleaseAiMemory),
        IDM_QUIT => Some(TrayMenuAction::Quit),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_all_menu_command_ids() {
        assert_eq!(map_menu_command(0), None);
        assert_eq!(map_menu_command(IDM_CAPTURE), Some(TrayMenuAction::Capture));
        assert_eq!(
            map_menu_command(IDM_SETTINGS),
            Some(TrayMenuAction::OpenSettings)
        );
        assert_eq!(
            map_menu_command(IDM_OPEN_SAVE_DIR),
            Some(TrayMenuAction::OpenSaveDir)
        );
        assert_eq!(
            map_menu_command(IDM_RELEASE_AI),
            Some(TrayMenuAction::ReleaseAiMemory)
        );
        assert_eq!(map_menu_command(IDM_QUIT), Some(TrayMenuAction::Quit));
        assert_eq!(map_menu_command(9999), None);
    }
}
