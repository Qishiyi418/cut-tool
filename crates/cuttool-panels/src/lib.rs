//! Minimalist Dark Frosted Glass panels for CutTool v3:
//! - [`acrylic`] — Win11 Acrylic DWM surface toolkit, dark native `EDIT` controls, and Direct2D primitives
//! - [`inplace`] — Pure-Windows Direct2D/DirectWrite/WIC In-Place Translated Image Overlay compositor
//! - [`result_card`] — Smart-anchored streaming bilingual OCR & translation result card
//! - [`settings_window`] — 5-tab Dark Frosted Glass settings window

use thiserror::Error;

pub use cuttool_common::settings::{AppSettings, AppTheme, TranslateViewMode};

pub mod acrylic;
pub mod inplace;
pub mod result_card;
pub mod settings_window;

/// Crate version marker.
pub const CRATE_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Errors produced by panel rendering, window creation, or in-place image compositing.
#[derive(Debug, Error)]
pub enum PanelError {
    #[error("Win32 panel error: {0}")]
    Win32(String),
    #[error("Direct2D / DirectWrite / WIC error: {0}")]
    Graphics(String),
    #[error("invalid image input: {0}")]
    InvalidImage(String),
}

pub use acrylic::{
    dpi_for_window, enable_acrylic_dark_glass, enable_dark_window_theme, scale_i32, scale_px,
    AcrylicSurface, GraphicsContext, IconKind, PillButtonStyle,
};
pub use inplace::{
    render_inplace_translation, sample_border_median_rgb, select_contrast_ink, wcag_contrast_ratio,
    wcag_relative_luminance,
};
pub use result_card::{
    compute_anchor_rect, is_local_translator_installed, monitor_work_area_for_rect,
    needs_translation_setup, spawn_result_card, ResultCardAction, ResultCardConfig,
    ResultCardHandle, ResultCardMode,
};
pub use settings_window::{
    browse_folder_dialog, record_hotkey_from_vk, spawn_settings_window, SettingsTab,
    SettingsWindowAction, SettingsWindowHandle, TranslationTestFeedback,
};
