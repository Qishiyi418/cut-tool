//! Streaming cloud and local GPU translation engine for CutTool v3.
//!
//! Provides:
//! - Persistent WAL-mode SQLite SHA-256 hash cache (`cache`)
//! - Per-provider proxy-aware HTTP/2 connection pool (`http_pool`)
//! - Cloud streaming translators: OpenAI-compatible (Qwen-MT, DeepSeek, Gemini, Custom),
//!   DeepL Free/Pro, and Tencent Cloud TMT v3 with TC3-HMAC-SHA256 signing (`cloud`)
//! - Managed local GPU offline translator via `HY-MT1.5-1.8B` GGUF + `llama-server.exe` (`local_llm`)
//! - Resumable multi-mirror model downloader with SHA-256 verification and ZIP extraction (`downloader`)

pub mod cache;
pub mod cloud;
pub mod downloader;
pub mod http_pool;
pub mod local_llm;

use std::time::Instant;

use cuttool_common::ipc::error_codes;
use cuttool_common::models::MODEL_ID_HY_MT_1_5_1_8B_Q4;
pub use cuttool_common::settings::{
    AppSettings, LocalLlmConfig, ProxyMode, TranslateEngine, TranslateProviderConfig,
    TranslateProviderKind,
};
use thiserror::Error;
use tracing::{debug, warn};

use crate::cache::{compute_cache_key, TranslationCache};
use crate::downloader::ModelDownloader;
use crate::http_pool::HttpClientPool;
use crate::local_llm::LocalLlmManager;

/// Crate version marker.
pub const CRATE_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Errors produced by translation, caching, local runtime management, or model downloads.
#[derive(Debug, Error)]
pub enum TranslateError {
    #[error("invalid translation configuration: {0}")]
    InvalidConfig(String),
    #[error("authentication failed: {0}")]
    AuthFailed(String),
    #[error("model '{model_id}' is not installed (missing: {missing:?})")]
    ModelNotInstalled {
        model_id: String,
        missing: Vec<String>,
    },
    #[error("local inference runtime failed: {0}")]
    LocalRuntimeFailed(String),
    #[error("network error: {0}")]
    Network(String),
    #[error("provider '{provider}' error (HTTP {status}): {message}")]
    ProviderError {
        provider: String,
        status: u16,
        message: String,
    },
    #[error("failed to parse provider response: {0}")]
    ParseError(String),
    #[error("translation cache error: {0}")]
    Cache(String),
    #[error("model download failed: {0}")]
    DownloadFailed(String),
    #[error("operation cancelled")]
    Cancelled,
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

impl TranslateError {
    /// Maps this error to a canonical [`cuttool_common::ipc::error_codes`] string.
    pub fn error_code(&self) -> &'static str {
        match self {
            Self::InvalidConfig(_) => error_codes::INVALID_REQUEST,
            Self::AuthFailed(_) => error_codes::AUTH_FAILED,
            Self::ModelNotInstalled { .. } => error_codes::MODEL_NOT_INSTALLED,
            Self::LocalRuntimeFailed(_) => error_codes::MODEL_LOAD_FAILED,
            Self::Network(_) => error_codes::NETWORK_ERROR,
            Self::ProviderError { status, .. } => {
                if *status == 401 || *status == 403 {
                    error_codes::AUTH_FAILED
                } else {
                    error_codes::TRANSLATE_FAILED
                }
            }
            Self::ParseError(_) => error_codes::TRANSLATE_FAILED,
            Self::Cache(_) => error_codes::INTERNAL_ERROR,
            Self::DownloadFailed(_) => error_codes::DOWNLOAD_FAILED,
            Self::Cancelled => error_codes::CANCELLED,
            Self::Io(_) => error_codes::INTERNAL_ERROR,
        }
    }
}

