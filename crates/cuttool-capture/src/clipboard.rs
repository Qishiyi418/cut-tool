//! Async multi-format Windows clipboard writer and image export helpers.
//!
//! Image clipboard writes publish 4 formats simultaneously for maximum
//! compatibility across browsers, chat apps (WeChat/QQ/Slack/Discord),
//! Office, Photoshop, and Explorer:
//! 1. Custom registered `"PNG"` format (exact lossless PNG bytes)
//! 2. 24-bpp bottom-up `CF_DIB` (composited onto white background)
//! 3. `CF_BITMAP` (`HBITMAP` created from the 24-bpp DIB)
//! 4. `CF_HDROP` pointing to a persisted PNG in `%TEMP%\CutTool\Clipboard\`
//!    with background cleanup of files older than 7 days.

use std::ffi::c_void;
use std::fs;
use std::mem::size_of;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chrono::Local;
use cuttool_common::paths;
use cuttool_common::settings::{AppSettings, ImageFormat};
use tracing::{debug, warn};
use windows::core::{w, HRESULT, PCWSTR};
use windows::Win32::Foundation::{
    GlobalFree, ERROR_CANCELLED, FALSE, HANDLE, HGLOBAL, HWND, POINT, RPC_E_CHANGED_MODE, S_FALSE,
    S_OK, TRUE,
};
use windows::Win32::Graphics::Gdi::{
    CreateDIBitmap, DeleteObject, GetDC, ReleaseDC, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, CBM_INIT,
    DIB_RGB_COLORS, HBITMAP, HGDIOBJ,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Ole::{CF_BITMAP, CF_DIB, CF_HDROP, CF_UNICODETEXT};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{
    FileSaveDialog, IFileSaveDialog, IShellItem, SHCreateItemFromParsingName, DROPFILES,
    FOS_FORCEFILESYSTEM, FOS_NOCHANGEDIR, FOS_OVERWRITEPROMPT, FOS_PATHMUSTEXIST,
    SIGDN_FILESYSPATH,
};

use crate::types::{to_wide_null, CaptureError, CapturedImage};

const CLIPBOARD_OPEN_RETRIES: usize = 10;
const CLIPBOARD_RETRY_DELAY: Duration = Duration::from_millis(25);
const CLIPBOARD_TEMP_MAX_AGE: Duration = Duration::from_secs(7 * 24 * 60 * 60);
const DEFAULT_JPEG_QUALITY: u8 = 92;

static CLIPBOARD_FILE_SEQ: AtomicU64 = AtomicU64::new(1);

/// Synchronously publishes `image` to the Windows clipboard in 4 formats using `ImageFormat::Png`.
pub fn copy_image_to_clipboard_sync(image: &CapturedImage) -> Result<(), CaptureError> {
    copy_image_to_clipboard_with_format(image, ImageFormat::Png)
}

/// Synchronously publishes `image` to the Windows clipboard honoring `format` (`Png` or `Jpg`):
/// - Registered `"PNG"` (for `Png`) or `"JFIF"` (for `Jpg`)
/// - 24-bpp `CF_DIB` (composited onto white)
/// - `CF_BITMAP`
/// - `CF_HDROP` pointing to a persisted `.png` or `.jpg` file in `data\temp\Clipboard\`.
pub fn copy_image_to_clipboard_with_format(
    image: &CapturedImage,
    format: ImageFormat,
) -> Result<(), CaptureError> {
    let encoded_bytes = match format {
        ImageFormat::Png => image.to_png_bytes()?,
        ImageFormat::Jpg => image.to_jpeg_bytes(DEFAULT_JPEG_QUALITY)?,
    };
    let dib_bytes = build_24bpp_dib_bytes(image)?;
    let temp_file_path = persist_clipboard_image(&encoded_bytes, format)?;

    // Launch non-blocking background pruning of clipboard temp files older than 7 days.
    spawn_clipboard_temp_cleanup();

    let hbitmap = create_hbitmap_from_24bpp_dib(&dib_bytes)?;
    let drop_bytes = build_hdrop_bytes(&temp_file_path);
    let custom_format = unsafe {
        match format {
            ImageFormat::Png => RegisterClipboardFormatW(w!("PNG")),
            ImageFormat::Jpg => RegisterClipboardFormatW(w!("JFIF")),
        }
    };

    let _guard = open_clipboard_with_retry()?;

    unsafe {
        if let Err(err) = EmptyClipboard() {
            let _ = DeleteObject(HGDIOBJ(hbitmap.0));
            return Err(CaptureError::Clipboard(format!(
                "EmptyClipboard failed: {err}"
            )));
        }

        let mut published_any = false;

        // 1. Custom registered "PNG" or "JFIF" format matching user's chosen format.
        if custom_format != 0 {
            if let Ok(hmem) = alloc_global_bytes(&encoded_bytes) {
                if SetClipboardData(custom_format, Some(HANDLE(hmem.0))).is_ok() {
                    published_any = true;
                } else {
                    let _ = GlobalFree(Some(hmem));
                }
            }
        }

        // 2. 24-bpp CF_DIB composited onto white.
        if let Ok(hmem) = alloc_global_bytes(&dib_bytes) {
            if SetClipboardData(CF_DIB.0 as u32, Some(HANDLE(hmem.0))).is_ok() {
                published_any = true;
            } else {
                let _ = GlobalFree(Some(hmem));
            }
        }

        // 3. CF_BITMAP (OS takes ownership on success; delete on failure).
        if SetClipboardData(CF_BITMAP.0 as u32, Some(HANDLE(hbitmap.0))).is_ok() {
            published_any = true;
        } else {
            let _ = DeleteObject(HGDIOBJ(hbitmap.0));
        }

        // 4. CF_HDROP pointing to the persisted temp .png or .jpg file.
        if let Ok(hmem) = alloc_global_bytes(&drop_bytes) {
            if SetClipboardData(CF_HDROP.0 as u32, Some(HANDLE(hmem.0))).is_ok() {
                published_any = true;
            } else {
                let _ = GlobalFree(Some(hmem));
            }
        }

        if !published_any {
            return Err(CaptureError::Clipboard(
                "SetClipboardData failed for all image formats".to_string(),
            ));
        }
    }

    Ok(())
}

/// Asynchronously copies `image` to the Windows clipboard as PNG on a detached worker thread.
pub fn copy_image_to_clipboard_async(image: CapturedImage) {
    copy_image_to_clipboard_async_with_format(image, ImageFormat::Png);
}

/// Asynchronously copies `image` to the Windows clipboard honoring `format` (`Png` or `Jpg`)
/// on a detached worker thread so the UI thread never blocks.
pub fn copy_image_to_clipboard_async_with_format(image: CapturedImage, format: ImageFormat) {
    let _ = std::thread::Builder::new()
        .name("cuttool-clipboard".to_string())
        .spawn(move || {
            if let Err(err) = copy_image_to_clipboard_with_format(&image, format) {
                warn!(error = %err, ?format, "async image clipboard copy failed");
            } else {
                debug!(?format, "async multi-format image clipboard copy completed");
            }
        });
}

/// Publishes UTF-16 Unicode text (`CF_UNICODETEXT`) to the Windows clipboard.
pub fn copy_text_to_clipboard(text: &str) -> Result<(), CaptureError> {
    let wide = to_wide_null(text);
    let byte_slice =
        unsafe { std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2) };

    let _guard = open_clipboard_with_retry()?;

    unsafe {
        EmptyClipboard()
            .map_err(|e| CaptureError::Clipboard(format!("EmptyClipboard failed: {e}")))?;
        let hmem = alloc_global_bytes(byte_slice)?;
        if let Err(err) = SetClipboardData(CF_UNICODETEXT.0 as u32, Some(HANDLE(hmem.0))) {
            let _ = GlobalFree(Some(hmem));
            return Err(CaptureError::Clipboard(format!(
                "SetClipboardData(CF_UNICODETEXT) failed: {err}"
            )));
        }
    }

    Ok(())
}

