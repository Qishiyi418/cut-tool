//! CutTool v3 application settings schema, built-in translation provider presets,
//! persistence, and automatic one-time migration from legacy v2 settings.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::hotkey::Hotkey;
use crate::models::MODEL_ID_HY_MT_1_5_1_8B_Q4;
use crate::paths;

/// Current v3 settings JSON schema version.
pub const SETTINGS_SCHEMA_VERSION: u32 = 3;

/// Default AI worker idle exit TTL in seconds (`0` = exit immediately after each task).
pub const DEFAULT_AI_IDLE_TTL_SECS: u32 = 45;

/// Default localhost port for the on-demand local GGUF `llama-server` process.
pub const DEFAULT_LOCAL_LLM_PORT: u16 = 18432;

/// Built-in provider IDs.
pub const PROVIDER_ID_QWEN_MT: &str = "qwen-mt";
pub const PROVIDER_ID_DEEPSEEK: &str = "deepseek";
pub const PROVIDER_ID_GEMINI: &str = "gemini";
pub const PROVIDER_ID_DEEPL: &str = "deepl";
pub const PROVIDER_ID_TENCENT_TMT: &str = "tencent-tmt";
pub const PROVIDER_ID_CUSTOM_OPENAI: &str = "custom-openai";

/// Supported screenshot export formats.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ImageFormat {
    #[default]
    Png,
    Jpg,
}

impl ImageFormat {
    /// Returns the canonical lowercase file extension without leading dot.
    #[inline]
    pub const fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpg => "jpg",
        }
    }

    /// Parses `"jpg"` / `"jpeg"` (case-insensitive) as [`ImageFormat::Jpg`], defaulting to [`ImageFormat::Png`].
    pub fn from_str_lossy(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "jpg" | "jpeg" => Self::Jpg,
            _ => Self::Png,
        }
    }
}

/// Controls what is automatically copied to the clipboard after a translation action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TranslateAutoCopyMode {
    #[default]
    TranslatedText,
    OriginalImage,
    None,
}

/// Local OCR execution backend selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OcrMode {
    /// PP-OCRv5 Mobile ONNX on CPU (~25-75 ms on modern multi-core CPUs, ~20 MB models).
    #[default]
    MobileCpu,
    /// PP-OCRv5 Server ONNX on GPU (DirectML / CUDA, highest local accuracy).
    ServerGpu,
    /// Zero-download Windows WinRT `Windows.Media.Ocr` fallback.
    WinRtFallback,
}

/// Network proxy policy for a cloud OCR or translation provider.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProxyMode {
    /// Follow the Windows system proxy configuration.
    #[default]
    System,
    /// Connect directly, bypassing any system proxy (best for domestic CN APIs).
    Direct,
    /// Use an explicit proxy URL (e.g. `"http://127.0.0.1:7897"`).
    Custom(String),
}

/// Configuration for an OpenAI-compatible vision/LLM endpoint (used for 1-click VLM OCR escalation).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenAiCompatibleConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_vlm_provider_name")]
    pub provider_name: String,
    #[serde(default = "default_vlm_base_url")]
    pub base_url: String,
    #[serde(default)]
    pub api_key: String,
    #[serde(default = "default_vlm_model")]
    pub model: String,
    #[serde(default = "default_direct_proxy")]
    pub proxy_mode: ProxyMode,
}

impl Default for OpenAiCompatibleConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            provider_name: default_vlm_provider_name(),
            base_url: default_vlm_base_url(),
            api_key: String::new(),
            model: default_vlm_model(),
            proxy_mode: default_direct_proxy(),
        }
    }
}

/// Primary translation engine mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TranslateEngine {
    /// Streaming cloud translation provider (0 MB local RAM/VRAM).
    #[default]
    CloudStream,
    /// Local offline GPU GGUF translator (`HY-MT1.5-1.8B` via managed `llama-server`).
    LocalGpu,
}

