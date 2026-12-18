//! Core domain types, geometry math, BGRA image codec helpers, and Direct2D
//! theme conversion utilities for `cuttool-capture`.

use std::io::Cursor;
use std::path::Path;
use std::sync::Once;

use cuttool_common::theme::ColorToken;
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::PngEncoder;
use image::{ExtendedColorType, ImageEncoder};
use thiserror::Error;
use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};

/// Unified error type returned by screen capture, overlay, clipboard, export,
/// and pin window operations.
#[derive(Debug, Error)]
pub enum CaptureError {
    #[error("screen capture failed: {0}")]
    ScreenCapture(String),

    #[error("selection rectangle is empty or out of bounds")]
    EmptySelection,

    #[error("invalid image buffer: {0}")]
    InvalidImage(String),

    #[error("image encoding/decoding error: {0}")]
    ImageCodec(#[from] image::ImageError),

    #[error("clipboard operation failed: {0}")]
    Clipboard(String),

    #[error("file I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("Windows API error: {0}")]
    Win32(#[from] windows::core::Error),

    #[error("overlay window error: {0}")]
    Overlay(String),

    #[error("pin window error: {0}")]
    Pin(String),
}

/// Physical screen-space rectangle (`left..right`, `top..bottom`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ScreenRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl ScreenRect {
    /// Creates a new rectangle from its edge coordinates.
    #[inline]
    pub const fn new(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self {
            left,
            top,
            right,
            bottom,
        }
    }

    /// Creates a rectangle from top-left origin and dimensions.
    #[inline]
    pub const fn from_xywh(x: i32, y: i32, width: i32, height: i32) -> Self {
        Self {
            left: x,
            top: y,
            right: x.saturating_add(width),
            bottom: y.saturating_add(height),
        }
    }

    /// Width in physical pixels (`right - left`). May be negative if unnormalized.
    #[inline]
    pub fn width(&self) -> i32 {
        self.right - self.left
    }

    /// Height in physical pixels (`bottom - top`). May be negative if unnormalized.
    #[inline]
    pub fn height(&self) -> i32 {
        self.bottom - self.top
    }

    /// Returns `true` if width or height is less than or equal to zero.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.width() <= 0 || self.height() <= 0
    }

    /// Returns a rectangle with `left <= right` and `top <= bottom`.
    #[inline]
    pub fn normalized(&self) -> Self {
        let (left, right) = if self.left <= self.right {
            (self.left, self.right)
        } else {
            (self.right, self.left)
        };
        let (top, bottom) = if self.top <= self.bottom {
            (self.top, self.bottom)
        } else {
            (self.bottom, self.top)
        };
        Self {
            left,
            top,
            right,
            bottom,
        }
    }

    /// Returns `true` if the screen point `(x, y)` lies inside `[left, right) × [top, bottom)`.
    #[inline]
    pub fn contains(&self, x: i32, y: i32) -> bool {
        let r = self.normalized();
        x >= r.left && x < r.right && y >= r.top && y < r.bottom
    }

    /// Intersects `self` with `bounds`, returning an empty rectangle if disjoint.
    #[inline]
    pub fn intersect(&self, bounds: ScreenRect) -> Self {
        let a = self.normalized();
        let b = bounds.normalized();
        let left = a.left.max(b.left);
        let top = a.top.max(b.top);
        let right = a.right.min(b.right);
        let bottom = a.bottom.min(b.bottom);
        if right <= left || bottom <= top {
            Self::default()
        } else {
            Self {
                left,
                top,
                right,
                bottom,
            }
        }
    }

    /// Translates the rectangle by `(dx, dy)`.
    #[inline]
    pub fn offset(&self, dx: i32, dy: i32) -> Self {
        Self {
            left: self.left.saturating_add(dx),
            top: self.top.saturating_add(dy),
            right: self.right.saturating_add(dx),
            bottom: self.bottom.saturating_add(dy),
        }
    }

