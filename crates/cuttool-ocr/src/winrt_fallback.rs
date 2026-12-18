//! Zero-download in-process Windows WinRT (`Windows.Media.Ocr`) fallback OCR engine.
//!
//! Invokes `OcrEngine` directly in-process via `windows 0.61` with zero PowerShell or
//! external subprocesses, feeding preprocessed pixels through `DataWriter -> IBuffer -> SoftwareBitmap`
//! and extracting exact per-line bounding boxes from `OcrLine::Words()`.

use std::borrow::Cow;
use std::time::Instant;

use cuttool_common::ipc::{OcrLine, OcrResult};
use image::imageops::{self, FilterType};
use image::RgbImage;
use tracing::{debug, warn};
use windows::Globalization::Language;
use windows::Graphics::Imaging::{BitmapAlphaMode, BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::OcrEngine;
use windows::Storage::Streams::DataWriter;
use windows_core::HSTRING;

use crate::error::OcrError;
use crate::postprocess::{clean_line_text, postprocess_ocr_text};
use crate::preprocess::preprocess_bytes;

/// Engine identifier reported in [`OcrResult::engine`] for WinRT fallback results.
pub const WINRT_ENGINE_NAME: &str = "winrt-ocr";

/// Default confidence reported for WinRT lines (WinRT OCR does not expose per-word scores).
const WINRT_DEFAULT_CONFIDENCE: f32 = 0.85;

/// Recognizes text from raw PNG/JPEG/BMP bytes using in-process Windows WinRT OCR.
pub fn recognize_bytes_winrt(image_bytes: &[u8], lang_hint: &str) -> Result<OcrResult, OcrError> {
    let start = Instant::now();
    let prep = preprocess_bytes(image_bytes)?;
    let engine = create_ocr_engine(lang_hint)?;

    let max_dim = OcrEngine::MaxImageDimension().unwrap_or(2600).max(256);
    let (prep_w, prep_h) = prep.image.dimensions();
    let (winrt_img, winrt_scale): (Cow<'_, RgbImage>, f32) = if prep_w > max_dim || prep_h > max_dim
    {
        let ratio = max_dim as f32 / prep_w.max(prep_h) as f32;
        let new_w = ((prep_w as f32 * ratio).floor() as u32).clamp(1, max_dim);
        let new_h = ((prep_h as f32 * ratio).floor() as u32).clamp(1, max_dim);
        let resized = imageops::resize(&prep.image, new_w, new_h, FilterType::Triangle);
        let actual_scale = new_w as f32 / prep_w as f32;
        (Cow::Owned(resized), actual_scale)
    } else {
        (Cow::Borrowed(&prep.image), 1.0_f32)
    };

    let (w, h) = winrt_img.dimensions();
    let bgra = rgb_to_bgra_premultiplied(&winrt_img);

    let writer = DataWriter::new()?;
    writer.WriteBytes(&bgra)?;
    let buffer = writer.DetachBuffer()?;
    let _ = writer.Close();

    let bitmap = SoftwareBitmap::CreateCopyWithAlphaFromBuffer(
        &buffer,
        BitmapPixelFormat::Bgra8,
        w as i32,
        h as i32,
        BitmapAlphaMode::Premultiplied,
    )?;

    let winrt_result = engine.RecognizeAsync(&bitmap)?.get();
    let _ = bitmap.Close();
    let winrt_result = winrt_result?;

    let lines_view = winrt_result.Lines()?;
    let line_count = lines_view.Size()?;
    let mut ocr_lines = Vec::with_capacity(line_count as usize);

    let inv_winrt_scale = if winrt_scale > 0.0 {
        1.0 / winrt_scale
    } else {
        1.0
    };

    for i in 0..line_count {
        let winrt_line = lines_view.GetAt(i)?;
        let raw_text = winrt_line.Text()?.to_string();
        let cleaned = clean_line_text(&raw_text);
        if cleaned.trim().is_empty() {
            continue;
        }

        let words_view = winrt_line.Words()?;
        let word_count = words_view.Size()?;

        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;

        for j in 0..word_count {
            let word = words_view.GetAt(j)?;
            let rect = word.BoundingRect()?;
            min_x = min_x.min(rect.X);
            min_y = min_y.min(rect.Y);
            max_x = max_x.max(rect.X + rect.Width);
            max_y = max_y.max(rect.Y + rect.Height);
        }

        let (polygon, bbox) =
            if min_x.is_finite() && min_y.is_finite() && max_x.is_finite() && max_y.is_finite() {
                let prep_poly = [
                    [min_x * inv_winrt_scale, min_y * inv_winrt_scale],
                    [max_x * inv_winrt_scale, min_y * inv_winrt_scale],
                    [max_x * inv_winrt_scale, max_y * inv_winrt_scale],
                    [min_x * inv_winrt_scale, max_y * inv_winrt_scale],
                ];
                prep.map_polygon_to_orig(prep_poly)
            } else {
                ([[0.0; 2]; 4], [0.0; 4])
            };

        ocr_lines.push(OcrLine {
            text: cleaned,
            bbox,
            polygon,
            confidence: WINRT_DEFAULT_CONFIDENCE,
        });
    }

    let (text, detected_lang) = postprocess_ocr_text(&ocr_lines);
    let latency_ms = start.elapsed().as_millis() as u64;

    Ok(OcrResult {
        text,
        lines: ocr_lines,
        engine: WINRT_ENGINE_NAME.to_string(),
        latency_ms,
        detected_lang: Some(detected_lang),
    })
}

/// Creates the best matching WinRT [`OcrEngine`] for `lang_hint`, falling back to
/// user profile languages and then any installed Windows OCR language pack.
fn create_ocr_engine(lang_hint: &str) -> Result<OcrEngine, OcrError> {
    let hint = lang_hint.trim();
    if !hint.is_empty() && !hint.eq_ignore_ascii_case("auto") {
        // 1. Try matching an installed recognizer language by exact tag or primary language prefix.
        if let Ok(available) = OcrEngine::AvailableRecognizerLanguages() {
            if let Ok(count) = available.Size() {
                let mut prefix_match: Option<Language> = None;
                let normalized_hint = normalize_lang_hint(hint);
                let hint_prefix = normalized_hint
                    .split(['-', '_'])
                    .next()
                    .unwrap_or(&normalized_hint);

                for i in 0..count {
                    if let Ok(lang) = available.GetAt(i) {
                        if let Ok(tag_h) = lang.LanguageTag() {
                            let tag = tag_h.to_string();
                            if tag.eq_ignore_ascii_case(&normalized_hint)
                                || tag.eq_ignore_ascii_case(hint)
                            {
                                if let Ok(engine) = OcrEngine::TryCreateFromLanguage(&lang) {
                                    debug!(lang = %tag, "created WinRT OcrEngine (exact match)");
                                    return Ok(engine);
                                }
                            } else if prefix_match.is_none()
                                && tag
                                    .split(['-', '_'])
                                    .next()
                                    .is_some_and(|p| p.eq_ignore_ascii_case(hint_prefix))
                            {
                                prefix_match = Some(lang);
                            }
                        }
                    }
                }

                if let Some(lang) = prefix_match {
                    if let Ok(engine) = OcrEngine::TryCreateFromLanguage(&lang) {
                        debug!(hint = %hint, "created WinRT OcrEngine (prefix match)");
                        return Ok(engine);
                    }
                }
            }
        }

        // 2. Try creating the BCP-47 language tag directly if Windows supports it.
        let normalized = normalize_lang_hint(hint);
        if let Ok(lang) = Language::CreateLanguage(&HSTRING::from(normalized.as_str())) {
            if OcrEngine::IsLanguageSupported(&lang).unwrap_or(false) {
                if let Ok(engine) = OcrEngine::TryCreateFromLanguage(&lang) {
                    debug!(lang = %normalized, "created WinRT OcrEngine from direct language tag");
                    return Ok(engine);
                }
            }
        }
    }

    // 3. Default to user profile languages.
    if let Ok(engine) = OcrEngine::TryCreateFromUserProfileLanguages() {
        return Ok(engine);
    }

    // 4. Last resort: pick the first installed OCR recognizer language pack.
    if let Ok(available) = OcrEngine::AvailableRecognizerLanguages() {
        if let Ok(count) = available.Size() {
            for i in 0..count {
                if let Ok(lang) = available.GetAt(i) {
                    if let Ok(engine) = OcrEngine::TryCreateFromLanguage(&lang) {
                        warn!("user profile OCR engine unavailable; fell back to first installed WinRT language pack");
                        return Ok(engine);
                    }
                }
            }
        }
    }

    Err(OcrError::WinRt(
        "no supported Windows OCR language pack is installed on this system".into(),
    ))
}

/// Maps short CutTool language hints (`"zh"`, `"zh-CN"`, `"en"`, `"ja"`, `"ko"`) to standard BCP-47 tags.
pub(crate) fn normalize_lang_hint(hint: &str) -> String {
    let trimmed = hint.trim();
    match trimmed.to_ascii_lowercase().as_str() {
        "zh" | "zh-cn" | "zh-hans" | "zh-hans-cn" => "zh-Hans-CN".to_string(),
        "zh-tw" | "zh-hk" | "zh-hant" | "zh-hant-tw" => "zh-Hant-TW".to_string(),
        "en" | "en-us" => "en-US".to_string(),
        "ja" | "jp" | "ja-jp" => "ja".to_string(),
        "ko" | "kr" | "ko-kr" => "ko".to_string(),
        _ => trimmed.replace('_', "-"),
    }
}

/// Converts an opaque [`RgbImage`] into a premultiplied `BGRA8` byte buffer (`alpha = 255`).
fn rgb_to_bgra_premultiplied(img: &RgbImage) -> Vec<u8> {
    let raw = img.as_raw();
    let mut bgra = Vec::with_capacity((raw.len() / 3) * 4);
    for px in raw.chunks_exact(3) {
        bgra.push(px[2]); // B
        bgra.push(px[1]); // G
        bgra.push(px[0]); // R
        bgra.push(255); // A
    }
    bgra
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgb;

    #[test]
    fn normalizes_common_language_hints() {
        assert_eq!(normalize_lang_hint("zh"), "zh-Hans-CN");
        assert_eq!(normalize_lang_hint("zh-CN"), "zh-Hans-CN");
        assert_eq!(normalize_lang_hint("zh-TW"), "zh-Hant-TW");
        assert_eq!(normalize_lang_hint("en"), "en-US");
        assert_eq!(normalize_lang_hint("ja"), "ja");
        assert_eq!(normalize_lang_hint("ko"), "ko");
        assert_eq!(normalize_lang_hint("de_DE"), "de-DE");
    }

    #[test]
    fn converts_rgb_to_bgra_with_full_alpha() {
        let mut img = RgbImage::new(2, 1);
        img.put_pixel(0, 0, Rgb([10, 20, 30]));
        img.put_pixel(1, 0, Rgb([200, 150, 100]));
        let bgra = rgb_to_bgra_premultiplied(&img);
        assert_eq!(bgra, vec![30, 20, 10, 255, 100, 150, 200, 255]);
    }
}