/// Parameters for a single translation request.
#[derive(Debug, Clone)]
pub struct TranslateRequest {
    pub text: String,
    pub from: String,
    pub to: String,
    pub engine: TranslateEngine,
    pub provider_id: Option<String>,
    pub lines_for_inplace: Option<Vec<String>>,
    /// When `true`, skips SQLite cache lookup and storage so connection tests always hit live engines.
    pub bypass_cache: bool,
    /// Optional unsaved cloud provider override (tests live edited fields in Settings).
    pub override_provider: Option<cuttool_common::settings::TranslateProviderConfig>,
}

/// Completed translation response including latency, cache status, and optional aligned lines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranslateOutput {
    pub translated: String,
    pub lines: Option<Vec<String>>,
    pub provider: String,
    pub cached: bool,
    pub latency_ms: u64,
}

/// Stateful translation coordinator hosted inside `cuttool-ai.exe`.
#[derive(Debug)]
pub struct TranslateService {
    cache: Option<TranslationCache>,
    http_pool: HttpClientPool,
    local_llm: LocalLlmManager,
    downloader: ModelDownloader,
}

impl Default for TranslateService {
    fn default() -> Self {
        Self::new()
    }
}

impl TranslateService {
    /// Creates a new service backed by the default SQLite translation cache at `paths::cache_db_path()`.
    pub fn new() -> Self {
        let cache = match TranslationCache::open_default() {
            Ok(cache) => Some(cache),
            Err(err) => {
                warn!(error = %err, "failed to open translation cache; continuing without cache");
                None
            }
        };
        Self::with_cache(cache)
    }

    /// Creates a service with an explicit cache instance (or `None` to disable caching).
    pub fn with_cache(cache: Option<TranslationCache>) -> Self {
        Self {
            cache,
            http_pool: HttpClientPool::new(),
            local_llm: LocalLlmManager::new(),
            downloader: ModelDownloader::new(),
        }
    }

    /// Returns a reference to the shared proxy-aware HTTP/2 client pool.
    pub fn http_pool(&self) -> &HttpClientPool {
        &self.http_pool
    }

    /// Returns a reference to the resumable model downloader.
    pub fn downloader(&self) -> &ModelDownloader {
        &self.downloader
    }

    /// Returns a reference to the SQLite cache if available.
    pub fn cache(&self) -> Option<&TranslationCache> {
        self.cache.as_ref()
    }

    /// Returns loaded local LLM model names (empty when `llama-server.exe` is not running).
    pub async fn loaded_model_names(&self) -> Vec<String> {
        match self.local_llm.loaded_model_id().await {
            Some(id) => vec![id],
            None => Vec::new(),
        }
    }

    /// Stops any managed local `llama-server.exe` child process immediately so VRAM returns to 0 MB.
    pub async fn stop_local_llm(&self) {
        self.local_llm.stop().await;
    }

    /// Best-effort background pre-warm for whichever translation engine is configured as default:
    /// - `CloudStream`: establishes TCP+TLS keep-alive to the active cloud provider endpoint.
    /// - `LocalGpu`: spawns/warms `llama-server.exe` on RTX 4060 Vulkan in parallel with OCR.
    pub async fn prewarm_for_settings(&self, settings: &AppSettings) {
        match settings.default_translate_engine {
            TranslateEngine::CloudStream => {
                if let Some(provider) = settings
                    .providers
                    .iter()
                    .find(|p| p.id == settings.active_provider_id && p.enabled)
                {
                    let base = provider.base_url.trim();
                    if !provider.api_key.trim().is_empty() && !base.is_empty() {
                        self.http_pool
                            .prewarm_origin(&provider.proxy_mode, provider.timeout_ms, base)
                            .await;
                    }
                }
            }
            TranslateEngine::LocalGpu => {
                self.local_llm
                    .prewarm(&self.http_pool, &settings.local_llm)
                    .await;
            }
        }
    }

