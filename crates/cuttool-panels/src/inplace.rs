//! Pure-Windows Direct2D + DirectWrite + WIC In-Place Translated Image Overlay Compositor.
//!
//! Renders translated text directly back over the original screenshot's OCR bounding boxes:
//! 1. Samples border pixels 2–4 px outside each `OcrLine::bbox` to estimate the exact local
//!    background color via channel-wise median (resilient to adjacent icons or anti-aliased strokes).
//! 2. Chooses high-contrast ink (`#F4F6FA` on dark backgrounds, `#111318` on light backgrounds)
//!    using exact WCAG 2.1 relative luminance and contrast ratio.
//! 3. Paints a subtly rounded, 0.94-alpha background patch covering the source text box.
//! 4. Uses DirectWrite `IDWriteTextLayout` binary search (from `min(box_h * 0.85, 36.0)` down
//!    to `9.0` px) to auto-fit and vertically center the translated text with crisp ClearType
//!    CJK + Latin rendering — zero external font crates required!

use cuttool_capture::CapturedImage;
use cuttool_common::ipc::OcrLine;
use cuttool_common::theme::{fonts, ColorToken};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_IGNORE, D2D1_COLOR_F, D2D1_PIXEL_FORMAT, D2D_RECT_F,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Brush, ID2D1Factory, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
    D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_FEATURE_LEVEL_DEFAULT,
    D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1_RENDER_TARGET_USAGE_NONE,
    D2D1_ROUNDED_RECT, D2D1_TEXT_ANTIALIAS_MODE_CLEARTYPE,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteTextLayout, DWRITE_FACTORY_TYPE_SHARED,
    DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_NORMAL,
    DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_PARAGRAPH_ALIGNMENT_NEAR, DWRITE_TEXT_ALIGNMENT_LEADING,
    DWRITE_TEXT_METRICS, DWRITE_TRIMMING, DWRITE_TRIMMING_GRANULARITY_CHARACTER,
    DWRITE_WORD_WRAPPING_EMERGENCY_BREAK, DWRITE_WORD_WRAPPING_WRAP,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppBGR, IWICImagingFactory, WICBitmapCacheOnLoad,
    WICBitmapLockWrite, WICRect,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED,
};
use windows_core::PCWSTR;
use windows_numerics::Vector2;

use crate::acrylic::{color_f, to_wide, to_wide_null};
use crate::PanelError;

/// Crisp light ink used over dark UI patches (`#F4F6FA`).
pub const LIGHT_INK: ColorToken = ColorToken::rgb(0xF4, 0xF6, 0xFA);

/// Crisp dark ink used over light UI patches (`#111318`).
pub const DARK_INK: ColorToken = ColorToken::rgb(0x11, 0x13, 0x18);

/// Computes WCAG 2.1 relative luminance in `[0.0, 1.0]` for an sRGB triple.
#[inline]
pub fn wcag_relative_luminance(r: u8, g: u8, b: u8) -> f32 {
    fn linearize(channel: u8) -> f32 {
        let s = (channel as f32) / 255.0;
        if s <= 0.04045 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    }
    0.2126 * linearize(r) + 0.7152 * linearize(g) + 0.0722 * linearize(b)
}

/// Computes the WCAG 2.1 contrast ratio (`1.0..=21.0`) between two RGB triples.
#[inline]
pub fn wcag_contrast_ratio(rgb_a: [u8; 3], rgb_b: [u8; 3]) -> f32 {
    let la = wcag_relative_luminance(rgb_a[0], rgb_a[1], rgb_a[2]);
    let lb = wcag_relative_luminance(rgb_b[0], rgb_b[1], rgb_b[2]);
    let (lighter, darker) = if la >= lb { (la, lb) } else { (lb, la) };
    (lighter + 0.05) / (darker + 0.05)
}

/// Selects crisp foreground ink (`#F4F6FA` on dark surfaces, `#111318` on light surfaces)
/// maximizing WCAG 2.1 contrast ratio against `bg_rgb`.
#[inline]
pub fn select_contrast_ink(bg_rgb: [u8; 3]) -> ColorToken {
    let light_contrast = wcag_contrast_ratio(bg_rgb, [LIGHT_INK.r, LIGHT_INK.g, LIGHT_INK.b]);
    let dark_contrast = wcag_contrast_ratio(bg_rgb, [DARK_INK.r, DARK_INK.g, DARK_INK.b]);
    if light_contrast >= dark_contrast {
        LIGHT_INK
    } else {
        DARK_INK
    }
}

