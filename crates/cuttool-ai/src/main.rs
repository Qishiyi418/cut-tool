//! On-demand AI worker process (`cuttool-ai.exe`).
//!
//! Serves OCR, streaming translation, and model downloads over
//! `cuttool_common::ipc::AI_PIPE_NAME` and exits automatically after the
//! configured idle TTL so idle memory/VRAM returns to 0 MB.

fn main() {
    let _ocr_ver = cuttool_ocr::CRATE_VERSION;
    let _tr_ver = cuttool_translate::CRATE_VERSION;
    eprintln!(
        "cuttool-ai v{} worker stub (pipe: {})",
        env!("CARGO_PKG_VERSION"),
        cuttool_common::ipc::AI_PIPE_NAME
    );
}
