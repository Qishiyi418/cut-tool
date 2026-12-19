//! Cross-module filesystem path resolution for CutTool v3.
//!
//! Portable, zero-C-drive layout (default `D:\CutTool` when `D:\` exists):
//! - Install & binaries: `<root>\` (`cuttool.exe`, `cuttool-ui.exe`, `cuttool-ai.exe`, `DirectML.dll`)
//! - User settings: `<root>\data\settings.json`
//! - Local AI models: `<root>\data\models\`
//! - Local llama-server Vulkan runtime: `<root>\data\runtime\llama\`
//! - SQLite translation cache: `<root>\data\cache\translations.sqlite3`
//! - Clipboard temp PNGs: `<root>\data\temp\Clipboard\`
//! - Default screenshot save dir: `<root>\screenshots\`
//!
//! Root resolution order:
//! 1. `CUTTOOL_HOME` environment variable (if set and non-empty).
//! 2. Directory of the currently running executable (portable mode) when not running
//!    inside a Cargo `target/` build directory.
//! 3. `D:\CutTool` if `D:\` exists on Windows (avoiding any C: drive footprint),
//!    falling back to `%LOCALAPPDATA%\Programs\CutTool` only on single-drive machines.

use std::env;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

/// Optional environment variable overriding the self-contained CutTool root directory.
pub const ENV_CUTTOOL_HOME: &str = "CUTTOOL_HOME";

/// Default self-contained root on D: drive (zero C: drive footprint).
pub const DEFAULT_D_DRIVE_ROOT: &str = r"D:\CutTool";

/// Roaming AppData folder name (legacy v2 fallback reference).
pub const ROAMING_APP_DIR_NAME: &str = "cuttool";

/// Application folder name.
pub const LOCAL_APP_DIR_NAME: &str = "CutTool";

/// Default subfolder name for quick-saved screenshots inside the portable root.
pub const DEFAULT_SAVE_SUBDIR: &str = "screenshots";

/// Filename of the active JSON settings file.
pub const SETTINGS_FILE_NAME: &str = "settings.json";

/// Filename of the one-time legacy v2 backup written during migration.
pub const LEGACY_V2_BACKUP_FILE_NAME: &str = "settings.v2.bak.json";

/// Returns `true` when `dir` looks like a Cargo build output directory
/// (`...\target\debug`, `...\target\release`, `...\target\...\deps`, etc.).
fn is_cargo_target_dir(dir: &Path) -> bool {
    let parts: Vec<String> = dir
        .components()
        .filter_map(|c| match c {
            Component::Normal(os) => os.to_str().map(|s| s.to_ascii_lowercase()),
            _ => None,
        })
        .collect();

    for (idx, part) in parts.iter().enumerate() {
        if part == "target" {
            if let Some(next) = parts.get(idx + 1) {
                if matches!(
                    next.as_str(),
                    "debug" | "release" | "x86_64-pc-windows-msvc" | "aarch64-pc-windows-msvc"
                ) {
                    return true;
                }
            }
        }
    }
    false
}