/// Samples pixels in a 2–4 px ring outside `bbox` (`[x, y, width, height]`) and returns
/// the channel-wise median `[R, G, B]`.
///
/// Falls back cleanly to the interior 1 px perimeter if `bbox` touches all image edges,
/// or dark graphite `[0x1A, 0x1D, 0x24]` if the image is degenerate.
pub fn sample_border_median_rgb(img: &CapturedImage, bbox: [f32; 4]) -> [u8; 3] {
    let w = img.width as i32;
    let h = img.height as i32;
    let expected = (img.width as usize)
        .saturating_mul(img.height as usize)
        .saturating_mul(4);
    if w <= 0 || h <= 0 || img.bgra.len() < expected {
        return [0x1A, 0x1D, 0x24];
    }

    let x0 = (bbox[0].floor() as i32).clamp(0, w - 1);
    let y0 = (bbox[1].floor() as i32).clamp(0, h - 1);
    let x1 = ((bbox[0] + bbox[2]).ceil() as i32).clamp(x0 + 1, w);
    let y1 = ((bbox[1] + bbox[3]).ceil() as i32).clamp(y0 + 1, h);

    let mut rs: Vec<u8> = Vec::with_capacity(256);
    let mut gs: Vec<u8> = Vec::with_capacity(256);
    let mut bs: Vec<u8> = Vec::with_capacity(256);

    let push_pixel = |px: i32, py: i32, rs: &mut Vec<u8>, gs: &mut Vec<u8>, bs: &mut Vec<u8>| {
        if px >= 0 && px < w && py >= 0 && py < h {
            let idx = ((py as usize) * (img.width as usize) + (px as usize)) * 4;
            bs.push(img.bgra[idx]);
            gs.push(img.bgra[idx + 1]);
            rs.push(img.bgra[idx + 2]);
        }
    };

    // Sample outer ring at offsets 2, 3, and 4 px around the bounding box.
    // Step along long edges so huge banners stay sub-millisecond while preserving accuracy.
    let step_x = ((x1 - x0) / 48).max(1);
    let step_y = ((y1 - y0) / 32).max(1);

    for offset in 2..=4 {
        let top_y = y0 - offset;
        let bot_y = y1 - 1 + offset;
        let mut x = (x0 - offset).max(0);
        let x_end = (x1 - 1 + offset).min(w - 1);
        while x <= x_end {
            if top_y >= 0 {
                push_pixel(x, top_y, &mut rs, &mut gs, &mut bs);
            }
            if bot_y < h {
                push_pixel(x, bot_y, &mut rs, &mut gs, &mut bs);
            }
            x += step_x;
        }

        let left_x = x0 - offset;
        let right_x = x1 - 1 + offset;
        let mut y = y0.max(0);
        let y_end = (y1 - 1).min(h - 1);
        while y <= y_end {
            if left_x >= 0 {
                push_pixel(left_x, y, &mut rs, &mut gs, &mut bs);
            }
            if right_x < w {
                push_pixel(right_x, y, &mut rs, &mut gs, &mut bs);
            }
            y += step_y;
        }
    }

    // Fallback: if bbox spans the entire image, sample the image's outer 1px border.
    if rs.is_empty() {
        let mut x = x0;
        while x < x1 {
            push_pixel(x, y0, &mut rs, &mut gs, &mut bs);
            push_pixel(x, y1 - 1, &mut rs, &mut gs, &mut bs);
            x += step_x;
        }
        let mut y = y0;
        while y < y1 {
            push_pixel(x0, y, &mut rs, &mut gs, &mut bs);
            push_pixel(x1 - 1, y, &mut rs, &mut gs, &mut bs);
            y += step_y;
        }
    }

    if rs.is_empty() {
        return [0x1A, 0x1D, 0x24];
    }

    [median_u8(&mut rs), median_u8(&mut gs), median_u8(&mut bs)]
}

#[inline]
fn median_u8(values: &mut [u8]) -> u8 {
    let mid = values.len() / 2;
    let (_, median, _) = values.select_nth_unstable(mid);
    *median
}

