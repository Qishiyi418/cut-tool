//! Ultra-lean Win32 resident tray & global hotkey daemon (`cuttool.exe`).
//!
//! Intentionally avoids GPU, Direct2D, ONNX, and WebView2 dependencies so idle
//! working-set memory stays near the Windows physical floor (~1.5-3 MB).

fn main() {
    let _pipe = cuttool_common::ipc::TRAY_PIPE_NAME;
    eprintln!(
        "cuttool v{} tray daemon stub (pipe: {})",
        env!("CARGO_PKG_VERSION"),
        cuttool_common::ipc::TRAY_PIPE_NAME
    );
}