    /// Executes a translation with <1 ms SQLite cache lookup and live streaming token deltas.
    pub async fn translate_stream<F>(
        &self,
        req: &TranslateRequest,
        settings: &AppSettings,
        on_delta: F,
    ) -> Result<TranslateOutput, TranslateError>
    where
        F: FnMut(String, String) + Send,
    {
        let started = Instant::now();

        let from = if req.from.trim().is_empty() {
            settings.translate_from.trim()
        } else {
            req.from.trim()
        };
        let to = if req.to.trim().is_empty() {
            settings.translate_to.trim()
        } else {
            req.to.trim()
        };

        let inplace_slice = req.lines_for_inplace.as_deref();

        // Fast-path empty input without touching cache or network.
        if let Some(lines) = inplace_slice {
            if lines.is_empty() {
                return Ok(TranslateOutput {
                    translated: String::new(),
                    lines: Some(Vec::new()),
                    provider: "noop".to_string(),
                    cached: true,
                    latency_ms: 0,
                });
            }
        } else if req.text.trim().is_empty() {
            return Ok(TranslateOutput {
                translated: String::new(),
                lines: None,
                provider: "noop".to_string(),
                cached: true,
                latency_ms: 0,
            });
        }

        let (provider_id, cloud_cfg) = match req.engine {
            TranslateEngine::LocalGpu => {
                let model_id = if settings.local_llm.model_id.trim().is_empty() {
                    MODEL_ID_HY_MT_1_5_1_8B_Q4.to_string()
                } else {
                    settings.local_llm.model_id.trim().to_string()
                };
                (model_id, None)
            }
            TranslateEngine::CloudStream => {
                if let Some(ref overridden) = req.override_provider {
                    (overridden.id.clone(), Some(overridden.clone()))
                } else {
                    let chosen_id = req
                        .provider_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| settings.active_provider_id.trim());
                    let provider = settings.provider_by_id(chosen_id).ok_or_else(|| {
                        TranslateError::InvalidConfig(format!(
                            "translation provider '{chosen_id}' not found in settings"
                        ))
                    })?;
                    (provider.id.clone(), Some(provider.clone()))
                }
            }
        };

        let cache_key =
            compute_cache_key(req.engine, &provider_id, from, to, &req.text, inplace_slice);

        if !req.bypass_cache {
            if let Some(cache) = &self.cache {
                match cache.get(&cache_key) {
                    Ok(Some(hit)) => {
                        let latency_ms = started.elapsed().as_millis() as u64;
                        debug!(
                            provider = %hit.provider,
                            latency_ms,
                            "translation cache hit"
                        );
                        return Ok(TranslateOutput {
                            translated: hit.translated,
                            lines: hit.lines,
                            provider: hit.provider,
                            cached: true,
                            latency_ms,
                        });
                    }
                    Ok(None) => {}
                    Err(err) => {
                        warn!(error = %err, "translation cache lookup error; bypassing cache");
                    }
                }
            }
        }

        let result = match req.engine {
            TranslateEngine::LocalGpu => {
                self.local_llm
                    .translate_stream(
                        &self.http_pool,
                        &settings.local_llm,
                        &req.text,
                        from,
                        to,
                        inplace_slice,
                        on_delta,
                    )
                    .await?
            }
            TranslateEngine::CloudStream => {
                let cfg = cloud_cfg.as_ref().expect("cloud_cfg set for CloudStream");
                cloud::translate_cloud(
                    &self.http_pool,
                    cfg,
                    &req.text,
                    from,
                    to,
                    inplace_slice,
                    on_delta,
                )
                .await?
            }
        };

        if !req.bypass_cache {
            if let Some(cache) = &self.cache {
                if !result.translated.trim().is_empty() {
                    if let Err(err) = cache.put(
                        &cache_key,
                        &result.translated,
                        result.lines.as_deref(),
                        &provider_id,
                    ) {
                        warn!(error = %err, "failed to store translation in SQLite cache");
                    }
                }
            }
        }

        Ok(TranslateOutput {
            translated: result.translated,
            lines: result.lines,
            provider: provider_id,
            cached: false,
            latency_ms: started.elapsed().as_millis() as u64,
        })
    }
}