/// Composites `translated_lines` directly over `original` using each line's `OcrLine::bbox`.
///
/// Uses Windows Imaging Component (`IWICBitmap`) + Direct2D (`CreateWicBitmapRenderTarget`)
/// + DirectWrite (`IDWriteTextLayout`) for crisp hardware-matched ClearType CJK + Latin text.
pub fn render_inplace_translation(
    original: &CapturedImage,
    lines: &[OcrLine],
    translated_lines: &[String],
) -> Result<CapturedImage, PanelError> {
    let expected = (original.width as usize)
        .saturating_mul(original.height as usize)
        .saturating_mul(4);
    if original.width == 0 || original.height == 0 || original.bgra.len() < expected {
        return Err(PanelError::InvalidImage(
            "cannot render in-place overlay on empty or truncated CapturedImage".into(),
        ));
    }

    if lines.is_empty() || translated_lines.is_empty() {
        return Ok(original.clone());
    }

    // Ensure COM is initialized on the calling thread (safe if already initialized in STA/MTA).
    let com_hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    let _com_guard = ComUninitGuard(com_hr.is_ok());

    let wic_factory: IWICImagingFactory = unsafe {
        CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
            .map_err(|e| PanelError::Graphics(format!("CoCreateInstance(WIC) failed: {e}")))?
    };

    let wic_bitmap = unsafe {
        wic_factory
            .CreateBitmap(
                original.width,
                original.height,
                &GUID_WICPixelFormat32bppBGR,
                WICBitmapCacheOnLoad,
            )
            .map_err(|e| {
                PanelError::Graphics(format!("IWICImagingFactory::CreateBitmap failed: {e}"))
            })?
    };

    // Upload original BGRA8 pixels into the WIC bitmap (forcing opaque alpha=255).
    {
        let full_rect = WICRect {
            X: 0,
            Y: 0,
            Width: original.width as i32,
            Height: original.height as i32,
        };
        let lock = unsafe {
            wic_bitmap
                .Lock(&full_rect, WICBitmapLockWrite.0 as u32)
                .map_err(|e| PanelError::Graphics(format!("IWICBitmap::Lock failed: {e}")))?
        };
        let dst_stride = unsafe {
            lock.GetStride().map_err(|e| {
                PanelError::Graphics(format!("IWICBitmapLock::GetStride failed: {e}"))
            })?
        } as usize;
        let mut buf_size: u32 = 0;
        let mut data_ptr: *mut u8 = std::ptr::null_mut();
        unsafe {
            lock.GetDataPointer(&mut buf_size, &mut data_ptr)
                .map_err(|e| {
                    PanelError::Graphics(format!("IWICBitmapLock::GetDataPointer failed: {e}"))
                })?;
        }
        if data_ptr.is_null() {
            return Err(PanelError::Graphics(
                "IWICBitmapLock returned null pixel buffer".into(),
            ));
        }

        let row_bytes = (original.width as usize) * 4;
        let dst_slice = unsafe { std::slice::from_raw_parts_mut(data_ptr, buf_size as usize) };
        for y in 0..(original.height as usize) {
            let src_row = &original.bgra[y * row_bytes..(y + 1) * row_bytes];
            let dst_row = &mut dst_slice[y * dst_stride..y * dst_stride + row_bytes];
            for (s, d) in src_row.chunks_exact(4).zip(dst_row.chunks_exact_mut(4)) {
                d[0] = s[0];
                d[1] = s[1];
                d[2] = s[2];
                d[3] = 255;
            }
        }
    }

    let d2d_factory: ID2D1Factory = unsafe {
        D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)
            .map_err(|e| PanelError::Graphics(format!("D2D1CreateFactory failed: {e}")))?
    };
    let dwrite_factory: IDWriteFactory = unsafe {
        DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)
            .map_err(|e| PanelError::Graphics(format!("DWriteCreateFactory failed: {e}")))?
    };

    // Opaque 32bppBGR (`D2D1_ALPHA_MODE_IGNORE`) enables true subpixel ClearType on WIC targets.
    let rt_props = D2D1_RENDER_TARGET_PROPERTIES {
        r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
        pixelFormat: D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_IGNORE,
        },
        dpiX: 96.0,
        dpiY: 96.0,
        usage: D2D1_RENDER_TARGET_USAGE_NONE,
        minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
    };

    let rt = unsafe {
        d2d_factory
            .CreateWicBitmapRenderTarget(&wic_bitmap, &rt_props)
            .map_err(|e| PanelError::Graphics(format!("CreateWicBitmapRenderTarget failed: {e}")))?
    };

    let img_w = original.width as f32;
    let img_h = original.height as f32;

    unsafe {
        rt.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
        rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_CLEARTYPE);
        rt.BeginDraw();
    }

    for (line, translated) in lines.iter().zip(translated_lines.iter()) {
        let trimmed = translated.trim();
        if trimmed.is_empty() {
            continue;
        }

        let bx = line.bbox[0].clamp(0.0, img_w);
        let by = line.bbox[1].clamp(0.0, img_h);
        let bw = line.bbox[2].min(img_w - bx);
        let bh = line.bbox[3].min(img_h - by);
        if bw < 4.0 || bh < 4.0 {
            continue;
        }

        let bg_rgb = sample_border_median_rgb(original, line.bbox);
        let ink_token = select_contrast_ink(bg_rgb);

        // Softly padded rounded patch (2 px padding, 4 px corner radius, 0.94 alpha).
        let pad = 2.0f32;
        let patch_rect = D2D_RECT_F {
            left: (bx - pad).max(0.0),
            top: (by - pad).max(0.0),
            right: (bx + bw + pad).min(img_w),
            bottom: (by + bh + pad).min(img_h),
        };
        let patch_w = (patch_rect.right - patch_rect.left).max(4.0);
        let patch_h = (patch_rect.bottom - patch_rect.top).max(4.0);
        let corner = 4.0f32.min(patch_h * 0.35).min(patch_w * 0.35);

        let patch_color = D2D1_COLOR_F {
            r: (bg_rgb[0] as f32) / 255.0,
            g: (bg_rgb[1] as f32) / 255.0,
            b: (bg_rgb[2] as f32) / 255.0,
            a: 0.94,
        };

        if let Ok(bg_brush) = unsafe { rt.CreateSolidColorBrush(&patch_color, None) } {
            let rr = D2D1_ROUNDED_RECT {
                rect: patch_rect,
                radiusX: corner,
                radiusY: corner,
            };
            let b: ID2D1Brush = bg_brush.into();
            unsafe {
                rt.FillRoundedRectangle(&rr, &b);
            }
        }

        // Fit translated text into the inner padded area using DirectWrite binary search.
        let inner_pad_x = 3.0f32.min(patch_w * 0.12);
        let inner_pad_y = 1.5f32.min(patch_h * 0.10);
        let inner_w = (patch_w - inner_pad_x * 2.0).max(4.0);
        let inner_h = (patch_h - inner_pad_y * 2.0).max(4.0);

        if let Ok((layout, metrics)) =
            fit_text_layout(&dwrite_factory, trimmed, inner_w, inner_h, bh)
        {
            if let Ok(ink_brush) = unsafe { rt.CreateSolidColorBrush(&color_f(ink_token), None) } {
                let text_y = patch_rect.top + ((patch_h - metrics.height) * 0.5).max(inner_pad_y);
                let origin = Vector2 {
                    X: patch_rect.left + inner_pad_x,
                    Y: text_y,
                };
                let b: ID2D1Brush = ink_brush.into();
                unsafe {
                    rt.PushAxisAlignedClip(&patch_rect, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
                    rt.DrawTextLayout(origin, &layout, &b, D2D1_DRAW_TEXT_OPTIONS_CLIP);
                    rt.PopAxisAlignedClip();
                }
            }
        }
    }

    unsafe {
        rt.EndDraw(None, None)
            .map_err(|e| PanelError::Graphics(format!("WIC RenderTarget EndDraw failed: {e}")))?;
    }

    // Read composited BGRA8 pixels back out of the WIC bitmap.
    let stride = original.width * 4;
    let mut out_bgra = vec![0u8; expected];
    let full_rect = WICRect {
        X: 0,
        Y: 0,
        Width: original.width as i32,
        Height: original.height as i32,
    };
    unsafe {
        wic_bitmap
            .CopyPixels(&full_rect, stride, &mut out_bgra)
            .map_err(|e| PanelError::Graphics(format!("IWICBitmap::CopyPixels failed: {e}")))?;
    }

    // Ensure opaque alpha=255 for consistent downstream PNG/D2D/Clipboard output.
    for px in out_bgra.chunks_exact_mut(4) {
        px[3] = 255;
    }

    Ok(CapturedImage {
        width: original.width,
        height: original.height,
        bgra: out_bgra,
    })
}

