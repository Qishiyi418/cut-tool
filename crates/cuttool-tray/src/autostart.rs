//! Windows startup registry synchronization (`HKCU\...\Run` value `"CutTool"`).

use std::env;
use std::path::Path;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
use windows::Win32::System::Registry::{
    RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER,
    KEY_SET_VALUE, REG_SZ,
};

use crate::winutil;

const RUN_SUBKEY: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
const RUN_VALUE_NAME: PCWSTR = w!("CutTool");

/// Formats an executable path as a safely quoted Win32 `Run` registry command string.
///
/// Strips any verbatim `\\?\` prefix that Windows APIs may prepend and wraps the
/// normalized path in double quotes so paths containing spaces launch reliably.
pub fn format_run_command(exe_path: &Path) -> String {
    let raw = exe_path.to_string_lossy();
    let trimmed = raw.trim();
    let without_verbatim = if let Some(unc) = trimmed.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{unc}")
    } else if let Some(local) = trimmed.strip_prefix(r"\\?\") {
        local.to_string()
    } else {
        trimmed.to_string()
    };

    // Strip any accidental surrounding quotes before re-quoting cleanly.
    let unquoted = without_verbatim.trim_matches('"');
    format!("\"{unquoted}\"")
}

/// Synchronizes `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\CutTool`
/// with `settings.auto_launch`.
pub fn sync_auto_launch(enabled: bool) -> Result<(), String> {
    let mut hkey = HKEY::default();
    let open_err = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            RUN_SUBKEY,
            Some(0),
            KEY_SET_VALUE,
            &mut hkey,
        )
    };
    if open_err != ERROR_SUCCESS {
        return Err(format!(
            "RegOpenKeyExW(Run) failed with Win32 error {}",
            open_err.0
        ));
    }

    let result = if enabled {
        match env::current_exe() {
            Ok(exe_path) => {
                let command = format_run_command(&exe_path);
                let wide = winutil::to_wide(&command);
                // Safe byte-slice view of the NUL-terminated UTF-16 buffer for `REG_SZ`.
                let bytes = unsafe {
                    std::slice::from_raw_parts(
                        wide.as_ptr() as *const u8,
                        wide.len() * std::mem::size_of::<u16>(),
                    )
                };
                let set_err =
                    unsafe { RegSetValueExW(hkey, RUN_VALUE_NAME, None, REG_SZ, Some(bytes)) };
                if set_err == ERROR_SUCCESS {
                    Ok(())
                } else {
                    Err(format!(
                        "RegSetValueExW(CutTool) failed with Win32 error {}",
                        set_err.0
                    ))
                }
            }
            Err(err) => Err(format!("failed to resolve current_exe: {err}")),
        }
    } else {
        let del_err = unsafe { RegDeleteValueW(hkey, RUN_VALUE_NAME) };
        if del_err == ERROR_SUCCESS || del_err == ERROR_FILE_NOT_FOUND {
            Ok(())
        } else {
            Err(format!(
                "RegDeleteValueW(CutTool) failed with Win32 error {}",
                del_err.0
            ))
        }
    };

    unsafe {
        let _ = RegCloseKey(hkey);
    }

    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn quotes_standard_and_spaced_executable_paths() {
        let p = PathBuf::from(r"C:\Users\Alice Smith\AppData\Local\Programs\CutTool\cuttool.exe");
        assert_eq!(
            format_run_command(&p),
            r#""C:\Users\Alice Smith\AppData\Local\Programs\CutTool\cuttool.exe""#
        );
    }

    #[test]
    fn strips_verbatim_device_and_unc_prefixes() {
        let local = PathBuf::from(r"\\?\D:\VS code\cuttool\target\release\cuttool.exe");
        assert_eq!(
            format_run_command(&local),
            r#""D:\VS code\cuttool\target\release\cuttool.exe""#
        );

        let unc = PathBuf::from(r"\\?\UNC\server\share\CutTool\cuttool.exe");
        assert_eq!(
            format_run_command(&unc),
            r#""\\server\share\CutTool\cuttool.exe""#
        );
    }

    #[test]
    fn avoids_double_quoting_prequoted_input() {
        let quoted = PathBuf::from(r#""C:\CutTool\cuttool.exe""#);
        assert_eq!(format_run_command(&quoted), r#""C:\CutTool\cuttool.exe""#);
    }
}
