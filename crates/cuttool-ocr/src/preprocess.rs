//! Image decoding, small-text upscaling, edge-sampled border padding,
//! and exact coordinate mapping back to original physical pixels.

use image::imageops::FilterType;
use image::{ColorType, DynamicImage, Rgb, RgbImage};

use crate::error::OcrError;

/// Snips shorter than this height (in px) trigger 2x Lanczos3 upscaling.
pub const SMALL_TEXT_HEIGHT_THRESHOLD: u32 = 96;

/// Snips whose shorter side is below this threshold (in px) trigger 2x Lanczos3 upscaling.
pub const SMALL_TEXT_MIN_SIDE_THRESHOLD: u32 = 160;

/// Default upscale factor applied to small/tight text snips.
pub const SMALL_TEXT_UPSCALE_FACTOR: f32 = 2.0;

/// Maximum permitted dimension after small-text upscaling to bound peak memory on ultra-wide banners.
pub const MAX_UPSCALED_DIMENSION: u32 = 4096;

/// Solid edge-sampled border added around all 4 sides to prevent DBNet edge clipping.
pub const BORDER_PAD_PX: u32 = 24;

/// Maximum number of perimeter samples used when estimating median edge color.
const MAX_EDGE_SAMPLES: usize = 2048;

/// Preprocessed RGB image with exact affine transform parameters back to original coordinates.
#[derive(Debug, Clone)]
pub struct PreprocessedImage {
    /// Upscaled and edge-padded RGB image ready for OCR detection.
    pub image: RgbImage,
    /// Uniform scale factor applied to the original image prior to border padding (`1.0` or up to `2.0`).
    pub scale: f32,
    /// Symmetric solid border width (in preprocessed pixels) added to all four sides.
    pub pad: f32,
    /// Original decoded image width in pixels.
    pub orig_width: u32,
    /// Original decoded image height in pixels.
    pub orig_height: u32,
}

impl PreprocessedImage {
    /// Maps a point `(x, y)` in preprocessed image coordinates back to original image pixels,
    /// clamping cleanly to `[0..orig_width, 0..orig_height]`.
    #[inline]
    pub fn map_point_to_orig(&self, x: f32, y: f32) -> [f32; 2] {
        let inv_scale = if self.scale > 0.0 {
            1.0 / self.scale
        } else {
            1.0
        };
        let ox = ((x - self.pad) * inv_scale).clamp(0.0, self.orig_width as f32);
        let oy = ((y - self.pad) * inv_scale).clamp(0.0, self.orig_height as f32);
        [ox, oy]
    }

    /// Maps a 4-corner polygon from preprocessed coordinates back to original pixels
    /// and returns `(mapped_polygon, axis_aligned_bbox)` where `bbox = [x, y, width, height]`.
    pub fn map_polygon_to_orig(&self, poly: [[f32; 2]; 4]) -> ([[f32; 2]; 4], [f32; 4]) {
        let mapped = [
            self.map_point_to_orig(poly[0][0], poly[0][1]),
            self.map_point_to_orig(poly[1][0], poly[1][1]),
            self.map_point_to_orig(poly[2][0], poly[2][1]),
            self.map_point_to_orig(poly[3][0], poly[3][1]),
        ];
        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        for pt in &mapped {
            min_x = min_x.min(pt[0]);
            min_y = min_y.min(pt[1]);
            max_x = max_x.max(pt[0]);
            max_y = max_y.max(pt[1]);
        }
        let bbox = [
            min_x,
            min_y,
            (max_x - min_x).max(0.0),
            (max_y - min_y).max(0.0),
        ];
        (mapped, bbox)
    }

    /// Maps an original image point `(ox, oy)` forward into preprocessed image coordinates.
    #[inline]
    pub fn map_orig_to_prep(&self, ox: f32, oy: f32) -> [f32; 2] {
        [ox * self.scale + self.pad, oy * self.scale + self.pad]
    }
}

/// Decodes PNG, JPEG, or BMP bytes into a [`DynamicImage`], validating non-empty dimensions.
pub fn decode_image_bytes(image_bytes: &[u8]) -> Result<DynamicImage, OcrError> {
    if image_bytes.is_empty() {
        return Err(OcrError::InvalidImage("image byte buffer is empty".into()));
    }
    let img = image::load_from_memory(image_bytes)?;
    if img.width() == 0 || img.height() == 0 {
        return Err(OcrError::InvalidImage(
            "decoded image has zero width or height".into(),
        ));
    }
    Ok(img)
}