/// Protocol implementation kind for a cloud translation provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TranslateProviderKind {
    #[default]
    OpenAiCompatible,
    DeepL,
    TencentTmt,
}

/// Configuration for a single cloud translation provider entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TranslateProviderConfig {
    pub id: String,
    pub display_name: String,
    #[serde(default)]
    pub kind: TranslateProviderKind,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub base_url: String,
    /// Primary API key (or Tencent Cloud `SecretId` for [`TranslateProviderKind::TencentTmt`]).
    #[serde(default)]
    pub api_key: String,
    /// Secondary API secret (used for Tencent Cloud `SecretKey` in TC3-HMAC-SHA256 signing).
    #[serde(default)]
    pub api_secret: String,
    /// Cloud region identifier (e.g. `"ap-beijing"` for Tencent Cloud TMT v3).
    #[serde(default)]
    pub region: String,
    /// Model identifier for OpenAI-compatible providers (e.g. `"qwen-mt-flash"`).
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub proxy_mode: ProxyMode,
    #[serde(default = "default_provider_timeout_ms")]
    pub timeout_ms: u64,
    #[serde(default)]
    pub extra_headers: BTreeMap<String, String>,
}

/// Local offline GPU translator configuration (`HY-MT1.5-1.8B` GGUF via `llama-server`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalLlmConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_local_llm_model_id")]
    pub model_id: String,
    /// Number of transformer layers offloaded to GPU (`99` = all layers; `0` = CPU only).
    #[serde(default = "default_gpu_layers")]
    pub gpu_layers: i32,
    /// Localhost HTTP port bound by the managed `llama-server` child process.
    #[serde(default = "default_local_llm_port")]
    pub port: u16,
}

impl Default for LocalLlmConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            model_id: default_local_llm_model_id(),
            gpu_layers: default_gpu_layers(),
            port: default_local_llm_port(),
        }
    }
}

/// Default presentation mode for translation results.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TranslateViewMode {
    /// Floating bilingual side-by-side / stacked frosted card.
    #[default]
    BilingualCard,
    /// In-place translated text boxes rendered over the captured image regions.
    InPlaceOverlay,
}

/// Visual theme for CutTool v3 overlays and floating cards.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AppTheme {
    #[default]
    DarkFrostedGlass,
}

/// Complete CutTool v3 persistent user configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppSettings {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,

    // --- General ---
    #[serde(default = "default_hotkey")]
    pub hotkey: String,
    #[serde(default = "default_true")]
    pub auto_launch: bool,
    #[serde(default = "default_true")]
    pub show_tray: bool,
    #[serde(default = "default_save_dir_string")]
    pub save_dir: String,
    #[serde(default)]
    pub image_format: ImageFormat,
    #[serde(default = "default_true")]
    pub show_translate_window: bool,
    #[serde(default = "default_true")]
    pub auto_copy_on_save: bool,
    #[serde(default = "default_true")]
    pub ocr_auto_copy: bool,
    #[serde(default)]
    pub translate_auto_copy_mode: TranslateAutoCopyMode,

    // --- Process & Memory ---
    /// Seconds of inactivity before `cuttool-ai.exe` exits to reclaim 100% RAM/VRAM (`0` = immediate).
    #[serde(default = "default_ai_idle_ttl_secs")]
    pub ai_idle_ttl_secs: u32,

    // --- OCR ---
    #[serde(default)]
    pub ocr_mode: OcrMode,
    #[serde(default = "default_auto_lang")]
    pub ocr_lang_hint: String,
    #[serde(default)]
    pub vlm_escalation: OpenAiCompatibleConfig,

    // --- Translation ---
    #[serde(default = "default_auto_lang")]
    pub translate_from: String,
    #[serde(default = "default_translate_to")]
    pub translate_to: String,
    #[serde(default)]
    pub default_translate_engine: TranslateEngine,
    #[serde(default = "default_active_provider_id")]
    pub active_provider_id: String,
    #[serde(default = "default_translate_providers")]
    pub providers: Vec<TranslateProviderConfig>,
    #[serde(default)]
    pub local_llm: LocalLlmConfig,

    // --- UI & Result UX ---
    #[serde(default)]
    pub default_translate_view: TranslateViewMode,
    #[serde(default = "default_true")]
    pub anchor_near_selection: bool,
    #[serde(default)]
    pub theme: AppTheme,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            schema_version: SETTINGS_SCHEMA_VERSION,
            hotkey: default_hotkey(),
            auto_launch: true,
            show_tray: true,
            save_dir: default_save_dir_string(),
            image_format: ImageFormat::Png,
            show_translate_window: true,
            auto_copy_on_save: true,
            ocr_auto_copy: true,
            translate_auto_copy_mode: TranslateAutoCopyMode::TranslatedText,
            ai_idle_ttl_secs: DEFAULT_AI_IDLE_TTL_SECS,
            ocr_mode: OcrMode::MobileCpu,
            ocr_lang_hint: default_auto_lang(),
            vlm_escalation: OpenAiCompatibleConfig::default(),
            translate_from: default_auto_lang(),
            translate_to: default_translate_to(),
            default_translate_engine: TranslateEngine::CloudStream,
            active_provider_id: default_active_provider_id(),
            providers: default_translate_providers(),
            local_llm: LocalLlmConfig::default(),
            default_translate_view: TranslateViewMode::BilingualCard,
            anchor_near_selection: true,
            theme: AppTheme::DarkFrostedGlass,
        }
    }
}