/// Returns the default self-contained CutTool root directory (portable mode).
///
/// Prefers `CUTTOOL_HOME`, then the running executable's folder when installed outside
/// Cargo's `target/` directory, then `D:\CutTool` when drive `D:\` exists.
pub fn install_dir() -> PathBuf {
    if let Some(override_dir) = env::var_os(ENV_CUTTOOL_HOME) {
        let p = PathBuf::from(override_dir);
        if !p.as_os_str().is_empty() {
            return p;
        }
    }

    if let Some(exe_dir) = executable_dir() {
        if !is_cargo_target_dir(&exe_dir) {
            return exe_dir;
        }
    }

    let d_drive = Path::new(r"D:\");
    if d_drive.is_dir() {
        return PathBuf::from(DEFAULT_D_DRIVE_ROOT);
    }

    if let Some(dir) = dirs::data_local_dir() {
        return dir.join("Programs").join(LOCAL_APP_DIR_NAME);
    }
    if let Some(local) = env::var_os("LOCALAPPDATA") {
        return PathBuf::from(local)
            .join("Programs")
            .join(LOCAL_APP_DIR_NAME);
    }
    PathBuf::from(LOCAL_APP_DIR_NAME)
}

/// Returns the self-contained data directory (`<install_dir>\data`, e.g. `D:\CutTool\data`).
pub fn data_dir() -> PathBuf {
    install_dir().join("data")
}

/// Returns the configuration directory (`<install_dir>\data`, e.g. `D:\CutTool\data`).
pub fn app_data_dir() -> PathBuf {
    data_dir()
}

/// Returns the local application data directory (`<install_dir>\data`, e.g. `D:\CutTool\data`).
pub fn local_data_dir() -> PathBuf {
    data_dir()
}

/// Returns the full path to `settings.json` (`<install_dir>\data\settings.json`).
pub fn settings_path() -> PathBuf {
    app_data_dir().join(SETTINGS_FILE_NAME)
}

/// Returns the default backup path for legacy v2 settings (`<install_dir>\data\settings.v2.bak.json`).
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
/// (`<install_dir>\data\models`).
pub fn models_dir() -> PathBuf {
    local_data_dir().join("models")
}

/// Returns the directory for a specific model ID (`<install_dir>\data\models\<model_id>`).
pub fn model_dir(model_id: &str) -> PathBuf {
    models_dir().join(model_id)
}

/// Returns the local directory storing the extracted `llama-server` Vulkan runtime
/// (`<install_dir>\data\runtime\llama`).
pub fn llama_runtime_dir() -> PathBuf {
    local_data_dir().join("runtime").join("llama")
}

/// Returns the path to the local translation SQLite cache database
/// (`<install_dir>\data\cache\translations.sqlite3`).
pub fn cache_db_path() -> PathBuf {
    local_data_dir().join("cache").join("translations.sqlite3")
}

/// Returns the temporary clipboard PNG persistence directory
/// (`<install_dir>\data\temp\Clipboard` — zero C:\Temp usage).
pub fn clipboard_temp_dir() -> PathBuf {
    local_data_dir().join("temp").join("Clipboard")
}

/// Returns the default screenshot save directory (`<install_dir>\screenshots`).
pub fn default_save_dir() -> PathBuf {
    install_dir().join(DEFAULT_SAVE_SUBDIR)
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
        let custom = PathBuf::from(r"D:\CutTool\data\settings.json");
        let backup = legacy_settings_backup_path_for(&custom);
        assert_eq!(
            backup,
            PathBuf::from(r"D:\CutTool\data\settings.v2.bak.json")
        );
    }

    #[test]
    fn cargo_target_dir_detection_distinguishes_dev_from_portable_install() {
        assert!(is_cargo_target_dir(Path::new(
            r"D:\VS code\cuttool\target\debug\deps"
        )));
        assert!(is_cargo_target_dir(Path::new(
            r"D:\VS code\cuttool\target\release"
        )));
        assert!(!is_cargo_target_dir(Path::new(r"D:\CutTool")));
        assert!(!is_cargo_target_dir(Path::new(r"E:\Tools\CutTool")));
    }

    #[test]
    fn all_runtime_data_paths_live_inside_self_contained_install_root() {
        let root = install_dir();
        let data = data_dir();
        assert!(data.starts_with(&root));
        assert!(models_dir().starts_with(&data));
        assert_eq!(
            model_dir("ppocr-v5-mobile"),
            models_dir().join("ppocr-v5-mobile")
        );
        assert!(llama_runtime_dir().starts_with(&data));
        assert!(cache_db_path().starts_with(&data));
        assert!(clipboard_temp_dir().starts_with(&data));
        assert!(clipboard_temp_dir().ends_with(Path::new("temp").join("Clipboard")));
        assert!(default_save_dir().starts_with(&root));
        assert_eq!(
            default_save_dir().file_name().and_then(|n| n.to_str()),
            Some(DEFAULT_SAVE_SUBDIR)
        );
    }
}