/// Converts any decoded [`DynamicImage`] to [`RgbImage`], compositing transparent pixels
/// cleanly onto a white backdrop so alpha-channel text PNGs remain legible.
pub fn dynamic_to_rgb(img: &DynamicImage) -> RgbImage {
    let has_alpha = matches!(
        img.color(),
        ColorType::Rgba8
            | ColorType::Rgba16
            | ColorType::Rgba32F
            | ColorType::La8
            | ColorType::La16
    );
    if !has_alpha {
        return img.to_rgb8();
    }

    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    let mut rgb = RgbImage::new(w, h);
    let src = rgba.as_raw();
    let dst = rgb.as_mut();

    for (px_src, px_dst) in src.chunks_exact(4).zip(dst.chunks_exact_mut(3)) {
        let a = px_src[3] as u16;
        if a == 255 {
            px_dst[0] = px_src[0];
            px_dst[1] = px_src[1];
            px_dst[2] = px_src[2];
        } else if a == 0 {
            px_dst[0] = 255;
            px_dst[1] = 255;
            px_dst[2] = 255;
        } else {
            let inv_a = 255 - a;
            px_dst[0] = ((px_src[0] as u16 * a + 255 * inv_a + 127) / 255) as u8;
            px_dst[1] = ((px_src[1] as u16 * a + 255 * inv_a + 127) / 255) as u8;
            px_dst[2] = ((px_src[2] as u16 * a + 255 * inv_a + 127) / 255) as u8;
        }
    }
    rgb
}

/// Decodes and preprocesses raw PNG/JPEG/BMP bytes for OCR.
pub fn preprocess_bytes(image_bytes: &[u8]) -> Result<PreprocessedImage, OcrError> {
    let decoded = decode_image_bytes(image_bytes)?;
    preprocess_image(&decoded)
}

/// Preprocesses a decoded [`DynamicImage`] with small-text boost and edge-sampled border padding.
pub fn preprocess_image(img: &DynamicImage) -> Result<PreprocessedImage, OcrError> {
    let rgb = dynamic_to_rgb(img);
    preprocess_rgb(&rgb)
}

/// Preprocesses an [`RgbImage`] with small-text Lanczos3 upscaling and 24 px median-edge padding.
pub fn preprocess_rgb(rgb: &RgbImage) -> Result<PreprocessedImage, OcrError> {
    let (orig_width, orig_height) = rgb.dimensions();
    if orig_width == 0 || orig_height == 0 {
        return Err(OcrError::InvalidImage(
            "input RGB image has zero width or height".into(),
        ));
    }

    let needs_boost = orig_height < SMALL_TEXT_HEIGHT_THRESHOLD
        || orig_width.min(orig_height) < SMALL_TEXT_MIN_SIDE_THRESHOLD;

    let (scaled_img, scale) = if needs_boost {
        let max_dim = orig_width.max(orig_height) as f32;
        let capped_scale = (MAX_UPSCALED_DIMENSION as f32 / max_dim).min(SMALL_TEXT_UPSCALE_FACTOR);
        if capped_scale > 1.01 {
            let new_w = ((orig_width as f32 * capped_scale).round() as u32)
                .clamp(1, MAX_UPSCALED_DIMENSION);
            let new_h = ((orig_height as f32 * capped_scale).round() as u32)
                .clamp(1, MAX_UPSCALED_DIMENSION);
            let actual_scale = if new_w == orig_width.saturating_mul(2)
                && new_h == orig_height.saturating_mul(2)
            {
                SMALL_TEXT_UPSCALE_FACTOR
            } else {
                capped_scale
            };
            let resized = image::imageops::resize(rgb, new_w, new_h, FilterType::Lanczos3);
            (resized, actual_scale)
        } else {
            (rgb.clone(), 1.0_f32)
        }
    } else {
        (rgb.clone(), 1.0_f32)
    };

    let border_color = compute_median_edge_rgb(&scaled_img);
    let padded = add_solid_border(&scaled_img, BORDER_PAD_PX, border_color);

    Ok(PreprocessedImage {
        image: padded,
        scale,
        pad: BORDER_PAD_PX as f32,
        orig_width,
        orig_height,
    })
}

/// Computes the per-channel median RGB color across the four outer edges of `img`.
pub fn compute_median_edge_rgb(img: &RgbImage) -> [u8; 3] {
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 {
        return [255, 255, 255];
    }

    let perimeter = (2 * (w as usize + h as usize)).max(1);
    let step = (perimeter / MAX_EDGE_SAMPLES).max(1) as u32;

    let approx_cap = (perimeter / step as usize) + 8;
    let mut rs = Vec::with_capacity(approx_cap);
    let mut gs = Vec::with_capacity(approx_cap);
    let mut bs = Vec::with_capacity(approx_cap);

    let mut push_px = |px: &Rgb<u8>| {
        rs.push(px.0[0]);
        gs.push(px.0[1]);
        bs.push(px.0[2]);
    };

    // Top and bottom rows
    let mut x = 0;
    while x < w {
        push_px(img.get_pixel(x, 0));
        if h > 1 {
            push_px(img.get_pixel(x, h - 1));
        }
        x = x.saturating_add(step);
    }

    // Left and right columns (excluding corners already sampled when step == 1)
    if h > 2 {
        let mut y = 1;
        while y < h - 1 {
            push_px(img.get_pixel(0, y));
            if w > 1 {
                push_px(img.get_pixel(w - 1, y));
            }
            y = y.saturating_add(step);
        }
    }

    if rs.is_empty() {
        let px = img.get_pixel(0, 0).0;
        return px;
    }

    let mid = rs.len() / 2;
    let (_, r_med, _) = rs.select_nth_unstable(mid);
    let (_, g_med, _) = gs.select_nth_unstable(mid);
    let (_, b_med, _) = bs.select_nth_unstable(mid);
    [*r_med, *g_med, *b_med]
}