/// Uses binary search over `[9.0, clamp(box_h * 0.85, 9.0, 36.0)]` to find the largest font
/// size whose DirectWrite layout fits cleanly within `(max_w, max_h)`.
fn fit_text_layout(
    dwrite: &IDWriteFactory,
    text: &str,
    max_w: f32,
    max_h: f32,
    box_h: f32,
) -> Result<(IDWriteTextLayout, DWRITE_TEXT_METRICS), PanelError> {
    let min_size = 9.0f32;
    let max_size = (box_h * 0.85).clamp(min_size, 36.0);
    let wide = to_wide(text);
    let family_w = to_wide_null(fonts::PRIMARY_UI);
    let locale_w = to_wide_null("zh-CN");
    let weight = if box_h <= 22.0 {
        DWRITE_FONT_WEIGHT_SEMI_BOLD
    } else {
        DWRITE_FONT_WEIGHT_NORMAL
    };

    let build = |font_size: f32,
                 ellipsis: bool|
     -> Result<(IDWriteTextLayout, DWRITE_TEXT_METRICS), PanelError> {
        let fmt = unsafe {
            dwrite
                .CreateTextFormat(
                    PCWSTR(family_w.as_ptr()),
                    None,
                    weight,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    font_size,
                    PCWSTR(locale_w.as_ptr()),
                )
                .map_err(|e| PanelError::Graphics(format!("CreateTextFormat failed: {e}")))?
        };
        unsafe {
            let _ = fmt.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING);
            let _ = fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR);
            let _ = fmt.SetWordWrapping(if max_h < font_size * 1.9 {
                DWRITE_WORD_WRAPPING_EMERGENCY_BREAK
            } else {
                DWRITE_WORD_WRAPPING_WRAP
            });
            if ellipsis {
                if let Ok(sign) = dwrite.CreateEllipsisTrimmingSign(&fmt) {
                    let trimming = DWRITE_TRIMMING {
                        granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                        delimiter: 0,
                        delimiterCount: 0,
                    };
                    let _ = fmt.SetTrimming(&trimming, &sign);
                }
            }
        }
        let layout = unsafe {
            dwrite
                .CreateTextLayout(&wide, &fmt, max_w, max_h)
                .map_err(|e| PanelError::Graphics(format!("CreateTextLayout failed: {e}")))?
        };
        let mut metrics = DWRITE_TEXT_METRICS::default();
        unsafe {
            layout
                .GetMetrics(&mut metrics)
                .map_err(|e| PanelError::Graphics(format!("GetMetrics failed: {e}")))?;
        }
        Ok((layout, metrics))
    };

    let mut lo = min_size;
    let mut hi = max_size;
    let mut best: Option<(IDWriteTextLayout, DWRITE_TEXT_METRICS)> = None;

    for _ in 0..10 {
        let mid = (lo + hi) * 0.5;
        let (layout, m) = build(mid, false)?;
        let fits = m.height <= max_h + 0.75 && m.widthIncludingTrailingWhitespace <= max_w + 0.75;
        if fits {
            best = Some((layout, m));
            lo = mid;
        } else {
            hi = mid;
        }
    }

    if let Some(found) = best {
        Ok(found)
    } else {
        // At minimum 9px, enable ellipsis trimming so ultra-dense lines still stay readable.
        build(min_size, true)
    }
}

