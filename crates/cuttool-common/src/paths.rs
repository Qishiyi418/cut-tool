//! Cross-module filesystem path resolution for CutTool v3.
//!
//! Layout on Windows:
//! - Roaming user settings: `%APPDATA%\cuttool\settings.json` (preserves v2 path for seamless migration)
//! - Local heavy data (models, SQLite cache): `%LOCALAPPDATA%\CutTool\`
//! - Clipboard temp PNGs: `%TEMP%\CutTool\Clipboard\`
//! - Default install dir: `%LOCALAPPDATA%\Programs\CutTool\`

use std::env;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Roaming AppData folder name (kept lowercase `"cuttool"` for v2 compatibility).
pub const ROAMING_APP_DIR_NAME: &str = "cuttool";

/// LocalAppData folder name for heavy local artifacts (models, caches, logs).
pub const LOCAL_APP_DIR_NAME: &str = "CutTool";

/// Default subfolder created inside Pictures / Desktop for quick-saved screenshots.
pub const DEFAULT_SAVE_SUBDIR: &str = "CUT-image";

/// Filename of the active JSON settings file.
pub const SETTINGS_FILE_NAME: &str = "settings.json";

/// Filename of the one-time legacy v2 backup written during migration.
pub const LEGACY_V2_BACKUP_FILE_NAME: &str = "settings.v2.bak.json";

/// Returns the roaming configuration directory (`%APPDATA%\cuttool`).
pub fn app_data_dir() -> PathBuf {
    if let Some(dir) = dirs::config_dir() {
        return dir.join(ROAMING_APP_DIR_NAME);
    }
    if let Some(appdata) = env::var_os("APPDATA") {
        return PathBuf::from(appdata).join(ROAMING_APP_DIR_NAME);
    }
    env::temp_dir().join(ROAMING_APP_DIR_NAME)
}

/// Returns the local application data directory (`%LOCALAPPDATA%\CutTool`).
pub fn local_data_dir() -> PathBuf {
    if let Some(dir) = dirs::data_local_dir() {
        return dir.join(LOCAL_APP_DIR_NAME);
    }
    if let Some(local) = env::var_os("LOCALAPPDATA") {
        return PathBuf::from(local).join(LOCAL_APP_DIR_NAME);
    }
    app_data_dir()
}

/// Returns the full path to `settings.json` (`%APPDATA%\cuttool\settings.json`).
pub fn settings_path() -> PathBuf {
    app_data_dir().join(SETTINGS_FILE_NAME)
}

/// Returns the default backup path for legacy v2 settings (`%APPDATA%\cuttool\settings.v2.bak.json`).
pub fn legacy_settings_backup_path() -> PathBuf {
    legacy_settings_backup_path_for(&settings_path())
}

/// Returns the legacy v2 backup path alongside a specific `settings.json` path.
pub fn legacy_settings_backup_path_for(settings_file: &Path) -> PathBuf {
    match settings_file.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(LEGACY_V2_BACKUP_FILE_NAME),
        _ => PathBuf::from(LEGACY_V2_BACKUP_FILE_NAME),
    }
}

/// Returns the local directory storing downloaded OCR and local LLM models
/// (`%LOCALAPPDATA%\CutTool\models`).
pub fn models_dir() -> PathBuf {
    local_data_dir().join("models")
}

/// Returns the directory for a specific model ID (`%LOCALAPPDATA%\CutTool\models\<model_id>`).
pub fn model_dir(model_id: &str) -> PathBuf {
    models_dir().join(model_id)
}

/// Returns the local directory storing the extracted `llama-server` Vulkan runtime
/// (`%LOCALAPPDATA%\CutTool\runtime\llama`).
pub fn llama_runtime_dir() -> PathBuf {
    local_data_dir().join("runtime").join("llama")
}

/// Returns the path to the local translation SQLite cache database
/// (`%LOCALAPPDATA%\CutTool\cache\translations.sqlite3`).
pub fn cache_db_path() -> PathBuf {
    local_data_dir().join("cache").join("translations.sqlite3")
}

