//! High-accuracy local PP-OCRv5 ONNX, in-process WinRT fallback, and Cloud VLM escalation
//! OCR engine for CutTool v3.
//!
//! # Execution Backends
//! - [`OcrMode::MobileCpu`]: PP-OCRv5 Mobile ONNX via `ort 2.0.0-rc.15` CPU EP (8 intra-op threads, 0 MB VRAM).
//! - [`OcrMode::ServerGpu`]: PP-OCRv5 Server ONNX via DirectML GPU EP with automatic fallback to
//!   [`OcrMode::MobileCpu`] if Server models are not installed, and [`OcrMode::WinRtFallback`] if
//!   no local ONNX packs are present.
//! - [`OcrMode::WinRtFallback`]: Zero-download in-process Windows `Windows.Media.Ocr` engine.
//! - [`OcrService::recognize_vlm`]: Optional 1-click OpenAI-compatible Vision LLM escalation.

pub mod db_postprocess;
pub mod error;
pub mod postprocess;
pub mod ppocr;
pub mod preprocess;
pub mod vlm;
pub mod winrt_fallback;

use std::fs;
use std::path::Path;

use tracing::{info, warn};

pub use cuttool_common::ipc::{OcrLine, OcrResult};
pub use cuttool_common::settings::{OcrMode, OpenAiCompatibleConfig, ProxyMode};

pub use error::OcrError;
pub use postprocess::{clean_line_text, detect_language, postprocess_ocr_text};

use ppocr::{is_variant_installed, PpOcrEngine, PpOcrVariant};

/// Crate semantic version string.
pub const CRATE_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Stateful OCR service with lazy ONNX session caching and automatic backend fallback.
///
/// Sessions are loaded on first use for the requested [`OcrMode`], reused across requests,
/// reloaded only when switching between Mobile/Server variants, and released immediately
/// upon [`OcrService::unload_models`] (or process exit) to return memory/VRAM to zero.
pub struct OcrService {
    ppocr: Option<PpOcrEngine>,
}

impl Default for OcrService {
    fn default() -> Self {
        Self::new()
    }
}

impl OcrService {
    /// Creates an idle [`OcrService`] with zero models loaded into memory.
    pub fn new() -> Self {
        Self { ppocr: None }
    }

    /// Recognizes text from raw PNG, JPEG, or BMP image bytes using the requested [`OcrMode`].
    ///
    /// Automatic graceful degradation:
    /// - [`OcrMode::ServerGpu`] -> falls back to [`OcrMode::MobileCpu`] if Server models are absent
    ///   (or DirectML initialization fails), then to [`OcrMode::WinRtFallback`] if Mobile models
    ///   are also absent.
    /// - [`OcrMode::MobileCpu`] -> falls back to [`OcrMode::WinRtFallback`] if Mobile models are absent.
    /// - [`OcrMode::WinRtFallback`] -> runs in-process WinRT OCR directly.
    pub fn recognize_bytes(
        &mut self,
        image_bytes: &[u8],
        mode: OcrMode,
        lang_hint: &str,
    ) -> Result<OcrResult, OcrError> {
        if image_bytes.is_empty() {
            return Err(OcrError::InvalidImage("image byte buffer is empty".into()));
        }

        match mode {
            OcrMode::WinRtFallback => winrt_fallback::recognize_bytes_winrt(image_bytes, lang_hint),
            OcrMode::ServerGpu => {
                if is_variant_installed(PpOcrVariant::ServerGpu) {
                    match self.run_ppocr_variant(image_bytes, PpOcrVariant::ServerGpu) {
                        Ok(res) => return Ok(res),
                        Err(err) if is_engine_fallback_error(&err) => {
                            warn!(
                                error = %err,
                                "PP-OCRv5 Server (GPU) failed; attempting fallback to Mobile (CPU) or WinRT"
                            );
                        }
                        Err(err) => return Err(err),
                    }
                } else {
                    info!(
                        "PP-OCRv5 Server models not installed; checking PP-OCRv5 Mobile fallback"
                    );
                }

                if is_variant_installed(PpOcrVariant::MobileCpu) {
                    match self.run_ppocr_variant(image_bytes, PpOcrVariant::MobileCpu) {
                        Ok(res) => return Ok(res),
                        Err(err) if is_engine_fallback_error(&err) => {
                            warn!(
                                error = %err,
                                "PP-OCRv5 Mobile (CPU) failed; falling back to in-process WinRT OCR"
                            );
                        }
                        Err(err) => return Err(err),
                    }
                } else {
                    info!("PP-OCRv5 Mobile models not installed; falling back to in-process WinRT OCR");
                }

                winrt_fallback::recognize_bytes_winrt(image_bytes, lang_hint)
            }
            OcrMode::MobileCpu => {
                if is_variant_installed(PpOcrVariant::MobileCpu) {
                    match self.run_ppocr_variant(image_bytes, PpOcrVariant::MobileCpu) {
                        Ok(res) => return Ok(res),
                        Err(err) if is_engine_fallback_error(&err) => {
                            warn!(
                                error = %err,
                                "PP-OCRv5 Mobile (CPU) failed; falling back to in-process WinRT OCR"
                            );
                        }
                        Err(err) => return Err(err),
                    }
                } else {
                    info!("PP-OCRv5 Mobile models not installed; falling back to in-process WinRT OCR");
                }

                winrt_fallback::recognize_bytes_winrt(image_bytes, lang_hint)
            }
        }
    }