/// Saves `image` directly into `settings.save_dir` as
/// `截图_yyyyMMdd_HHmmss.{png|jpg}` (JPEG quality 92), appending a numeric suffix
/// if a file already exists in the same second.
pub fn quick_save_image(
    image: &CapturedImage,
    settings: &AppSettings,
) -> Result<PathBuf, CaptureError> {
    let save_dir = resolve_save_dir(settings);
    paths::ensure_dir(&save_dir)?;

    let ext = settings.image_format.extension();
    let base_name = Local::now().format("截图_%Y%m%d_%H%M%S").to_string();
    let mut target = save_dir.join(format!("{base_name}.{ext}"));
    let mut suffix = 1u32;
    while target.exists() {
        target = save_dir.join(format!("{base_name}_{suffix}.{ext}"));
        suffix += 1;
    }

    write_image_with_format(image, &target, settings.image_format)?;
    Ok(target)
}

/// Opens the modern Windows COM `IFileSaveDialog` (`CLSID_FileSaveDialog`)
/// defaulting to `settings.save_dir` with PNG and JPEG filters, saving the image
/// to the user-chosen path. Returns `Ok(None)` if the user cancels.
pub fn save_image_as_dialog(
    owner: HWND,
    image: &CapturedImage,
    settings: &AppSettings,
) -> Result<Option<PathBuf>, CaptureError> {
    let _com = ComApartmentGuard::init_sta()?;

    let save_dir = resolve_save_dir(settings);
    let _ = paths::ensure_dir(&save_dir);

    let default_ext_str = settings.image_format.extension();
    // Omit extension from initial SetFileName and use single-extension filter specs
    // so Windows IFileSaveDialog cleanly auto-swaps `.png` <-> `.jpg` when the user
    // switches the "Save as type" dropdown.
    let default_filename = Local::now().format("截图_%Y%m%d_%H%M%S").to_string();

    let png_name = to_wide_null("PNG 图像 (*.png)");
    let png_spec = to_wide_null("*.png");
    let jpg_name = to_wide_null("JPEG 图像 (*.jpg)");
    let jpg_spec = to_wide_null("*.jpg");

    let filters = [
        COMDLG_FILTERSPEC {
            pszName: PCWSTR(png_name.as_ptr()),
            pszSpec: PCWSTR(png_spec.as_ptr()),
        },
        COMDLG_FILTERSPEC {
            pszName: PCWSTR(jpg_name.as_ptr()),
            pszSpec: PCWSTR(jpg_spec.as_ptr()),
        },
    ];

    let default_ext_wide = to_wide_null(default_ext_str);
    let default_file_wide = to_wide_null(&default_filename);
    let title_wide = to_wide_null("另存为截图");
    let dir_wide = to_wide_null(&save_dir.to_string_lossy());

    let (chosen_path, chosen_filter_idx) = unsafe {
        let dialog: IFileSaveDialog =
            CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER)?;

        let existing_opts = dialog.GetOptions()?;
        dialog.SetOptions(
            existing_opts
                | FOS_OVERWRITEPROMPT
                | FOS_FORCEFILESYSTEM
                | FOS_PATHMUSTEXIST
                | FOS_NOCHANGEDIR,
        )?;
        dialog.SetTitle(PCWSTR(title_wide.as_ptr()))?;
        dialog.SetFileTypes(&filters)?;
        dialog.SetFileTypeIndex(match settings.image_format {
            ImageFormat::Png => 1,
            ImageFormat::Jpg => 2,
        })?;
        dialog.SetDefaultExtension(PCWSTR(default_ext_wide.as_ptr()))?;
        dialog.SetFileName(PCWSTR(default_file_wide.as_ptr()))?;

        if let Ok(folder_item) =
            SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(dir_wide.as_ptr()), None)
        {
            let _ = dialog.SetFolder(&folder_item);
        }

        let owner_opt = if owner.0.is_null() { None } else { Some(owner) };
        match dialog.Show(owner_opt) {
            Ok(()) => {}
            Err(err) if err.code() == HRESULT::from_win32(ERROR_CANCELLED.0) => {
                return Ok(None);
            }
            Err(err) => return Err(err.into()),
        }

        let item = dialog.GetResult()?;
        let pwstr = item.GetDisplayName(SIGDN_FILESYSPATH)?;
        let path_str = pwstr.to_string().unwrap_or_default();
        CoTaskMemFree(Some(pwstr.0 as *const c_void));

        let filter_idx = dialog.GetFileTypeIndex().unwrap_or(1);
        (PathBuf::from(path_str), filter_idx)
    };

    if chosen_path.as_os_str().is_empty() {
        return Ok(None);
    }

    let (final_path, format) = resolve_save_as_target(chosen_path, chosen_filter_idx);

    paths::ensure_parent_dir(&final_path)?;
    write_image_with_format(image, &final_path, format)?;
    Ok(Some(final_path))
}

