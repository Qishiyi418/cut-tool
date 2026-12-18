//! Local and cloud-escalated OCR engine for CutTool v3.
//!
//! Supports PP-OCRv5 Mobile (CPU), PP-OCRv5 Server (GPU), WinRT fallback,
//! and optional OpenAI-compatible VLM escalation.

pub use cuttool_common::ipc::{OcrLine, OcrResult};
pub use cuttool_common::settings::OcrMode;

/// Placeholder version marker for the OCR crate stub.
pub const CRATE_VERSION: &str = env!("CARGO_PKG_VERSION");
