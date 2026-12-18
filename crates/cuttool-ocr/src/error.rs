//! Error types returned by [`crate::OcrService`] and internal OCR engines.

use std::io;

use thiserror::Error;

/// Unified error type for local PP-OCRv5, WinRT fallback, and cloud VLM OCR.
#[derive(Debug, Error)]
pub enum OcrError {
    /// Filesystem or byte-stream I/O error.
    #[error("OCR I/O error: {0}")]
    Io(#[from] io::Error),

    /// Image decoding or encoding failure.
    #[error("OCR image codec error: {0}")]
    Image(#[from] image::ImageError),

    /// Input image bytes were empty, zero-sized, or otherwise unusable.
    #[error("invalid OCR image input: {0}")]
    InvalidImage(String),

    /// Required ONNX model or dictionary artifact is missing on disk.
    #[error("OCR model not installed: {0}")]
    ModelNotInstalled(String),

    /// ONNX Runtime initialization, session loading, or inference failure.
    #[error("ONNX Runtime error: {0}")]
    OnnxRuntime(String),

    /// Windows native WinRT `Windows.Media.Ocr` failure.
    #[error("WinRT OCR error: {0}")]
    WinRt(String),

    /// Invalid or incomplete OpenAI-compatible VLM configuration.
    #[error("VLM configuration error: {0}")]
    VlmConfig(String),

    /// Network/HTTP transport error during VLM escalation.
    #[error("VLM HTTP request error: {0}")]
    Http(#[from] reqwest::Error),

    /// Non-success HTTP status returned by a cloud VLM endpoint.
    #[error("VLM API error (HTTP {status}): {message}")]
    VlmApi { status: u16, message: String },

    /// Malformed or unexpected JSON payload returned by a VLM endpoint.
    #[error("VLM response parse error: {0}")]
    VlmParse(String),
}

impl From<ort::Error> for OcrError {
    fn from(err: ort::Error) -> Self {
        Self::OnnxRuntime(err.to_string())
    }
}

impl From<windows_core::Error> for OcrError {
    fn from(err: windows_core::Error) -> Self {
        Self::WinRt(err.to_string())
    }
}
