//! Streaming cloud and local GPU translation engine for CutTool v3.
//!
//! Provides persistent SQLite/LRU caching, SSE streaming cloud providers
//! (Qwen-MT, DeepSeek, Gemini, DeepL, Tencent TMT, Custom OpenAI), and
//! optional local offline translation via `HY-MT1.5-1.8B`.

pub use cuttool_common::settings::{
    LocalLlmConfig, ProxyMode, TranslateEngine, TranslateProviderConfig, TranslateProviderKind,
};

/// Placeholder version marker for the translation crate stub.
pub const CRATE_VERSION: &str = env!("CARGO_PKG_VERSION");