    /// Clamps the rectangle inside `bounds`, preserving its size when possible.
    #[inline]
    pub fn clamp_within(&self, bounds: ScreenRect) -> Self {
        let r = self.normalized();
        let b = bounds.normalized();
        let w = r.width().min(b.width()).max(0);
        let h = r.height().min(b.height()).max(0);
        let max_left = b.right - w;
        let max_top = b.bottom - h;
        let left = r.left.clamp(b.left, max_left.max(b.left));
        let top = r.top.clamp(b.top, max_top.max(b.top));
        Self {
            left,
            top,
            right: left + w,
            bottom: top + h,
        }
    }
}

/// Captured uncompressed image in tightly packed top-down 32-bit BGRA8 pixel format
/// (`4` bytes per pixel: `[B, G, R, A]`), directly compatible with Direct2D
/// `DXGI_FORMAT_B8G8R8A8_UNORM` and Windows GDI DIBs.
#[derive(Debug, Clone)]
pub struct CapturedImage {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

impl CapturedImage {
    /// Validates dimensions and backing byte slice length.
    fn validate(&self) -> Result<(), CaptureError> {
        if self.width == 0 || self.height == 0 {
            return Err(CaptureError::InvalidImage(
                "image width and height must be non-zero".to_string(),
            ));
        }
        let expected = (self.width as usize)
            .checked_mul(self.height as usize)
            .and_then(|px| px.checked_mul(4))
            .ok_or_else(|| CaptureError::InvalidImage("image dimensions overflow".to_string()))?;
        if self.bgra.len() != expected {
            return Err(CaptureError::InvalidImage(format!(
                "expected {} BGRA bytes for {}x{}, got {}",
                expected,
                self.width,
                self.height,
                self.bgra.len()
            )));
        }
        Ok(())
    }

    /// Reads the `(r, g, b)` color at physical pixel coordinates `(x, y)`, if in bounds.
    #[inline]
    pub fn pixel_rgb(&self, x: i32, y: i32) -> Option<(u8, u8, u8)> {
        if x < 0 || y < 0 || (x as u32) >= self.width || (y as u32) >= self.height {
            return None;
        }
        let idx = ((y as usize) * (self.width as usize) + (x as usize)) * 4;
        if idx + 3 >= self.bgra.len() {
            return None;
        }
        Some((self.bgra[idx + 2], self.bgra[idx + 1], self.bgra[idx]))
    }

    /// Encodes the image as lossless RGBA8 PNG bytes.
    pub fn to_png_bytes(&self) -> Result<Vec<u8>, CaptureError> {
        self.validate()?;
        let mut rgba = Vec::with_capacity(self.bgra.len());
        for px in self.bgra.chunks_exact(4) {
            rgba.push(px[2]); // R
            rgba.push(px[1]); // G
            rgba.push(px[0]); // B
            rgba.push(px[3]); // A
        }

        let mut out = Vec::new();
        let encoder = PngEncoder::new(Cursor::new(&mut out));
        encoder.write_image(&rgba, self.width, self.height, ExtendedColorType::Rgba8)?;
        Ok(out)
    }

    /// Encodes the image as RGB8 JPEG bytes (composited onto white for transparent pixels).
    pub fn to_jpeg_bytes(&self, quality: u8) -> Result<Vec<u8>, CaptureError> {
        self.validate()?;
        let pixel_count = (self.width as usize) * (self.height as usize);
        let mut rgb = Vec::with_capacity(pixel_count * 3);
        for px in self.bgra.chunks_exact(4) {
            let b = px[0] as u32;
            let g = px[1] as u32;
            let r = px[2] as u32;
            let a = px[3] as u32;
            if a == 255 {
                rgb.push(r as u8);
                rgb.push(g as u8);
                rgb.push(b as u8);
            } else {
                let inv = 255 - a;
                rgb.push(((r * a + 255 * inv + 127) / 255) as u8);
                rgb.push(((g * a + 255 * inv + 127) / 255) as u8);
                rgb.push(((b * a + 255 * inv + 127) / 255) as u8);
            }
        }

        let mut out = Vec::new();
        let mut encoder = JpegEncoder::new_with_quality(&mut out, quality.clamp(1, 100));
        encoder.encode(&rgb, self.width, self.height, ExtendedColorType::Rgb8)?;
        Ok(out)
    }