struct ComUninitGuard(bool);

impl Drop for ComUninitGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe {
                windows::Win32::System::Com::CoUninitialize();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_solid_image(width: u32, height: u32, rgb: [u8; 3]) -> CapturedImage {
        let mut bgra = Vec::with_capacity((width * height * 4) as usize);
        for _ in 0..(width * height) {
            bgra.push(rgb[2]);
            bgra.push(rgb[1]);
            bgra.push(rgb[0]);
            bgra.push(255);
        }
        CapturedImage {
            width,
            height,
            bgra,
        }
    }

    fn set_pixel(img: &mut CapturedImage, x: u32, y: u32, rgb: [u8; 3]) {
        let idx = ((y * img.width + x) * 4) as usize;
        img.bgra[idx] = rgb[2];
        img.bgra[idx + 1] = rgb[1];
        img.bgra[idx + 2] = rgb[0];
        img.bgra[idx + 3] = 255;
    }

    #[test]
    fn wcag_selects_light_ink_on_dark_and_dark_ink_on_light() {
        // Dark graphite UI background -> crisp light ink (#F4F6FA)
        assert_eq!(select_contrast_ink([0x12, 0x14, 0x18]), LIGHT_INK);
        assert_eq!(select_contrast_ink([0x1E, 0x29, 0x3B]), LIGHT_INK);
        assert_eq!(select_contrast_ink([0x00, 0x00, 0x00]), LIGHT_INK);

        // Light paper / web background -> crisp dark ink (#111318)
        assert_eq!(select_contrast_ink([0xFF, 0xFF, 0xFF]), DARK_INK);
        assert_eq!(select_contrast_ink([0xF3, 0xF4, 0xF6]), DARK_INK);
        assert_eq!(select_contrast_ink([0xFE, 0xF0, 0x8A]), DARK_INK);

        // Saturated accent button (#2563EB blue -> darker luminance, prefers light ink)
        assert_eq!(select_contrast_ink([0x25, 0x63, 0xEB]), LIGHT_INK);
        // Bright ice-teal (#5EEAD4 -> high luminance, prefers dark ink)
        assert_eq!(select_contrast_ink([0x5E, 0xEA, 0xD4]), DARK_INK);
    }

