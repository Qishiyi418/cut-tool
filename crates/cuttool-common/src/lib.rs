//! Shared domain models, configuration, IPC protocol, filesystem paths,
//! Win32 hotkey parsing, and model registry definitions for CutTool v3.
//!
//! This crate is intentionally kept free of GUI, GPU, ONNX, and async runtime
//! dependencies so that the resident tray binary (`cuttool.exe`) remains tiny
//! (~1.5-3 MB idle working set).

pub mod hotkey;
pub mod ipc;
pub mod models;
pub mod paths;
pub mod settings;

pub use hotkey::{Hotkey, HotkeyError, Modifiers};
pub use ipc::{
    AiEvent, AiRequest, DownloadStatus, ImagePayload, IpcError, OcrLine, OcrResult, TrayCommand,
    TrayResponse, AI_PIPE_NAME, TRAY_PIPE_NAME,
};
pub use models::{InstallStatus, ModelArtifact, ModelInstallState, ModelKind, ModelSpec};
pub use settings::{
    AppSettings, AppTheme, ImageFormat, LegacyV2Settings, LocalLlmConfig, OcrMode,
    OpenAiCompatibleConfig, ProxyMode, SettingsError, SettingsLoadReport, SettingsStore,
    TranslateAutoCopyMode, TranslateEngine, TranslateProviderConfig, TranslateProviderKind,
    TranslateViewMode, SETTINGS_SCHEMA_VERSION,
};