impl AppSettings {
    /// Normalizes invalid/missing values and guarantees all built-in provider presets exist.
    pub fn normalize(&mut self) {
        self.schema_version = SETTINGS_SCHEMA_VERSION;

        match Hotkey::normalize(&self.hotkey) {
            Ok(normalized) => self.hotkey = normalized,
            Err(_) => self.hotkey = default_hotkey(),
        }

        let trimmed_save_dir = self.save_dir.trim();
        if trimmed_save_dir.is_empty() {
            self.save_dir = default_save_dir_string();
        } else if trimmed_save_dir.len() != self.save_dir.len() {
            self.save_dir = trimmed_save_dir.to_string();
        }

        if self.ocr_lang_hint.trim().is_empty() {
            self.ocr_lang_hint = default_auto_lang();
        }
        if self.translate_from.trim().is_empty() {
            self.translate_from = default_auto_lang();
        }
        if self.translate_to.trim().is_empty() {
            self.translate_to = default_translate_to();
        }

        for preset in default_translate_providers() {
            if !self.providers.iter().any(|p| p.id == preset.id) {
                self.providers.push(preset);
            }
        }

        if !self
            .providers
            .iter()
            .any(|p| p.id == self.active_provider_id)
        {
            self.active_provider_id = default_active_provider_id();
        }

        if self.local_llm.model_id.trim().is_empty() {
            self.local_llm.model_id = default_local_llm_model_id();
        }
        if self.local_llm.port == 0 {
            self.local_llm.port = DEFAULT_LOCAL_LLM_PORT;
        }
        if self.local_llm.gpu_layers < 0 {
            self.local_llm.gpu_layers = 0;
        }
    }

    /// Returns the currently selected cloud translation provider, if found.
    pub fn active_provider(&self) -> Option<&TranslateProviderConfig> {
        self.provider_by_id(&self.active_provider_id)
    }

    /// Looks up a translation provider configuration by its ID.
    pub fn provider_by_id(&self, id: &str) -> Option<&TranslateProviderConfig> {
        self.providers.iter().find(|p| p.id == id)
    }

    /// Looks up a mutable translation provider configuration by its ID.
    pub fn provider_by_id_mut(&mut self, id: &str) -> Option<&mut TranslateProviderConfig> {
        self.providers.iter_mut().find(|p| p.id == id)
    }