/// Resolves the final Save-As destination path and encoding format from the
/// user-chosen path and selected `IFileSaveDialog` filter index (`1 = PNG`, `2 = JPEG`).
pub(crate) fn resolve_save_as_target(
    mut chosen_path: PathBuf,
    chosen_filter_idx: u32,
) -> (PathBuf, ImageFormat) {
    let ext_lower = chosen_path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());

    match (ext_lower.as_deref(), chosen_filter_idx) {
        (Some("jpg") | Some("jpeg"), _) => (chosen_path, ImageFormat::Jpg),
        (Some("png"), 2) => {
            // User explicitly selected the JPEG filter dropdown even though an existing
            // `.png` suffix remained in the filename box; honor the JPEG filter cleanly.
            chosen_path.set_extension("jpg");
            (chosen_path, ImageFormat::Jpg)
        }
        (Some("png"), _) => (chosen_path, ImageFormat::Png),
        (_, 2) => {
            chosen_path.set_extension("jpg");
            (chosen_path, ImageFormat::Jpg)
        }
        _ => {
            if ext_lower.is_none() {
                chosen_path.set_extension("png");
            }
            (chosen_path, ImageFormat::Png)
        }
    }
}

fn resolve_save_dir(settings: &AppSettings) -> PathBuf {
    let trimmed = settings.save_dir.trim();
    if trimmed.is_empty() {
        paths::default_save_dir()
    } else {
        PathBuf::from(trimmed)
    }
}