    /// Reads an image file from disk and performs OCR using [`OcrService::recognize_bytes`].
    pub fn recognize_path(
        &mut self,
        path: &Path,
        mode: OcrMode,
        lang_hint: &str,
    ) -> Result<OcrResult, OcrError> {
        let bytes = fs::read(path)?;
        self.recognize_bytes(&bytes, mode, lang_hint)
    }

    /// Escalates an image to an OpenAI-compatible Vision LLM endpoint for verbatim OCR transcription.
    pub async fn recognize_vlm(
        image_bytes: &[u8],
        config: &OpenAiCompatibleConfig,
    ) -> Result<OcrResult, OcrError> {
        vlm::recognize_vlm(image_bytes, config).await
    }

    /// Returns the canonical IDs of any currently loaded local OCR model packs
    /// (e.g. `["ppocr-v5-mobile"]` or `["ppocr-v5-server"]`).
    pub fn loaded_model_names(&self) -> Vec<String> {
        match &self.ppocr {
            Some(engine) => vec![engine.model_id().to_string()],
            None => Vec::new(),
        }
    }

    /// Immediately drops all cached ONNX Runtime sessions and dictionary buffers to reclaim RAM/VRAM.
    pub fn unload_models(&mut self) {
        if let Some(engine) = self.ppocr.take() {
            info!(
                model = engine.model_id(),
                "unloaded cached PP-OCRv5 sessions"
            );
        }
    }

    /// Ensures the requested [`PpOcrVariant`] is loaded (reusing cached sessions if unchanged)
    /// and executes PP-OCRv5 inference.
    fn run_ppocr_variant(
        &mut self,
        image_bytes: &[u8],
        variant: PpOcrVariant,
    ) -> Result<OcrResult, OcrError> {
        let needs_load = match &self.ppocr {
            Some(engine) => engine.variant() != variant,
            None => true,
        };

        if needs_load {
            // Drop any previously cached variant before loading the new one to avoid peak memory overlap.
            self.ppocr = None;
            let loaded = PpOcrEngine::load(variant)?;
            self.ppocr = Some(loaded);
        }

        let engine = self.ppocr.as_mut().ok_or_else(|| {
            OcrError::OnnxRuntime("PP-OCRv5 engine state unexpectedly empty".into())
        })?;
        engine.recognize_bytes(image_bytes)
    }
}

/// Only model-availability or ONNX Runtime failures should degrade to the next fallback engine;
/// invalid/corrupt image inputs should surface immediately to the caller.
fn is_engine_fallback_error(err: &OcrError) -> bool {
    matches!(
        err,
        OcrError::ModelNotInstalled(_) | OcrError::OnnxRuntime(_)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ocr_service_starts_idle_and_unloads_cleanly() {
        let mut svc = OcrService::new();
        assert!(svc.loaded_model_names().is_empty());
        svc.unload_models();
        assert!(svc.loaded_model_names().is_empty());
    }

    #[test]
    fn ocr_service_rejects_empty_bytes_without_panicking() {
        let mut svc = OcrService::new();
        let err = svc
            .recognize_bytes(&[], OcrMode::MobileCpu, "auto")
            .unwrap_err();
        assert!(matches!(err, OcrError::InvalidImage(_)));
    }

    #[test]
    fn ocr_service_and_error_are_send() {
        fn assert_send<T: Send>() {}
        assert_send::<OcrService>();
        assert_send::<OcrError>();
    }
}