    /// Builds a normalized v3 [`AppSettings`] from a legacy v2 settings payload,
    /// preserving all user preferences.
    pub fn from_legacy_v2(legacy: &LegacyV2Settings) -> Self {
        let mut settings = Self::default();

        if let Some(ref hotkey) = legacy.hotkey {
            if let Ok(normalized) = Hotkey::normalize(hotkey) {
                settings.hotkey = normalized;
            }
        }
        if let Some(auto_launch) = legacy.auto_launch {
            settings.auto_launch = auto_launch;
        }
        if let Some(show_tray) = legacy.show_tray {
            settings.show_tray = show_tray;
        }
        if let Some(ref save_dir) = legacy.save_dir {
            let trimmed = save_dir.trim();
            if !trimmed.is_empty() {
                settings.save_dir = trimmed.to_string();
            }
        }
        if let Some(ref fmt) = legacy.image_format {
            settings.image_format = ImageFormat::from_str_lossy(fmt);
        }
        if let Some(show_translate_window) = legacy.show_translate_window {
            settings.show_translate_window = show_translate_window;
        }
        if let Some(auto_copy) = legacy.auto_copy {
            settings.auto_copy_on_save = auto_copy;
        }
        if let Some(ref from) = legacy.translate_from {
            let trimmed = from.trim();
            if !trimmed.is_empty() {
                settings.translate_from = trimmed.to_string();
            }
        }
        if let Some(ref to) = legacy.translate_to {
            let trimmed = to.trim();
            if !trimmed.is_empty() {
                settings.translate_to = trimmed.to_string();
            }
        }

        settings.normalize();
        settings
    }
}

/// Returns the 6 built-in CutTool v3 cloud translation provider presets.
pub fn default_translate_providers() -> Vec<TranslateProviderConfig> {
    vec![
        TranslateProviderConfig {
            id: PROVIDER_ID_QWEN_MT.to_string(),
            display_name: "Alibaba Qwen-MT (DashScope)".to_string(),
            kind: TranslateProviderKind::OpenAiCompatible,
            enabled: true,
            base_url: "https://dashscope.aliyuncs.com/compatible-mode/v1".to_string(),
            api_key: String::new(),
            api_secret: String::new(),
            region: String::new(),
            model: "qwen-mt-flash".to_string(),
            proxy_mode: ProxyMode::Direct,
            timeout_ms: default_provider_timeout_ms(),
            extra_headers: BTreeMap::new(),
        },
        TranslateProviderConfig {
            id: PROVIDER_ID_DEEPSEEK.to_string(),
            display_name: "DeepSeek".to_string(),
            kind: TranslateProviderKind::OpenAiCompatible,
            enabled: true,
            base_url: "https://api.deepseek.com/v1".to_string(),
            api_key: String::new(),
            api_secret: String::new(),
            region: String::new(),
            model: "deepseek-chat".to_string(),
            proxy_mode: ProxyMode::Direct,
            timeout_ms: default_provider_timeout_ms(),
            extra_headers: BTreeMap::new(),
        },
        TranslateProviderConfig {
            id: PROVIDER_ID_GEMINI.to_string(),
            display_name: "Google Gemini".to_string(),
            kind: TranslateProviderKind::OpenAiCompatible,
            enabled: true,
            base_url: "https://generativelanguage.googleapis.com/v1beta/openai".to_string(),
            api_key: String::new(),
            api_secret: String::new(),
            region: String::new(),
            model: "gemini-2.5-flash-lite".to_string(),
            proxy_mode: ProxyMode::System,
            timeout_ms: default_provider_timeout_ms(),
            extra_headers: BTreeMap::new(),
        },
        TranslateProviderConfig {
            id: PROVIDER_ID_DEEPL.to_string(),
            display_name: "DeepL (Free / Pro)".to_string(),
            kind: TranslateProviderKind::DeepL,
            enabled: true,
            base_url: "https://api-free.deepl.com/v2/translate".to_string(),
            api_key: String::new(),
            api_secret: String::new(),
            region: String::new(),
            model: String::new(),
            proxy_mode: ProxyMode::System,
            timeout_ms: default_provider_timeout_ms(),
            extra_headers: BTreeMap::new(),
        },
        TranslateProviderConfig {
            id: PROVIDER_ID_TENCENT_TMT.to_string(),
            display_name: "Tencent Cloud TMT v3".to_string(),
            kind: TranslateProviderKind::TencentTmt,
            enabled: true,
            base_url: "https://tmt.tencentcloudapi.com".to_string(),
            api_key: String::new(),
            api_secret: String::new(),
            region: "ap-beijing".to_string(),
            model: String::new(),
            proxy_mode: ProxyMode::Direct,
            timeout_ms: default_provider_timeout_ms(),
            extra_headers: BTreeMap::new(),
        },
        TranslateProviderConfig {
            id: PROVIDER_ID_CUSTOM_OPENAI.to_string(),
            display_name: "Custom OpenAI-Compatible".to_string(),
            kind: TranslateProviderKind::OpenAiCompatible,
            enabled: false,
            base_url: "https://api.openai.com/v1".to_string(),
            api_key: String::new(),
            api_secret: String::new(),
            region: String::new(),
            model: "gpt-4o-mini".to_string(),
            proxy_mode: ProxyMode::System,
            timeout_ms: default_provider_timeout_ms(),
            extra_headers: BTreeMap::new(),
        },
    ]
}