/// Returns the temporary clipboard PNG persistence directory
/// (`%TEMP%\CutTool\Clipboard`).
pub fn clipboard_temp_dir() -> PathBuf {
    env::temp_dir().join(LOCAL_APP_DIR_NAME).join("Clipboard")
}

/// Returns the default user-scoped installation directory
/// (`%LOCALAPPDATA%\Programs\CutTool`).
pub fn install_dir() -> PathBuf {
    if let Some(dir) = dirs::data_local_dir() {
        return dir.join("Programs").join(LOCAL_APP_DIR_NAME);
    }
    if let Some(local) = env::var_os("LOCALAPPDATA") {
        return PathBuf::from(local)
            .join("Programs")
            .join(LOCAL_APP_DIR_NAME);
    }
    local_data_dir()
}

/// Returns the default screenshot save directory (`<Pictures>\CUT-image`,
/// falling back to `<Desktop>\CUT-image` or `<Home>\Pictures\CUT-image`).
pub fn default_save_dir() -> PathBuf {
    if let Some(pictures) = dirs::picture_dir() {
        return pictures.join(DEFAULT_SAVE_SUBDIR);
    }
    if let Some(desktop) = dirs::desktop_dir() {
        return desktop.join(DEFAULT_SAVE_SUBDIR);
    }
    if let Some(home) = dirs::home_dir() {
        return home.join("Pictures").join(DEFAULT_SAVE_SUBDIR);
    }
    local_data_dir().join(DEFAULT_SAVE_SUBDIR)
}

/// Returns the directory containing the currently running executable, if available.
pub fn executable_dir() -> Option<PathBuf> {
    env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
}

/// Resolves a companion CutTool binary (e.g. `"cuttool-ai.exe"` or `"cuttool-ui.exe"`).
///
/// Prefers the directory of the currently running executable so dev builds
/// (`target/debug`, `target/release`) and portable distributions work seamlessly,
/// falling back to [`install_dir()`] when a sibling file is not present.
pub fn sibling_binary_path(exe_name: &str) -> PathBuf {
    if let Some(dir) = executable_dir() {
        let candidate = dir.join(exe_name);
        if candidate.is_file() {
            return candidate;
        }
    }
    let installed = install_dir().join(exe_name);
    if installed.is_file() {
        return installed;
    }
    executable_dir().unwrap_or_else(install_dir).join(exe_name)
}

/// Creates `dir` and all missing parent directories.
pub fn ensure_dir(dir: &Path) -> io::Result<()> {
    fs::create_dir_all(dir)
}

/// Creates the parent directory of `file_path` if it does not already exist.
pub fn ensure_parent_dir(file_path: &Path) -> io::Result<()> {
    if let Some(parent) = file_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_and_backup_paths_share_parent_dir() {
        let s = settings_path();
        let b = legacy_settings_backup_path();
        assert_eq!(
            s.file_name().and_then(|n| n.to_str()),
            Some("settings.json")
        );
        assert_eq!(
            b.file_name().and_then(|n| n.to_str()),
            Some("settings.v2.bak.json")
        );
        assert_eq!(s.parent(), b.parent());
        assert_eq!(s.parent(), Some(app_data_dir().as_path()));
    }

    #[test]
    fn custom_settings_backup_path_stays_in_same_dir() {
        let custom = PathBuf::from(r"C:\Temp\cuttool-test\settings.json");
        let backup = legacy_settings_backup_path_for(&custom);
        assert_eq!(
            backup,
            PathBuf::from(r"C:\Temp\cuttool-test\settings.v2.bak.json")
        );
    }

    #[test]
    fn model_and_cache_paths_live_under_local_data() {
        let local = local_data_dir();
        assert!(models_dir().starts_with(&local));
        assert_eq!(
            model_dir("ppocr-v5-mobile"),
            models_dir().join("ppocr-v5-mobile")
        );
        assert!(cache_db_path().starts_with(&local));
        assert!(clipboard_temp_dir().ends_with(Path::new("CutTool").join("Clipboard")));
        assert!(install_dir().ends_with(Path::new("Programs").join("CutTool")));
        assert_eq!(
            default_save_dir().file_name().and_then(|n| n.to_str()),
            Some(DEFAULT_SAVE_SUBDIR)
        );
    }
}