fn write_image_with_format(
    image: &CapturedImage,
    path: &Path,
    format: ImageFormat,
) -> Result<(), CaptureError> {
    let bytes = match format {
        ImageFormat::Png => image.to_png_bytes()?,
        ImageFormat::Jpg => image.to_jpeg_bytes(DEFAULT_JPEG_QUALITY)?,
    };
    fs::write(path, bytes)?;
    Ok(())
}

/// Builds a 24-bpp bottom-up Windows DIB (`BITMAPINFOHEADER` + 4-byte aligned
/// BGR scanlines) compositing semi-transparent pixels onto solid white.
pub(crate) fn build_24bpp_dib_bytes(image: &CapturedImage) -> Result<Vec<u8>, CaptureError> {
    if image.width == 0 || image.height == 0 {
        return Err(CaptureError::InvalidImage(
            "cannot build DIB from empty image".to_string(),
        ));
    }
    let expected = (image.width as usize) * (image.height as usize) * 4;
    if image.bgra.len() != expected {
        return Err(CaptureError::InvalidImage(
            "BGRA buffer length mismatch".to_string(),
        ));
    }

    let w = image.width as usize;
    let h = image.height as usize;
    let row_stride = (w * 3 + 3) & !3;
    let pixel_bytes = row_stride * h;
    let header_size = size_of::<BITMAPINFOHEADER>();

    let header = BITMAPINFOHEADER {
        biSize: header_size as u32,
        biWidth: image.width as i32,
        biHeight: image.height as i32, // positive = bottom-up standard CF_DIB
        biPlanes: 1,
        biBitCount: 24,
        biCompression: BI_RGB.0,
        biSizeImage: pixel_bytes as u32,
        biXPelsPerMeter: 0,
        biYPelsPerMeter: 0,
        biClrUsed: 0,
        biClrImportant: 0,
    };

    let mut out = vec![0u8; header_size + pixel_bytes];
    unsafe {
        ptr::copy_nonoverlapping(
            &header as *const BITMAPINFOHEADER as *const u8,
            out.as_mut_ptr(),
            header_size,
        );
    }

    let src_stride = w * 4;
    for y in 0..h {
        // Bottom-up DIB stores bottom row first.
        let src_row = (h - 1 - y) * src_stride;
        let dst_row = header_size + y * row_stride;
        for x in 0..w {
            let s = src_row + x * 4;
            let d = dst_row + x * 3;
            let b = image.bgra[s] as u32;
            let g = image.bgra[s + 1] as u32;
            let r = image.bgra[s + 2] as u32;
            let a = image.bgra[s + 3] as u32;
            if a == 255 {
                out[d] = b as u8;
                out[d + 1] = g as u8;
                out[d + 2] = r as u8;
            } else {
                let inv = 255 - a;
                out[d] = ((b * a + 255 * inv + 127) / 255) as u8;
                out[d + 1] = ((g * a + 255 * inv + 127) / 255) as u8;
                out[d + 2] = ((r * a + 255 * inv + 127) / 255) as u8;
            }
        }
    }

    Ok(out)
}