/// Legacy CutTool v2.x `%APPDATA%\cuttool\settings.json` schema (`camelCase`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LegacyV2Settings {
    pub auto_copy: Option<bool>,
    pub auto_launch: Option<bool>,
    pub hotkey: Option<String>,
    pub image_format: Option<String>,
    pub save_dir: Option<String>,
    pub show_translate_window: Option<bool>,
    pub show_tray: Option<bool>,
    pub translate_from: Option<String>,
    pub translate_to: Option<String>,
}

/// Result returned by [`SettingsStore::load_detailed`], including migration metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsLoadReport {
    pub settings: AppSettings,
    pub migrated_from_v2: bool,
    pub backup_path: Option<PathBuf>,
    pub created_default: bool,
}

/// Errors encountered while loading, migrating, or saving settings.
#[derive(Debug, Error)]
pub enum SettingsError {
    #[error("settings I/O error at {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("failed to parse settings JSON at {path}: {source}")]
    Json {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error("settings JSON root at {path} must be an object")]
    InvalidRoot { path: PathBuf },
}

/// Persistent file store for [`AppSettings`] with automatic v2 -> v3 migration.
#[derive(Debug, Clone)]
pub struct SettingsStore {
    path: PathBuf,
}

impl SettingsStore {
    /// Creates a store pointing to the default `%APPDATA%\cuttool\settings.json`.
    pub fn new() -> Self {
        Self {
            path: paths::settings_path(),
        }
    }