    /// Decodes PNG bytes into a BGRA8 [`CapturedImage`].
    pub fn from_png_bytes(bytes: &[u8]) -> Result<Self, CaptureError> {
        let dyn_img = image::load_from_memory_with_format(bytes, image::ImageFormat::Png)?;
        let rgba = dyn_img.to_rgba8();
        let (width, height) = rgba.dimensions();
        Ok(Self::from_rgba_raw(width, height, rgba.as_raw()))
    }

    /// Loads any supported image file (PNG, JPEG, BMP) from disk into BGRA8.
    pub fn from_file(path: &Path) -> Result<Self, CaptureError> {
        let dyn_img = image::open(path)?;
        let rgba = dyn_img.to_rgba8();
        let (width, height) = rgba.dimensions();
        Ok(Self::from_rgba_raw(width, height, rgba.as_raw()))
    }

    /// Converts tightly packed RGBA8 bytes into a BGRA8 [`CapturedImage`].
    pub(crate) fn from_rgba_raw(width: u32, height: u32, rgba: &[u8]) -> Self {
        let mut bgra = Vec::with_capacity(rgba.len());
        for px in rgba.chunks_exact(4) {
            bgra.push(px[2]); // B
            bgra.push(px[1]); // G
            bgra.push(px[0]); // R
            bgra.push(px[3]); // A
        }
        Self {
            width,
            height,
            bgra,
        }
    }

    /// Crops a screen-space rectangle out of this image whose top-left sits at
    /// `(origin_x, origin_y)` in virtual screen coordinates.
    pub fn crop(
        &self,
        rect: ScreenRect,
        origin_x: i32,
        origin_y: i32,
    ) -> Result<Self, CaptureError> {
        self.validate()?;
        let norm = rect.normalized();
        if norm.is_empty() {
            return Err(CaptureError::EmptySelection);
        }

        let rel_left = (norm.left - origin_x).clamp(0, self.width as i32);
        let rel_top = (norm.top - origin_y).clamp(0, self.height as i32);
        let rel_right = (norm.right - origin_x).clamp(0, self.width as i32);
        let rel_bottom = (norm.bottom - origin_y).clamp(0, self.height as i32);

        let crop_w = rel_right - rel_left;
        let crop_h = rel_bottom - rel_top;
        if crop_w <= 0 || crop_h <= 0 {
            return Err(CaptureError::EmptySelection);
        }

        let src_stride = (self.width as usize) * 4;
        let dst_stride = (crop_w as usize) * 4;
        let x_byte = (rel_left as usize) * 4;
        let mut out = vec![0u8; dst_stride * (crop_h as usize)];

        for row in 0..(crop_h as usize) {
            let src_start = ((rel_top as usize) + row) * src_stride + x_byte;
            let dst_start = row * dst_stride;
            out[dst_start..dst_start + dst_stride]
                .copy_from_slice(&self.bgra[src_start..src_start + dst_stride]);
        }

        Ok(Self {
            width: crop_w as u32,
            height: crop_h as u32,
            bgra: out,
        })
    }
}

/// User action chosen from the capture overlay toolbar or keyboard shortcuts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureAction {
    Copy,
    Pin,
    Ocr,
    Translate,
    Save,
    SaveAs,
    Cancel,
}

/// Result returned when [`crate::run_capture_overlay`] completes.
#[derive(Debug, Clone)]
pub struct CaptureOutcome {
    pub action: CaptureAction,
    pub image: Option<CapturedImage>,
    pub selection_rect: ScreenRect,
}

/// Events emitted by an active Screen Pin window back to the host application.
#[derive(Debug, Clone)]
pub enum PinAction {
    Ocr(CapturedImage, ScreenRect),
    Translate(CapturedImage, ScreenRect),
    Copy(CapturedImage),
    Save(CapturedImage),
    ToggleInPlace,
    Closed,
}

/// Converts a shared [`ColorToken`] into Direct2D's `D2D1_COLOR_F`.
#[inline]
pub(crate) const fn color_f(token: ColorToken) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: token.rf,
        g: token.gf,
        b: token.bf,
        a: token.af,
    }
}