fn create_hbitmap_from_24bpp_dib(dib_bytes: &[u8]) -> Result<HBITMAP, CaptureError> {
    let header_size = size_of::<BITMAPINFOHEADER>();
    if dib_bytes.len() <= header_size {
        return Err(CaptureError::Clipboard("truncated DIB buffer".to_string()));
    }

    unsafe {
        let mut header = BITMAPINFOHEADER::default();
        ptr::copy_nonoverlapping(
            dib_bytes.as_ptr(),
            &mut header as *mut BITMAPINFOHEADER as *mut u8,
            header_size,
        );
        let bmi = BITMAPINFO {
            bmiHeader: header,
            bmiColors: Default::default(),
        };

        let screen_dc = GetDC(None);
        if screen_dc.is_invalid() {
            return Err(CaptureError::Clipboard(
                "GetDC(None) failed creating CF_BITMAP".to_string(),
            ));
        }

        let hbmp = CreateDIBitmap(
            screen_dc,
            Some(&header),
            CBM_INIT as u32,
            Some(dib_bytes.as_ptr().add(header_size) as *const c_void),
            Some(&bmi),
            DIB_RGB_COLORS,
        );
        let _ = ReleaseDC(None, screen_dc);

        if hbmp.is_invalid() {
            return Err(CaptureError::Clipboard(
                "CreateDIBitmap returned null handle".to_string(),
            ));
        }
        Ok(hbmp)
    }
}

fn build_hdrop_bytes(path: &Path) -> Vec<u8> {
    let drop_header_size = size_of::<DROPFILES>();
    let wide_path: Vec<u16> = path
        .to_string_lossy()
        .encode_utf16()
        .chain([0u16, 0u16]) // double NUL-terminated path list
        .collect();

    let drop_files = DROPFILES {
        pFiles: drop_header_size as u32,
        pt: POINT { x: 0, y: 0 },
        fNC: FALSE,
        fWide: TRUE,
    };

    let mut out = vec![0u8; drop_header_size + wide_path.len() * 2];
    unsafe {
        ptr::copy_nonoverlapping(
            &drop_files as *const DROPFILES as *const u8,
            out.as_mut_ptr(),
            drop_header_size,
        );
        ptr::copy_nonoverlapping(
            wide_path.as_ptr() as *const u8,
            out.as_mut_ptr().add(drop_header_size),
            wide_path.len() * 2,
        );
    }
    out
}

fn persist_clipboard_image(bytes: &[u8], format: ImageFormat) -> Result<PathBuf, CaptureError> {
    let dir = paths::clipboard_temp_dir();
    paths::ensure_dir(&dir)?;

    let ts_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let seq = CLIPBOARD_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    let ext = format.extension();
    let path = dir.join(format!("cuttool_{ts_ms}_{seq}.{ext}"));
    fs::write(&path, bytes)?;
    Ok(path)
}

fn spawn_clipboard_temp_cleanup() {
    let _ = std::thread::Builder::new()
        .name("cuttool-clip-gc".to_string())
        .spawn(|| {
            let dir = paths::clipboard_temp_dir();
            let Ok(entries) = fs::read_dir(&dir) else {
                return;
            };
            let now = SystemTime::now();
            for entry in entries.flatten() {
                let path = entry.path();
                if !path.is_file() {
                    continue;
                }
                let Ok(meta) = entry.metadata() else {
                    continue;
                };
                let Ok(modified) = meta.modified() else {
                    continue;
                };
                if let Ok(age) = now.duration_since(modified) {
                    if age > CLIPBOARD_TEMP_MAX_AGE {
                        let _ = fs::remove_file(&path);
                    }
                }
            }
        });
}

unsafe fn alloc_global_bytes(bytes: &[u8]) -> Result<HGLOBAL, CaptureError> {
    let hmem = GlobalAlloc(GMEM_MOVEABLE, bytes.len())
        .map_err(|e| CaptureError::Clipboard(format!("GlobalAlloc failed: {e}")))?;
    let ptr = GlobalLock(hmem);
    if ptr.is_null() {
        let _ = GlobalFree(Some(hmem));
        return Err(CaptureError::Clipboard(
            "GlobalLock returned null".to_string(),
        ));
    }
    ptr::copy_nonoverlapping(bytes.as_ptr(), ptr as *mut u8, bytes.len());
    let _ = GlobalUnlock(hmem);
    Ok(hmem)
}

struct ClipboardGuard;

impl Drop for ClipboardGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