    /// Creates a store backed by an explicit path (useful for tests or portable mode).
    pub fn with_path(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// Returns the path of the active settings file.
    #[inline]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Returns the path used for the one-time legacy v2 backup (`settings.v2.bak.json`).
    #[inline]
    pub fn backup_path(&self) -> PathBuf {
        paths::legacy_settings_backup_path_for(&self.path)
    }

    /// Loads settings, automatically migrating legacy v2 JSON to v3 if detected.
    pub fn load(&self) -> Result<AppSettings, SettingsError> {
        Ok(self.load_detailed()?.settings)
    }

    /// Loads settings and falls back to normalized defaults on any I/O or parse error.
    pub fn load_or_default(&self) -> AppSettings {
        self.load().unwrap_or_default()
    }

    /// Loads settings and returns migration/creation metadata.
    ///
    /// When a legacy v2 JSON file is detected:
    /// 1. Copies the exact original bytes to `settings.v2.bak.json` (only if the backup
    ///    does not already exist, so re-running never overwrites the original backup).
    /// 2. Converts preserved v2 values into a normalized v3 [`AppSettings`].
    /// 3. Atomically writes the upgraded v3 JSON back to [`Self::path`].
    pub fn load_detailed(&self) -> Result<SettingsLoadReport, SettingsError> {
        let raw_bytes = match fs::read(&self.path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                let mut settings = AppSettings::default();
                settings.normalize();
                return Ok(SettingsLoadReport {
                    settings,
                    migrated_from_v2: false,
                    backup_path: None,
                    created_default: true,
                });
            }
            Err(source) => {
                return Err(SettingsError::Io {
                    path: self.path.clone(),
                    source,
                });
            }
        };

        let raw_text = String::from_utf8_lossy(&raw_bytes);
        let stripped = raw_text.strip_prefix('\u{feff}').unwrap_or(&raw_text);
        let value: serde_json::Value =
            serde_json::from_str(stripped).map_err(|source| SettingsError::Json {
                path: self.path.clone(),
                source,
            })?;

        let obj = value
            .as_object()
            .ok_or_else(|| SettingsError::InvalidRoot {
                path: self.path.clone(),
            })?;

        if is_legacy_v2_object(obj) {
            let legacy: LegacyV2Settings =
                serde_json::from_value(value).map_err(|source| SettingsError::Json {
                    path: self.path.clone(),
                    source,
                })?;
            let settings = AppSettings::from_legacy_v2(&legacy);

            let backup = self.backup_path();
            if !backup.exists() {
                paths::ensure_parent_dir(&backup).map_err(|source| SettingsError::Io {
                    path: backup.clone(),
                    source,
                })?;
                fs::write(&backup, &raw_bytes).map_err(|source| SettingsError::Io {
                    path: backup.clone(),
                    source,
                })?;
            }

            self.save(&settings)?;

            return Ok(SettingsLoadReport {
                settings,
                migrated_from_v2: true,
                backup_path: Some(backup),
                created_default: false,
            });
        }

        let mut settings: AppSettings =
            serde_json::from_value(value).map_err(|source| SettingsError::Json {
                path: self.path.clone(),
                source,
            })?;
        settings.normalize();

        Ok(SettingsLoadReport {
            settings,
            migrated_from_v2: false,
            backup_path: None,
            created_default: false,
        })
    }

    /// Normalizes and atomically writes `settings` as formatted UTF-8 JSON.
    pub fn save(&self, settings: &AppSettings) -> Result<(), SettingsError> {
        let mut normalized = settings.clone();
        normalized.normalize();

        paths::ensure_parent_dir(&self.path).map_err(|source| SettingsError::Io {
            path: self.path.clone(),
            source,
        })?;

        let mut bytes =
            serde_json::to_vec_pretty(&normalized).map_err(|source| SettingsError::Json {
                path: self.path.clone(),
                source,
            })?;
        bytes.push(b'\n');

        let tmp_path = temp_path_for(&self.path);
        fs::write(&tmp_path, &bytes).map_err(|source| SettingsError::Io {
            path: tmp_path.clone(),
            source,
        })?;

        if let Err(source) = fs::rename(&tmp_path, &self.path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(SettingsError::Io {
                path: self.path.clone(),
                source,
            });
        }

        Ok(())
    }
}

impl Default for SettingsStore {
    fn default() -> Self {
        Self::new()
    }
}

fn is_legacy_v2_object(obj: &serde_json::Map<String, serde_json::Value>) -> bool {
    if obj.contains_key("schema_version") {
        return false;
    }

    const V2_CAMEL_KEYS: &[&str] = &[
        "autoCopy",
        "autoLaunch",
        "imageFormat",
        "saveDir",
        "showTranslateWindow",
        "showTray",
        "translateFrom",
        "translateTo",
    ];

    if V2_CAMEL_KEYS.iter().any(|key| obj.contains_key(*key)) {
        return true;
    }

    const V3_SNAKE_KEYS: &[&str] = &[
        "auto_launch",
        "show_tray",
        "save_dir",
        "image_format",
        "show_translate_window",
        "auto_copy_on_save",
        "ocr_auto_copy",
        "translate_auto_copy_mode",
        "ai_idle_ttl_secs",
        "ocr_mode",
        "providers",
        "local_llm",
    ];

    !V3_SNAKE_KEYS.iter().any(|key| obj.contains_key(*key)) && obj.contains_key("hotkey")
}

