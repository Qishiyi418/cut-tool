//! Ephemeral UI process (`cuttool-ui.exe`).
//!
//! Launched on demand by `cuttool.exe` to host hardware-accelerated capture
//! overlays, frosted-glass OCR/translation cards, pinned images, and settings,
//! releasing all Direct2D/DXGI/GPU driver memory when closed.

fn main() {
    let _cap_ver = cuttool_capture::CRATE_VERSION;
    let _panel_ver = cuttool_panels::CRATE_VERSION;
    eprintln!("cuttool-ui v{} host stub", env!("CARGO_PKG_VERSION"));
}