fn open_clipboard_with_retry() -> Result<ClipboardGuard, CaptureError> {
    for attempt in 0..CLIPBOARD_OPEN_RETRIES {
        if unsafe { OpenClipboard(None) }.is_ok() {
            return Ok(ClipboardGuard);
        }
        if attempt + 1 < CLIPBOARD_OPEN_RETRIES {
            std::thread::sleep(CLIPBOARD_RETRY_DELAY);
        }
    }
    Err(CaptureError::Clipboard(
        "OpenClipboard failed after 10 retries".to_string(),
    ))
}

struct ComApartmentGuard {
    should_uninit: bool,
}

impl ComApartmentGuard {
    fn init_sta() -> Result<Self, CaptureError> {
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        if hr == S_OK || hr == S_FALSE {
            Ok(Self {
                should_uninit: true,
            })
        } else if hr == RPC_E_CHANGED_MODE {
            Ok(Self {
                should_uninit: false,
            })
        } else {
            Err(windows::core::Error::from(hr).into())
        }
    }
}

impl Drop for ComApartmentGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dib_24bpp_stride_and_white_compositing() {
        // 3x2 BGRA image (3 * 3 = 9 bytes/row -> padded to 12 bytes/row).
        let img = CapturedImage {
            width: 3,
            height: 2,
            bgra: vec![
                // Top row (y = 0): solid red, 50% blue, fully transparent
                0, 0, 255, 255, // red
                255, 0, 0, 128, // ~50% blue over white -> B=255, G=127, R=127
                0, 0, 0, 0, // transparent -> white (255, 255, 255)
                // Bottom row (y = 1): solid green, solid black, solid white
                0, 255, 0, 255, // green
                0, 0, 0, 255, // black
                255, 255, 255, 255, // white
            ],
        };

        let dib = build_24bpp_dib_bytes(&img).expect("dib build");
        let hdr_len = size_of::<BITMAPINFOHEADER>();
        assert_eq!(dib.len(), hdr_len + 12 * 2);

        // First scanline in bottom-up DIB is y = 1 (green, black, white).
        let row0 = &dib[hdr_len..hdr_len + 12];
        assert_eq!(&row0[0..3], &[0, 255, 0]);
        assert_eq!(&row0[3..6], &[0, 0, 0]);
        assert_eq!(&row0[6..9], &[255, 255, 255]);

        // Second scanline is y = 0 (red, 50% blue over white, transparent -> white).
        let row1 = &dib[hdr_len + 12..hdr_len + 24];
        assert_eq!(&row1[0..3], &[0, 0, 255]);
        assert_eq!(row1[3], 255); // B
        assert!((row1[4] as i32 - 127).abs() <= 1); // G
        assert!((row1[5] as i32 - 127).abs() <= 1); // R
        assert_eq!(&row1[6..9], &[255, 255, 255]);
    }

    #[test]
    fn hdrop_payload_has_double_nul_terminator() {
        let p = PathBuf::from(r"C:\Temp\cuttool_test.png");
        let bytes = build_hdrop_bytes(&p);
        let hdr_len = size_of::<DROPFILES>();
        assert!(bytes.len() > hdr_len + 4);
        assert_eq!(&bytes[bytes.len() - 4..], &[0, 0, 0, 0]);
    }

    #[test]
    fn resolve_save_as_target_honors_jpeg_filter_and_explicit_extensions() {
        let (p1, f1) = resolve_save_as_target(PathBuf::from(r"D:\shots\a"), 2);
        assert_eq!(p1, PathBuf::from(r"D:\shots\a.jpg"));
        assert_eq!(f1, ImageFormat::Jpg);

        let (p2, f2) = resolve_save_as_target(PathBuf::from(r"D:\shots\a.png"), 2);
        assert_eq!(p2, PathBuf::from(r"D:\shots\a.jpg"));
        assert_eq!(f2, ImageFormat::Jpg);

        let (p3, f3) = resolve_save_as_target(PathBuf::from(r"D:\shots\a.jpeg"), 1);
        assert_eq!(p3, PathBuf::from(r"D:\shots\a.jpeg"));
        assert_eq!(f3, ImageFormat::Jpg);

        let (p4, f4) = resolve_save_as_target(PathBuf::from(r"D:\shots\a"), 1);
        assert_eq!(p4, PathBuf::from(r"D:\shots\a.png"));
        assert_eq!(f4, ImageFormat::Png);
    }
}