fn temp_path_for(path: &Path) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(".tmp");
    PathBuf::from(os)
}

fn default_schema_version() -> u32 {
    SETTINGS_SCHEMA_VERSION
}

fn default_hotkey() -> String {
    Hotkey::DEFAULT_STR.to_string()
}

fn default_true() -> bool {
    true
}

fn default_save_dir_string() -> String {
    paths::default_save_dir().to_string_lossy().into_owned()
}

fn default_ai_idle_ttl_secs() -> u32 {
    DEFAULT_AI_IDLE_TTL_SECS
}

fn default_auto_lang() -> String {
    "auto".to_string()
}

fn default_translate_to() -> String {
    "zh-CN".to_string()
}

fn default_active_provider_id() -> String {
    PROVIDER_ID_QWEN_MT.to_string()
}

fn default_provider_timeout_ms() -> u64 {
    15_000
}

fn default_vlm_provider_name() -> String {
    "Qwen-VL (DashScope)".to_string()
}

fn default_vlm_base_url() -> String {
    "https://dashscope.aliyuncs.com/compatible-mode/v1".to_string()
}

fn default_vlm_model() -> String {
    "qwen-vl-plus".to_string()
}

fn default_direct_proxy() -> ProxyMode {
    ProxyMode::Direct
}

fn default_local_llm_model_id() -> String {
    MODEL_ID_HY_MT_1_5_1_8B_Q4.to_string()
}

fn default_gpu_layers() -> i32 {
    99
}