    #[test]
    fn wcag_relative_luminance_matches_black_and_white_bounds() {
        assert!((wcag_relative_luminance(0, 0, 0) - 0.0).abs() < 1e-6);
        assert!((wcag_relative_luminance(255, 255, 255) - 1.0).abs() < 1e-5);
        let ratio = wcag_contrast_ratio([0, 0, 0], [255, 255, 255]);
        assert!((ratio - 21.0).abs() < 0.05);
    }

    #[test]
    fn sample_border_median_ignores_outlier_pixels_outside_bbox() {
        let mut img = make_solid_image(120, 80, [0x22, 0x28, 0x34]);

        // Fill interior of bbox [20, 20, 60, 20] with bright white text strokes
        for y in 20..40 {
            for x in 20..80 {
                set_pixel(&mut img, x, y, [0xFF, 0xFF, 0xFF]);
            }
        }

        // Sprinkle a few bright red outlier pixels in the outer ring (e.g. nearby icon)
        for x in 20..25 {
            set_pixel(&mut img, x, 17, [0xFF, 0x00, 0x00]);
        }

        let sampled = sample_border_median_rgb(&img, [20.0, 20.0, 60.0, 20.0]);
        assert_eq!(sampled, [0x22, 0x28, 0x34]);
    }

    #[test]
    fn sample_border_median_handles_edge_touching_bbox_gracefully() {
        let img = make_solid_image(40, 20, [0xFA, 0xF8, 0xF5]);
        // Bbox fills the entire image (no outer pixels exist)
        let sampled = sample_border_median_rgb(&img, [0.0, 0.0, 40.0, 20.0]);
        assert_eq!(sampled, [0xFA, 0xF8, 0xF5]);
    }

    #[test]
    fn renders_inplace_translation_overlay_via_wic_direct2d_directwrite() {
        let img = make_solid_image(320, 120, [0x18, 0x1B, 0x22]);
        let line = OcrLine {
            text: "Hello World".to_string(),
            bbox: [24.0, 32.0, 240.0, 36.0],
            polygon: [[24.0, 32.0], [264.0, 32.0], [264.0, 68.0], [24.0, 68.0]],
            confidence: 0.99,
        };
        let out = render_inplace_translation(&img, &[line], &["你好，世界！".to_string()])
            .expect("WIC + Direct2D + DirectWrite in-place render should succeed");
        assert_eq!(out.width, 320);
        assert_eq!(out.height, 120);
        assert_eq!(out.bgra.len(), 320 * 120 * 4);
        // Verify translated text pixels actually rendered inside the text box (not identical to uniform dark bg).
        assert_ne!(out.bgra, img.bgra);
    }
}