/// Encodes a Rust `&str` as a null-terminated UTF-16 `Vec<u16>` for Win32 APIs.
#[inline]
pub(crate) fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Encodes a Rust `&str` as UTF-16 code units without a trailing NUL (for DirectWrite).
#[inline]
pub(crate) fn to_wide_slice(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

/// Best-effort PerMonitorV2 DPI awareness initialization (safe to call repeatedly;
/// no-op if the host executable already configured DPI awareness).
pub(crate) fn ensure_per_monitor_dpi_awareness() {
    static DPI_INIT: Once = Once::new();
    DPI_INIT.call_once(|| unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screen_rect_normalization_and_math() {
        let raw = ScreenRect::new(300, 400, 100, 150);
        assert_eq!(raw.width(), -200);
        assert_eq!(raw.height(), -250);
        assert!(raw.is_empty());

        let norm = raw.normalized();
        assert_eq!(norm, ScreenRect::new(100, 150, 300, 400));
        assert_eq!(norm.width(), 200);
        assert_eq!(norm.height(), 250);
        assert!(!norm.is_empty());
        assert!(norm.contains(100, 150));
        assert!(norm.contains(299, 399));
        assert!(!norm.contains(300, 400));
    }

    #[test]
    fn screen_rect_intersect_and_clamp() {
        let bounds = ScreenRect::new(0, 0, 2560, 1600);
        let r = ScreenRect::new(-40, 1500, 200, 1700);
        assert_eq!(r.intersect(bounds), ScreenRect::new(0, 1500, 200, 1600));

        let clamped = r.clamp_within(bounds);
        assert_eq!(clamped.width(), 240);
        assert_eq!(clamped.height(), 200);
        assert_eq!(clamped, ScreenRect::new(0, 1400, 240, 1600));

        let disjoint = ScreenRect::new(3000, 100, 3100, 200).intersect(bounds);
        assert!(disjoint.is_empty());
    }

    #[test]
    fn captured_image_crop_and_codec_roundtrip() {
        // 4x3 synthetic BGRA image with distinct RGB pixels.
        let mut bgra = Vec::with_capacity(4 * 3 * 4);
        for y in 0..3u8 {
            for x in 0..4u8 {
                let r = 40 + x * 50;
                let g = 80 + y * 60;
                let b = 200 - x * 20;
                bgra.extend_from_slice(&[b, g, r, 255]);
            }
        }
        let img = CapturedImage {
            width: 4,
            height: 3,
            bgra,
        };

        // Crop middle 2x2 region with negative virtual desktop origin.
        let cropped = img
            .crop(ScreenRect::new(-99, -49, -97, -47), -100, -50)
            .expect("crop should succeed");
        assert_eq!(cropped.width, 2);
        assert_eq!(cropped.height, 2);
        assert_eq!(cropped.pixel_rgb(0, 0), img.pixel_rgb(1, 1));
        assert_eq!(cropped.pixel_rgb(1, 1), img.pixel_rgb(2, 2));

        // PNG roundtrip must be lossless.
        let png = cropped.to_png_bytes().expect("png encode");
        let decoded = CapturedImage::from_png_bytes(&png).expect("png decode");
        assert_eq!(decoded.width, cropped.width);
        assert_eq!(decoded.height, cropped.height);
        assert_eq!(decoded.bgra, cropped.bgra);

        // JPEG encode should produce valid JPEG SOI/EOI markers.
        let jpg = cropped.to_jpeg_bytes(92).expect("jpeg encode");
        assert!(jpg.len() > 20);
        assert_eq!(&jpg[..2], &[0xFF, 0xD8]);
        assert_eq!(&jpg[jpg.len() - 2..], &[0xFF, 0xD9]);
    }

    #[test]
    fn captured_image_crop_empty_or_out_of_bounds_errors() {
        let img = CapturedImage {
            width: 10,
            height: 10,
            bgra: vec![255; 10 * 10 * 4],
        };
        assert!(matches!(
            img.crop(ScreenRect::new(5, 5, 5, 10), 0, 0),
            Err(CaptureError::EmptySelection)
        ));
        assert!(matches!(
            img.crop(ScreenRect::new(20, 20, 30, 30), 0, 0),
            Err(CaptureError::EmptySelection)
        ));
    }
}