fn default_local_llm_port() -> u16 {
    DEFAULT_LOCAL_LLM_PORT
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!(
            "cuttool-common-settings-{}-{}-{}",
            label,
            std::process::id(),
            nanos
        ))
    }

    #[test]
    fn defaults_include_all_six_provider_presets() {
        let settings = AppSettings::default();
        assert_eq!(settings.schema_version, 3);
        assert_eq!(settings.hotkey, "Ctrl+Shift+A");
        assert!(settings.auto_launch);
        assert!(settings.show_tray);
        assert!(settings.show_translate_window);
        assert!(settings.auto_copy_on_save);
        assert!(settings.ocr_auto_copy);
        assert_eq!(
            settings.translate_auto_copy_mode,
            TranslateAutoCopyMode::TranslatedText
        );
        assert_eq!(settings.ai_idle_ttl_secs, 45);
        assert_eq!(settings.ocr_mode, OcrMode::MobileCpu);
        assert_eq!(
            settings.default_translate_engine,
            TranslateEngine::CloudStream
        );
        assert_eq!(settings.active_provider_id, PROVIDER_ID_QWEN_MT);
        assert_eq!(settings.local_llm.model_id, MODEL_ID_HY_MT_1_5_1_8B_Q4);
        assert_eq!(
            settings.default_translate_view,
            TranslateViewMode::BilingualCard
        );
        assert!(settings.anchor_near_selection);
        assert_eq!(settings.theme, AppTheme::DarkFrostedGlass);

        let ids: Vec<&str> = settings.providers.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "qwen-mt",
                "deepseek",
                "gemini",
                "deepl",
                "tencent-tmt",
                "custom-openai",
            ]
        );
        assert_eq!(
            settings.provider_by_id("qwen-mt").unwrap().proxy_mode,
            ProxyMode::Direct
        );
        assert_eq!(
            settings.provider_by_id("gemini").unwrap().proxy_mode,
            ProxyMode::System
        );
    }

    #[test]
    fn migrates_legacy_v2_json_preserving_values_and_writing_backup_once() {
        let dir = unique_temp_dir("migrate");
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("settings.json");

        let legacy_json = r#"{"autoCopy":false,"autoLaunch":true,"hotkey":"alt + shift + q","imageFormat":"jpg","saveDir":"C:\\Users\\Demo\\Desktop\\CUT-image","showTranslateWindow":false,"showTray":true,"translateFrom":"en","translateTo":"ja"}"#;
        fs::write(&file, legacy_json).unwrap();

        let store = SettingsStore::with_path(&file);
        let report = store.load_detailed().unwrap();

        assert!(report.migrated_from_v2);
        assert!(!report.created_default);
        let backup = report.backup_path.unwrap();
        assert!(backup.is_file());
        assert_eq!(fs::read_to_string(&backup).unwrap(), legacy_json);

        let s = report.settings;
        assert_eq!(s.schema_version, 3);
        assert_eq!(s.hotkey, "Alt+Shift+Q");
        assert!(!s.auto_copy_on_save);
        assert!(s.auto_launch);
        assert_eq!(s.image_format, ImageFormat::Jpg);
        assert_eq!(s.save_dir, r"C:\Users\Demo\Desktop\CUT-image");
        assert!(!s.show_translate_window);
        assert!(s.show_tray);
        assert_eq!(s.translate_from, "en");
        assert_eq!(s.translate_to, "ja");
        assert_eq!(s.providers.len(), 6);

        // Reloading the upgraded file must NOT re-trigger migration or overwrite backup.
        let second = store.load_detailed().unwrap();
        assert!(!second.migrated_from_v2);
        assert_eq!(second.settings, s);
        assert_eq!(fs::read_to_string(&backup).unwrap(), legacy_json);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn round_trips_v3_settings_including_custom_proxy_and_vlm() {
        let dir = unique_temp_dir("roundtrip");
        let file = dir.join("settings.json");
        let store = SettingsStore::with_path(&file);

        let mut settings = AppSettings::default();
        settings.ai_idle_ttl_secs = 0;
        settings.ocr_mode = OcrMode::ServerGpu;
        settings.vlm_escalation.enabled = true;
        settings.vlm_escalation.api_key = "sk-test".to_string();
        settings.vlm_escalation.proxy_mode = ProxyMode::Custom("http://127.0.0.1:7897".to_string());
        settings.default_translate_view = TranslateViewMode::InPlaceOverlay;
        settings.translate_auto_copy_mode = TranslateAutoCopyMode::OriginalImage;
        settings.provider_by_id_mut("qwen-mt").unwrap().api_key = "sk-qwen".to_string();

        store.save(&settings).unwrap();
        let loaded = store.load().unwrap();
        assert_eq!(loaded, settings);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn normalize_repairs_invalid_hotkey_and_restores_missing_presets() {
        let mut settings = AppSettings::default();
        settings.hotkey = "invalid-key".to_string();
        settings.providers.retain(|p| p.id == "deepseek");
        settings.active_provider_id = "removed-provider".to_string();
        settings.save_dir = "   ".to_string();

        settings.normalize();

        assert_eq!(settings.hotkey, "Ctrl+Shift+A");
        assert_eq!(settings.providers.len(), 6);
        assert_eq!(settings.active_provider_id, PROVIDER_ID_QWEN_MT);
        assert!(!settings.save_dir.is_empty());
    }

    #[test]
    fn migrates_legacy_v2_json_with_utf8_bom() {
        let dir = unique_temp_dir("bom");
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("settings.json");

        let legacy_with_bom =
            "\u{feff}{\"autoCopy\":true,\"saveDir\":\"D:\\\\Captures\",\"translateFrom\":\"auto\",\"translateTo\":\"zh-CN\"}";
        fs::write(&file, legacy_with_bom.as_bytes()).unwrap();

        let store = SettingsStore::with_path(&file);
        let report = store.load_detailed().unwrap();
        assert!(report.migrated_from_v2);
        assert_eq!(report.settings.save_dir, r"D:\Captures");
        assert!(report.settings.auto_copy_on_save);

        let _ = fs::remove_dir_all(&dir);
    }
}
