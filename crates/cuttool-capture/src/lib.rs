//! High-refresh screen capture, 165Hz Direct2D selection overlay, DWM hover
//! window snapping, 11×11 GPU pixel magnifier & color picker, Dark Frosted Glass
//! floating pill toolbar, async multi-format clipboard/export, and Screen Pin
//! windows for CutTool v3.

pub mod clipboard;
pub mod dwm_windows;
pub mod icons;
pub mod overlay;
pub mod pin;
pub mod screen;
pub mod types;

pub use cuttool_common::settings::ImageFormat;

pub use clipboard::{
    copy_image_to_clipboard_async, copy_image_to_clipboard_async_with_format,
    copy_image_to_clipboard_sync, copy_image_to_clipboard_with_format, copy_text_to_clipboard,
    quick_save_image, save_image_as_dialog,
};
pub use overlay::run_capture_overlay;
pub use pin::{spawn_pin_window, PinHandle};
pub use types::{
    CaptureAction, CaptureError, CaptureOutcome, CapturedImage, PinAction, ScreenRect,
};