/// Pads `img` on all four sides with `pad` pixels of solid `rgb` color.
fn add_solid_border(img: &RgbImage, pad: u32, rgb: [u8; 3]) -> RgbImage {
    let (w, h) = img.dimensions();
    let out_w = w + 2 * pad;
    let out_h = h + 2 * pad;
    let mut out = RgbImage::from_pixel(out_w, out_h, Rgb(rgb));

    let src_stride = (w as usize) * 3;
    let dst_stride = (out_w as usize) * 3;
    let pad_bytes = (pad as usize) * 3;
    let src_raw = img.as_raw();
    let dst_raw = out.as_mut();

    for y in 0..(h as usize) {
        let src_start = y * src_stride;
        let dst_start = (y + pad as usize) * dst_stride + pad_bytes;
        dst_raw[dst_start..dst_start + src_stride]
            .copy_from_slice(&src_raw[src_start..src_start + src_stride]);
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgba, RgbaImage};

    #[test]
    fn small_snip_upscales_2x_and_roundtrips_coordinates() {
        // 200x40 single-line snip -> height < 96 => 2.0x Lanczos3 boost + 24px pad
        let img = RgbImage::from_pixel(200, 40, Rgb([26, 29, 36]));
        let prep = preprocess_rgb(&img).unwrap();

        assert_eq!(prep.orig_width, 200);
        assert_eq!(prep.orig_height, 40);
        assert!((prep.scale - 2.0).abs() < 1e-6);
        assert!((prep.pad - BORDER_PAD_PX as f32).abs() < 1e-6);
        assert_eq!(prep.image.width(), 200 * 2 + 2 * BORDER_PAD_PX);
        assert_eq!(prep.image.height(), 40 * 2 + 2 * BORDER_PAD_PX);

        // Exact coordinate roundtrip for interior point (75.5, 18.25)
        let fwd = prep.map_orig_to_prep(75.5, 18.25);
        assert!((fwd[0] - (75.5 * 2.0 + 24.0)).abs() < 1e-4);
        assert!((fwd[1] - (18.25 * 2.0 + 24.0)).abs() < 1e-4);

        let back = prep.map_point_to_orig(fwd[0], fwd[1]);
        assert!((back[0] - 75.5).abs() < 1e-4);
        assert!((back[1] - 18.25).abs() < 1e-4);

        // Points inside the 24px padding clamp cleanly to [0..orig]
        assert_eq!(prep.map_point_to_orig(0.0, 0.0), [0.0, 0.0]);
        assert_eq!(
            prep.map_point_to_orig(9999.0, 9999.0),
            [200.0_f32, 40.0_f32]
        );
    }

    #[test]
    fn large_image_keeps_native_scale_and_adds_edge_border() {
        let mut img = RgbImage::from_pixel(320, 240, Rgb([240, 242, 245]));
        // Add a few dark outlier pixels along the border to verify median robustness
        img.put_pixel(0, 0, Rgb([0, 0, 0]));
        img.put_pixel(319, 0, Rgb([10, 10, 10]));

        let prep = preprocess_rgb(&img).unwrap();
        assert!((prep.scale - 1.0).abs() < 1e-6);
        assert_eq!(prep.image.width(), 320 + 2 * BORDER_PAD_PX);
        assert_eq!(prep.image.height(), 240 + 2 * BORDER_PAD_PX);
        assert_eq!(prep.image.get_pixel(0, 0).0, [240, 242, 245]);

        let back = prep.map_point_to_orig(124.0, 104.0);
        assert!((back[0] - 100.0).abs() < 1e-5);
        assert!((back[1] - 80.0).abs() < 1e-5);
    }

    #[test]
    fn huge_narrow_banner_clamps_upscale_dimension() {
        let img = RgbImage::from_pixel(3500, 50, Rgb([255, 255, 255]));
        let prep = preprocess_rgb(&img).unwrap();
        assert!(prep.image.width() <= MAX_UPSCALED_DIMENSION + 2 * BORDER_PAD_PX);
        assert!(prep.scale > 1.0 && prep.scale < 2.0);
    }

    #[test]
    fn transparent_rgba_composites_cleanly_over_white() {
        let mut rgba = RgbaImage::from_pixel(16, 16, Rgba([0, 0, 0, 0]));
        rgba.put_pixel(4, 4, Rgba([0, 0, 0, 255]));
        let rgb = dynamic_to_rgb(&DynamicImage::ImageRgba8(rgba));
        assert_eq!(rgb.get_pixel(0, 0).0, [255, 255, 255]);
        assert_eq!(rgb.get_pixel(4, 4).0, [0, 0, 0]);
    }
}
