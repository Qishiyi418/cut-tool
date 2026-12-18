//! Local PP-OCRv5 ONNX inference engine (`det` + optional `cls` + `rec`) powered by `ort 2.0.0-rc.15`.
//!
//! Verified ONNX specifications (from live testing against PP-OCRv5 Mobile/Server):
//! - Input tensor name: `"x"` (`f32`, NCHW)
//! - Output tensor name: `"fetch_name_0"` (`f32`, ALREADY post-sigmoid / post-softmax `[0, 1]`)
//! - DET: `resize_long = 960`, multiples of 32, BGR, ImageNet mean/std
//! - CLS: `W = 160, H = 80` (`[N, 3, 80, 160]`), BGR, ImageNet mean/std -> `[N, 2]`, rotate 180° if `p[1] > 0.9`
//! - REC: `H = 48`, dynamic `W = max(320, max_w_in_batch)`, BGR, `(px/255 - 0.5) / 0.5` -> `[N, T, 18385]`
//! - CTC vocab (`18,385` classes): `[0] = <blank>`, `[1..=18383] = ppocrv5_dict.txt` lines, `[18384] = " "`

use std::borrow::Cow;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Instant;

use cuttool_common::ipc::{OcrLine, OcrResult};
use cuttool_common::models::{MODEL_ID_PPOCR_V5_MOBILE, MODEL_ID_PPOCR_V5_SERVER};
use cuttool_common::paths;
use image::imageops::{self, FilterType};
use image::RgbImage;
use ndarray::Array4;
use ort::environment::Environment;
use ort::ep;
use ort::session::builder::GraphOptimizationLevel;
use ort::session::{Session, SessionOutputs};
use ort::value::{DynValue, TensorRef};
use tracing::{debug, info, warn};

use crate::db_postprocess::{extract_boxes, DbPostProcessConfig};
use crate::error::OcrError;
use crate::postprocess::{clean_line_text, postprocess_ocr_text};
use crate::preprocess::{preprocess_bytes, PreprocessedImage};

/// ONNX input tensor name for all PP-OCRv5 det/cls/rec models.
const PPOCR_INPUT_NAME: &str = "x";

/// ONNX output tensor name for all PP-OCRv5 det/cls/rec models.
const PPOCR_OUTPUT_NAME: &str = "fetch_name_0";

/// Maximum long-side dimension for DET input.
const DET_RESIZE_LONG: u32 = 960;

/// Intra-op CPU threads for Mobile CPU inference (tuned for multi-core desktop/laptop CPUs).
const CPU_INTRA_THREADS: usize = 8;

/// CLS model fixed input dimensions (`[N, 3, 80, 160]` for PP-LCNet textline orientation).
const CLS_HEIGHT: u32 = 80;
const CLS_WIDTH: u32 = 160;
const CLS_BATCH_SIZE: usize = 16;
const CLS_ROTATE_THRESH: f32 = 0.9;

/// REC model fixed height, minimum padded width, maximum width guard, and batch size.
const REC_HEIGHT: u32 = 48;
const REC_MIN_WIDTH: u32 = 320;
const REC_MAX_WIDTH: u32 = 3200;
const REC_BATCH_SIZE: usize = 8;

/// ImageNet channel normalization constants (applied in BGR channel order per PaddleOCR).
const IMAGENET_MEAN: [f32; 3] = [0.485, 0.456, 0.406];
const IMAGENET_STD: [f32; 3] = [0.229, 0.224, 0.225];

/// Canonical PP-OCRv5 Mobile model filenames.
const DET_MOBILE_FILE: &str = "ch_PP-OCRv5_det_mobile.onnx";
const REC_MOBILE_FILE: &str = "ch_PP-OCRv5_rec_mobile.onnx";
const CLS_MOBILE_FILE: &str = "ch_PP-LCNet_x0_25_textline_ori_cls_mobile.onnx";

/// Canonical PP-OCRv5 Server model filenames.
const DET_SERVER_FILE: &str = "ch_PP-OCRv5_det_server.onnx";
const REC_SERVER_FILE: &str = "ch_PP-OCRv5_rec_server.onnx";
const CLS_SERVER_FILE: &str = "ch_PP-LCNet_x1_0_textline_ori_cls_server.onnx";

/// Shared PP-OCRv5 CTC dictionary filename.
const DICT_FILE: &str = "ppocrv5_dict.txt";

/// Process-wide ONNX Runtime [`Environment`] (`ort 2.0.0-rc.15` allows only one per process).
static ORT_ENV: OnceLock<Result<Environment, String>> = OnceLock::new();

fn get_or_init_ort_env() -> Result<Environment, OcrError> {
    let res = ORT_ENV.get_or_init(|| {
        ort::init()
            .with_name("cuttool-ocr")
            .with_telemetry(false)
            .build()
            .map_err(|e| e.to_string())
    });
    res.clone().map_err(OcrError::OnnxRuntime)
}

/// Active PP-OCRv5 model variant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PpOcrVariant {
    /// Fast CPU execution with PP-OCRv5 Mobile ONNX models (~21 MB, 0 MB VRAM).
    MobileCpu,
    /// High-accuracy DirectML GPU (with CPU fallback) using PP-OCRv5 Server ONNX models (~171 MB).
    ServerGpu,
}

impl PpOcrVariant {
    /// Canonical model ID matching [`cuttool_common::models`].
    #[inline]
    pub const fn model_id(self) -> &'static str {
        match self {
            Self::MobileCpu => MODEL_ID_PPOCR_V5_MOBILE,
            Self::ServerGpu => MODEL_ID_PPOCR_V5_SERVER,
        }
    }

    /// Engine label reported in [`OcrResult::engine`].
    #[inline]
    pub const fn engine_name(self) -> &'static str {
        self.model_id()
    }
}

/// Resolved on-disk artifact paths for a [`PpOcrVariant`].
#[derive(Debug, Clone)]
pub struct PpOcrModelPaths {
    pub det: PathBuf,
    pub rec: PathBuf,
    pub cls: Option<PathBuf>,
    pub dict: PathBuf,
}

impl PpOcrModelPaths {
    /// Resolves installed model files for `variant` from the standard CutTool local data directory.
    /// Returns `None` if any required artifact (`det`, `rec`, or `dict`) is missing.
    pub fn resolve(variant: PpOcrVariant) -> Option<Self> {
        let dir = paths::model_dir(variant.model_id());
        let (det_name, rec_name, cls_name) = match variant {
            PpOcrVariant::MobileCpu => (DET_MOBILE_FILE, REC_MOBILE_FILE, CLS_MOBILE_FILE),
            PpOcrVariant::ServerGpu => (DET_SERVER_FILE, REC_SERVER_FILE, CLS_SERVER_FILE),
        };

        let det = dir.join(det_name);
        let rec = dir.join(rec_name);
        if !det.is_file() || !rec.is_file() {
            return None;
        }

        let dict_primary = dir.join(DICT_FILE);
        let dict = if dict_primary.is_file() {
            dict_primary
        } else {
            // Allow Server pack to reuse the shared dictionary from the Mobile directory if present.
            let shared = paths::model_dir(MODEL_ID_PPOCR_V5_MOBILE).join(DICT_FILE);
            if shared.is_file() {
                shared
            } else {
                return None;
            }
        };

        let cls_candidate = dir.join(cls_name);
        let cls = if cls_candidate.is_file() {
            Some(cls_candidate)
        } else {
            None
        };

        Some(Self {
            det,
            rec,
            cls,
            dict,
        })
    }
}

/// Returns `true` if all required ONNX files and dictionary for `variant` are present on disk.
pub fn is_variant_installed(variant: PpOcrVariant) -> bool {
    PpOcrModelPaths::resolve(variant).is_some()
}

/// Cached PP-OCRv5 ONNX sessions (`det`, optional `cls`, `rec`) and CTC vocabulary.
pub struct PpOcrEngine {
    variant: PpOcrVariant,
    det_session: Session,
    cls_session: Option<Session>,
    rec_session: Session,
    vocab: Vec<String>,
    db_config: DbPostProcessConfig,
}

impl PpOcrEngine {
    /// Loads PP-OCRv5 ONNX sessions and CTC dictionary for `variant`.
    pub fn load(variant: PpOcrVariant) -> Result<Self, OcrError> {
        let paths = PpOcrModelPaths::resolve(variant).ok_or_else(|| {
            OcrError::ModelNotInstalled(format!(
                "PP-OCRv5 model pack '{}' is not installed under {}",
                variant.model_id(),
                paths::model_dir(variant.model_id()).display()
            ))
        })?;
        Self::load_from_paths(variant, &paths)
    }

    /// Loads PP-OCRv5 ONNX sessions from explicit file paths.
    pub fn load_from_paths(
        variant: PpOcrVariant,
        paths: &PpOcrModelPaths,
    ) -> Result<Self, OcrError> {
        let env = get_or_init_ort_env()?;
        let vocab = load_ctc_vocab(&paths.dict)?;

        info!(
            variant = variant.model_id(),
            det = %paths.det.display(),
            rec = %paths.rec.display(),
            vocab_len = vocab.len(),
            "loading PP-OCRv5 ONNX sessions"
        );

        let det_session = create_session(&env, &paths.det, variant)?;
        let rec_session = create_session(&env, &paths.rec, variant)?;
        let cls_session = match &paths.cls {
            Some(cls_path) => match create_session(&env, cls_path, variant) {
                Ok(session) => Some(session),
                Err(err) => {
                    warn!(
                        error = %err,
                        path = %cls_path.display(),
                        "failed to load optional textline orientation cls model; continuing without cls"
                    );
                    None
                }
            },
            None => {
                debug!("optional cls model not present; skipping orientation classification");
                None
            }
        };

        Ok(Self {
            variant,
            det_session,
            cls_session,
            rec_session,
            vocab,
            db_config: DbPostProcessConfig::default(),
        })
    }

    /// Returns the loaded variant.
    #[inline]
    pub fn variant(&self) -> PpOcrVariant {
        self.variant
    }

    /// Returns the canonical model pack ID (e.g. `"ppocr-v5-mobile"` or `"ppocr-v5-server"`).
    #[inline]
    pub fn model_id(&self) -> &'static str {
        self.variant.model_id()
    }

    /// Runs full end-to-end PP-OCRv5 inference (`preprocess -> det -> cls -> rec -> postprocess`)
    /// on raw PNG/JPEG/BMP bytes.
    pub fn recognize_bytes(&mut self, image_bytes: &[u8]) -> Result<OcrResult, OcrError> {
        let start = Instant::now();
        let prep = preprocess_bytes(image_bytes)?;
        let mut boxes = self.run_det(&prep)?;

        // Fallback for tiny single-line icon/badge snips where DBNet can occasionally emit 0 boxes:
        // try recognizing the unpadded content region directly and keep only confident hits.
        let mut used_whole_fallback = false;
        if boxes.is_empty() && prep.orig_width <= 640 && prep.orig_height <= 128 {
            let x0 = prep.pad;
            let y0 = prep.pad;
            let x1 =
                (prep.pad + prep.orig_width as f32 * prep.scale).min(prep.image.width() as f32);
            let y1 =
                (prep.pad + prep.orig_height as f32 * prep.scale).min(prep.image.height() as f32);
            if x1 - x0 >= 4.0 && y1 - y0 >= 4.0 {
                boxes.push(crate::db_postprocess::DetectedBox {
                    polygon: [[x0, y0], [x1, y0], [x1, y1], [x0, y1]],
                    score: 1.0,
                });
                used_whole_fallback = true;
            }
        }

        if boxes.is_empty() {
            return Ok(OcrResult {
                text: String::new(),
                lines: Vec::new(),
                engine: self.variant.engine_name().to_string(),
                latency_ms: start.elapsed().as_millis() as u64,
                detected_lang: None,
            });
        }

        let mut crops: Vec<RgbImage> = boxes
            .iter()
            .map(|b| crop_text_region(&prep.image, b.polygon))
            .collect();

        if self.cls_session.is_some() {
            self.run_cls_in_place(&mut crops)?;
        }

        let decoded = self.run_rec_batched(&crops)?;

        let min_conf = if used_whole_fallback { 0.55 } else { 0.05 };
        let mut ocr_lines = Vec::with_capacity(decoded.len());
        for (det_box, (raw_text, confidence)) in boxes.into_iter().zip(decoded.into_iter()) {
            let cleaned = clean_line_text(&raw_text);
            if cleaned.trim().is_empty() || confidence < min_conf {
                continue;
            }
            let (polygon, bbox) = prep.map_polygon_to_orig(det_box.polygon);
            ocr_lines.push(OcrLine {
                text: cleaned,
                bbox,
                polygon,
                confidence,
            });
        }

        let (text, detected_lang) = postprocess_ocr_text(&ocr_lines);
        let latency_ms = start.elapsed().as_millis() as u64;

        Ok(OcrResult {
            text,
            lines: ocr_lines,
            engine: self.variant.engine_name().to_string(),
            latency_ms,
            detected_lang: Some(detected_lang),
        })
    }

    /// Runs PP-OCRv5 DBNet detection and returns unclipped boxes in preprocessed coordinates.
    fn run_det(
        &mut self,
        prep: &PreprocessedImage,
    ) -> Result<Vec<crate::db_postprocess::DetectedBox>, OcrError> {
        let (prep_w, prep_h) = prep.image.dimensions();
        let max_side = prep_w.max(prep_h) as f32;
        let ratio = if max_side > DET_RESIZE_LONG as f32 {
            DET_RESIZE_LONG as f32 / max_side
        } else {
            1.0_f32
        };

        let valid_w = ((prep_w as f32 * ratio).round() as u32).max(1);
        let valid_h = ((prep_h as f32 * ratio).round() as u32).max(1);
        let det_w = valid_w.div_ceil(32).max(1) * 32;
        let det_h = valid_h.div_ceil(32).max(1) * 32;

        let resized: Cow<'_, RgbImage> = if valid_w == prep_w && valid_h == prep_h {
            Cow::Borrowed(&prep.image)
        } else {
            Cow::Owned(imageops::resize(
                &prep.image,
                valid_w,
                valid_h,
                FilterType::Triangle,
            ))
        };

        // Pad right/bottom remainder to multiple-of-32 using the image's median edge color
        // to avoid introducing a sharp artificial step edge inside DBNet's receptive field.
        let pad_rgb = prep.image.get_pixel(0, 0).0;
        let pad_bgr_norm = [
            (pad_rgb[2] as f32 / 255.0 - IMAGENET_MEAN[0]) / IMAGENET_STD[0],
            (pad_rgb[1] as f32 / 255.0 - IMAGENET_MEAN[1]) / IMAGENET_STD[1],
            (pad_rgb[0] as f32 / 255.0 - IMAGENET_MEAN[2]) / IMAGENET_STD[2],
        ];

        let det_w_us = det_w as usize;
        let det_h_us = det_h as usize;
        let valid_w_us = valid_w as usize;
        let valid_h_us = valid_h as usize;
        let plane_len = det_h_us * det_w_us;
        let mut tensor_data = vec![0.0_f32; 3 * plane_len];

        // Fill each channel plane with normalized edge color first, then overwrite the valid ROI.
        for c in 0..3 {
            let plane = &mut tensor_data[c * plane_len..(c + 1) * plane_len];
            plane.fill(pad_bgr_norm[c]);
        }

        let (plane_b, rest) = tensor_data.split_at_mut(plane_len);
        let (plane_g, plane_r) = rest.split_at_mut(plane_len);
        let src_raw = resized.as_raw();
        let src_stride = valid_w_us * 3;

        for y in 0..valid_h_us {
            let src_row = &src_raw[y * src_stride..(y + 1) * src_stride];
            let dst_off = y * det_w_us;
            for x in 0..valid_w_us {
                let px_off = x * 3;
                let r = src_row[px_off] as f32 / 255.0;
                let g = src_row[px_off + 1] as f32 / 255.0;
                let b = src_row[px_off + 2] as f32 / 255.0;
                plane_b[dst_off + x] = (b - IMAGENET_MEAN[0]) / IMAGENET_STD[0];
                plane_g[dst_off + x] = (g - IMAGENET_MEAN[1]) / IMAGENET_STD[1];
                plane_r[dst_off + x] = (r - IMAGENET_MEAN[2]) / IMAGENET_STD[2];
            }
        }

        let input_arr = Array4::from_shape_vec((1, 3, det_h_us, det_w_us), tensor_data)
            .map_err(|e| OcrError::OnnxRuntime(format!("DET tensor shape error: {e}")))?;

        let input_tensor = TensorRef::from_array_view(&input_arr)?;
        let outputs = self
            .det_session
            .run(ort::inputs![PPOCR_INPUT_NAME => input_tensor])?;

        let output_val = primary_output(&outputs)?;
        let (shape, data) = output_val.try_extract_tensor::<f32>()?;
        if shape.len() != 4 {
            return Err(OcrError::OnnxRuntime(format!(
                "unexpected DET output rank: {:?}",
                &**shape
            )));
        }

        let out_h = shape[2].max(0) as usize;
        let out_w = shape[3].max(0) as usize;
        if out_h == 0 || out_w == 0 || data.len() < out_h * out_w {
            return Err(OcrError::OnnxRuntime(format!(
                "invalid DET output tensor shape: {:?}",
                &**shape
            )));
        }

        // Exact map from prob-map coordinates -> preprocessed image coordinates.
        let scale_x = (det_w as f32 / out_w as f32) * (prep_w as f32 / valid_w as f32);
        let scale_y = (det_h as f32 / out_h as f32) * (prep_h as f32 / valid_h as f32);

        Ok(extract_boxes(
            &data[..out_h * out_w],
            out_w,
            out_h,
            scale_x,
            scale_y,
            prep_w as f32,
            prep_h as f32,
            &self.db_config,
        ))
    }

    /// Runs optional PP-LCNet textline orientation classifier (`[N, 3, 80, 160]`) and
    /// rotates crops 180° in-place when `p_180deg > 0.9`.
    fn run_cls_in_place(&mut self, crops: &mut [RgbImage]) -> Result<(), OcrError> {
        let Some(cls_session) = self.cls_session.as_mut() else {
            return Ok(());
        };
        if crops.is_empty() {
            return Ok(());
        }

        let w = CLS_WIDTH as usize;
        let h = CLS_HEIGHT as usize;
        let plane_len = h * w;
        let sample_len = 3 * plane_len;

        for chunk in crops.chunks_mut(CLS_BATCH_SIZE) {
            let batch_n = chunk.len();
            let mut batch_data = vec![0.0_f32; batch_n * sample_len];

            for (i, crop) in chunk.iter().enumerate() {
                let resized = imageops::resize(crop, CLS_WIDTH, CLS_HEIGHT, FilterType::Triangle);
                let src_raw = resized.as_raw();
                let sample = &mut batch_data[i * sample_len..(i + 1) * sample_len];
                let (plane_b, rest) = sample.split_at_mut(plane_len);
                let (plane_g, plane_r) = rest.split_at_mut(plane_len);

                for idx in 0..plane_len {
                    let px = idx * 3;
                    let r = src_raw[px] as f32 / 255.0;
                    let g = src_raw[px + 1] as f32 / 255.0;
                    let b = src_raw[px + 2] as f32 / 255.0;
                    plane_b[idx] = (b - IMAGENET_MEAN[0]) / IMAGENET_STD[0];
                    plane_g[idx] = (g - IMAGENET_MEAN[1]) / IMAGENET_STD[1];
                    plane_r[idx] = (r - IMAGENET_MEAN[2]) / IMAGENET_STD[2];
                }
            }

            let arr = Array4::from_shape_vec((batch_n, 3, h, w), batch_data)
                .map_err(|e| OcrError::OnnxRuntime(format!("CLS tensor shape error: {e}")))?;
            let input_tensor = TensorRef::from_array_view(&arr)?;
            let outputs = cls_session.run(ort::inputs![PPOCR_INPUT_NAME => input_tensor])?;
            let output_val = primary_output(&outputs)?;
            let (shape, data) = output_val.try_extract_tensor::<f32>()?;
            if shape.len() != 2 || shape[1] < 2 {
                return Err(OcrError::OnnxRuntime(format!(
                    "unexpected CLS output shape: {:?}",
                    &**shape
                )));
            }
            let classes = shape[1] as usize;

            for (i, crop) in chunk.iter_mut().enumerate() {
                let p_180 = data[i * classes + 1];
                if p_180 > CLS_ROTATE_THRESH {
                    *crop = imageops::rotate180(crop);
                }
            }
        }

        Ok(())
    }

    /// Runs PP-OCRv5 recognition in width-sorted mini-batches (`batch_size = 8`, fixed `H = 48`).
    fn run_rec_batched(&mut self, crops: &[RgbImage]) -> Result<Vec<(String, f32)>, OcrError> {
        if crops.is_empty() {
            return Ok(Vec::new());
        }

        // Sort crop indices by aspect ratio so similar-width lines batch tightly with minimal padding.
        let mut order: Vec<(usize, u32)> = crops
            .iter()
            .enumerate()
            .map(|(i, crop)| {
                let cw = crop.width().max(1) as f32;
                let ch = crop.height().max(1) as f32;
                let rw = ((REC_HEIGHT as f32 * (cw / ch)).ceil() as u32).clamp(1, REC_MAX_WIDTH);
                (i, rw)
            })
            .collect();
        order.sort_unstable_by_key(|&(_, rw)| rw);

        let mut results: Vec<(String, f32)> = vec![(String::new(), 0.0); crops.len()];
        let h_us = REC_HEIGHT as usize;

        for batch in order.chunks(REC_BATCH_SIZE) {
            let batch_n = batch.len();
            let max_rw = batch.iter().map(|&(_, rw)| rw).max().unwrap_or(1);
            let batch_w = REC_MIN_WIDTH.max(max_rw);
            let w_us = batch_w as usize;
            let plane_len = h_us * w_us;
            let sample_len = 3 * plane_len;

            // Zero-initialized tensor provides exact `(127.5 / 255 - 0.5) / 0.5 == 0.0` right-padding.
            let mut batch_data = vec![0.0_f32; batch_n * sample_len];

            for (bi, &(orig_idx, rw)) in batch.iter().enumerate() {
                let crop = &crops[orig_idx];
                let resized = imageops::resize(crop, rw, REC_HEIGHT, FilterType::Triangle);
                let src_raw = resized.as_raw();
                let rw_us = rw as usize;
                let src_stride = rw_us * 3;

                let sample = &mut batch_data[bi * sample_len..(bi + 1) * sample_len];
                let (plane_b, rest) = sample.split_at_mut(plane_len);
                let (plane_g, plane_r) = rest.split_at_mut(plane_len);

                for y in 0..h_us {
                    let src_row = &src_raw[y * src_stride..(y + 1) * src_stride];
                    let dst_off = y * w_us;
                    for x in 0..rw_us {
                        let px = x * 3;
                        let r = src_row[px] as f32;
                        let g = src_row[px + 1] as f32;
                        let b = src_row[px + 2] as f32;
                        // `(px / 255.0 - 0.5) / 0.5` == `px / 127.5 - 1.0`
                        plane_b[dst_off + x] = b / 127.5 - 1.0;
                        plane_g[dst_off + x] = g / 127.5 - 1.0;
                        plane_r[dst_off + x] = r / 127.5 - 1.0;
                    }
                }
            }

            let arr = Array4::from_shape_vec((batch_n, 3, h_us, w_us), batch_data)
                .map_err(|e| OcrError::OnnxRuntime(format!("REC tensor shape error: {e}")))?;
            let input_tensor = TensorRef::from_array_view(&arr)?;
            let outputs = self
                .rec_session
                .run(ort::inputs![PPOCR_INPUT_NAME => input_tensor])?;
            let output_val = primary_output(&outputs)?;
            let (shape, data) = output_val.try_extract_tensor::<f32>()?;
            if shape.len() != 3 {
                return Err(OcrError::OnnxRuntime(format!(
                    "unexpected REC output shape: {:?}",
                    &**shape
                )));
            }

            let out_n = shape[0].max(0) as usize;
            let time_steps = shape[1].max(0) as usize;
            let num_classes = shape[2].max(0) as usize;
            if out_n < batch_n || time_steps == 0 || num_classes == 0 {
                return Err(OcrError::OnnxRuntime(format!(
                    "invalid REC output dimensions: {:?}",
                    &**shape
                )));
            }

            let stride = time_steps * num_classes;
            for (bi, &(orig_idx, _)) in batch.iter().enumerate() {
                let sample_probs = &data[bi * stride..(bi + 1) * stride];
                results[orig_idx] =
                    ctc_greedy_decode(sample_probs, time_steps, num_classes, &self.vocab);
            }
        }

        Ok(results)
    }
}

/// Builds an ONNX Runtime [`Session`] configured for the target [`PpOcrVariant`].
fn create_session(
    env: &Environment,
    model_path: &Path,
    variant: PpOcrVariant,
) -> ort::Result<Session> {
    let mut builder =
        Session::builder(env)?.with_optimization_level(GraphOptimizationLevel::Level3)?;

    builder = match variant {
        PpOcrVariant::MobileCpu => builder
            .with_intra_threads(CPU_INTRA_THREADS)?
            .with_inter_threads(1)?
            .with_execution_providers([ep::CPU::default().build()])?,
        PpOcrVariant::ServerGpu => builder
            .with_memory_pattern(false)?
            .with_parallel_execution(false)?
            .with_execution_providers([
                ep::DirectML::default().build(),
                ep::CPU::default().build(),
            ])?,
    };

    builder.commit_from_file(model_path)
}

/// Extracts `"fetch_name_0"` (falling back to output `#0` if renamed in a custom export).
fn primary_output<'a>(outputs: &'a SessionOutputs<'_>) -> Result<&'a DynValue, OcrError> {
    if let Some(val) = outputs.get(PPOCR_OUTPUT_NAME) {
        return Ok(val);
    }
    if outputs.len() > 0 {
        return Ok(&outputs[0]);
    }
    Err(OcrError::OnnxRuntime(
        "ONNX session returned zero outputs".into(),
    ))
}

/// Loads `ppocrv5_dict.txt` from disk and builds the exact `18,385`-entry CTC vocabulary.
pub fn load_ctc_vocab(dict_path: &Path) -> Result<Vec<String>, OcrError> {
    let raw = fs::read_to_string(dict_path)?;
    let vocab = parse_ctc_vocab(&raw);
    if vocab.len() < 3 {
        return Err(OcrError::OnnxRuntime(format!(
            "dictionary at {} appears empty or invalid ({} entries)",
            dict_path.display(),
            vocab.len()
        )));
    }
    Ok(vocab)
}

/// Parses `ppocrv5_dict.txt` content into the exact PP-OCRv5 CTC vocabulary layout:
/// - `index 0` = `<blank>` (empty marker skipped during CTC decode)
/// - `index 1..=N` = raw lines from dict file (preserving `\u{3000}` and symbols without trimming!)
/// - `index N+1` = `" "` (ASCII space, e.g. index `18384` for the `18,383`-line `ppocrv5_dict.txt`)
pub fn parse_ctc_vocab(dict_contents: &str) -> Vec<String> {
    let text = dict_contents
        .strip_prefix('\u{feff}')
        .unwrap_or(dict_contents);
    let mut lines: Vec<&str> = text
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .collect();

    // Drop the single trailing empty slice produced by a terminating newline at EOF.
    if matches!(lines.last(), Some(&"")) {
        lines.pop();
    }

    let mut vocab = Vec::with_capacity(lines.len() + 2);
    // Index 0: CTC blank token
    vocab.push(String::new());
    // Indices 1..=N: dictionary characters intact (line 0 of ppocrv5_dict.txt is `\u{3000}`!)
    for line in lines {
        vocab.push(line.to_string());
    }
    // Index N+1 (18384 for PP-OCRv5): ASCII space token
    vocab.push(" ".to_string());
    vocab
}

/// Greedy CTC decoder over a flattened `[time_steps, num_classes]` post-softmax probability slice.
///
/// - Takes `argmax` per timestep `t`
/// - Collapses consecutive identical class indices
/// - Drops CTC blank (`index == 0`)
/// - Averages the max probability of all kept (emitted) tokens
pub fn ctc_greedy_decode(
    probs: &[f32],
    time_steps: usize,
    num_classes: usize,
    vocab: &[String],
) -> (String, f32) {
    if time_steps == 0 || num_classes == 0 || probs.len() < time_steps * num_classes {
        return (String::new(), 0.0);
    }

    let mut text = String::with_capacity(time_steps / 2);
    let mut conf_sum = 0.0_f64;
    let mut kept_count = 0usize;
    let mut prev_idx: Option<usize> = None;

    for t in 0..time_steps {
        let row = &probs[t * num_classes..(t + 1) * num_classes];
        let mut best_idx = 0usize;
        let mut best_prob = f32::NEG_INFINITY;

        for (c, &p) in row.iter().enumerate() {
            if p > best_prob {
                best_prob = p;
                best_idx = c;
            }
        }

        if best_idx != 0 && prev_idx != Some(best_idx) {
            if let Some(token) = vocab.get(best_idx) {
                text.push_str(token);
                conf_sum += best_prob.clamp(0.0, 1.0) as f64;
                kept_count += 1;
            }
        }
        prev_idx = Some(best_idx);
    }

    let confidence = if kept_count > 0 {
        (conf_sum / kept_count as f64) as f32
    } else {
        0.0
    };

    (text, confidence)
}

/// Crops a text region defined by a 4-corner clockwise quad `[TL, TR, BR, BL]` from `img`.
///
/// Uses a fast axis-aligned crop for horizontal boxes, bilinear quad resampling for rotated
/// quads (exact affine warp on any OBB without singular-matrix edge cases), and rotates
/// vertical text lines (`height / width >= 1.5`) 90° counterclockwise for REC.
pub(crate) fn crop_text_region(img: &RgbImage, poly: [[f32; 2]; 4]) -> RgbImage {
    let [tl, tr, br, bl] = poly;
    let w_top = dist_pt(tl, tr);
    let w_bot = dist_pt(bl, br);
    let h_left = dist_pt(tl, bl);
    let h_right = dist_pt(tr, br);

    let crop_w = (w_top.max(w_bot).round() as u32).max(1);
    let crop_h = (h_left.max(h_right).round() as u32).max(1);

    let is_axis_aligned = (tl[1] - tr[1]).abs() < 1.5
        && (bl[1] - br[1]).abs() < 1.5
        && (tl[0] - bl[0]).abs() < 1.5
        && (tr[0] - br[0]).abs() < 1.5;

    let mut cropped = if is_axis_aligned {
        let img_w = img.width();
        let img_h = img.height();
        let x0 = (tl[0].min(bl[0]).floor() as i64).clamp(0, (img_w - 1) as i64) as u32;
        let y0 = (tl[1].min(tr[1]).floor() as i64).clamp(0, (img_h - 1) as i64) as u32;
        let x1 = (tr[0].max(br[0]).ceil() as i64).clamp((x0 + 1) as i64, img_w as i64) as u32;
        let y1 = (bl[1].max(br[1]).ceil() as i64).clamp((y0 + 1) as i64, img_h as i64) as u32;
        imageops::crop_imm(img, x0, y0, x1 - x0, y1 - y0).to_image()
    } else {
        warp_quad_bilinear(img, poly, crop_w, crop_h)
    };

    // Vertical text strip: rotate 90° CCW so characters read left-to-right for REC.
    if cropped.height() as f32 >= cropped.width() as f32 * 1.5 {
        cropped = imageops::rotate270(&cropped);
    }

    cropped
}

/// Bilinearly resamples a 4-corner quad `[tl, tr, br, bl]` into an upright `dst_w x dst_h` RGB image.
fn warp_quad_bilinear(src: &RgbImage, poly: [[f32; 2]; 4], dst_w: u32, dst_h: u32) -> RgbImage {
    let [tl, tr, br, bl] = poly;
    let (src_w, src_h) = src.dimensions();
    let max_x = (src_w.saturating_sub(1)) as f32;
    let max_y = (src_h.saturating_sub(1)) as f32;
    let src_raw = src.as_raw();
    let src_stride = (src_w as usize) * 3;

    let mut dst = RgbImage::new(dst_w, dst_h);
    let dst_raw = dst.as_mut();
    let dst_stride = (dst_w as usize) * 3;

    let inv_w = if dst_w > 1 {
        1.0 / (dst_w - 1) as f32
    } else {
        0.0
    };
    let inv_h = if dst_h > 1 {
        1.0 / (dst_h - 1) as f32
    } else {
        0.0
    };

    for dy in 0..dst_h {
        let v = dy as f32 * inv_h;
        let one_m_v = 1.0 - v;
        let dst_row_off = (dy as usize) * dst_stride;

        for dx in 0..dst_w {
            let u = dx as f32 * inv_w;
            let one_m_u = 1.0 - u;

            let w00 = one_m_u * one_m_v;
            let w10 = u * one_m_v;
            let w11 = u * v;
            let w01 = one_m_u * v;

            let sx = (w00 * tl[0] + w10 * tr[0] + w11 * br[0] + w01 * bl[0]).clamp(0.0, max_x);
            let sy = (w00 * tl[1] + w10 * tr[1] + w11 * br[1] + w01 * bl[1]).clamp(0.0, max_y);

            let x0 = sx.floor() as usize;
            let y0 = sy.floor() as usize;
            let x1 = (x0 + 1).min(src_w as usize - 1);
            let y1 = (y0 + 1).min(src_h as usize - 1);
            let fx = sx - x0 as f32;
            let fy = sy - y0 as f32;

            let p00 = y0 * src_stride + x0 * 3;
            let p10 = y0 * src_stride + x1 * 3;
            let p01 = y1 * src_stride + x0 * 3;
            let p11 = y1 * src_stride + x1 * 3;

            let out_off = dst_row_off + (dx as usize) * 3;
            for c in 0..3 {
                let top = src_raw[p00 + c] as f32 * (1.0 - fx) + src_raw[p10 + c] as f32 * fx;
                let bot = src_raw[p01 + c] as f32 * (1.0 - fx) + src_raw[p11 + c] as f32 * fx;
                let val = top * (1.0 - fy) + bot * fy;
                dst_raw[out_off + c] = val.round().clamp(0.0, 255.0) as u8;
            }
        }
    }

    dst
}

#[inline]
fn dist_pt(a: [f32; 2], b: [f32; 2]) -> f32 {
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    (dx * dx + dy * dy).sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgb;

    #[test]
    fn parse_ctc_vocab_preserves_fullwidth_space_and_places_blank_and_space_exact() {
        // Simulate PP-OCRv5 dict: 18,383 lines starting with `\u{3000}` and ending with `\r\n`
        let mut dict = String::from("\u{feff}\u{3000}\r\n一\r\n乙\r\n");
        for i in 3..18_383 {
            dict.push_str(&format!("c{i}\n"));
        }
        let vocab = parse_ctc_vocab(&dict);
        assert_eq!(vocab.len(), 18_385);
        assert_eq!(vocab[0], ""); // CTC <blank>
        assert_eq!(vocab[1], "\u{3000}"); // Line 0 preserved without trimming!
        assert_eq!(vocab[2], "一");
        assert_eq!(vocab[3], "乙");
        assert_eq!(vocab[18_384], " "); // Appended ASCII space!
    }

    #[test]
    fn ctc_greedy_decode_collapses_duplicates_drops_blanks_and_decodes_space_18384() {
        // Construct a full 18,385-class vocab where:
        // 0 = <blank>, 1 = "H", 2 = "e", 3 = "l", 4 = "o", 5 = "!", 18384 = " "
        let mut vocab = vec![String::new(); 18_385];
        vocab[1] = "H".to_string();
        vocab[2] = "e".to_string();
        vocab[3] = "l".to_string();
        vocab[4] = "o".to_string();
        vocab[5] = "!".to_string();
        vocab[18_384] = " ".to_string();

        // Sequence of argmax classes across 12 timesteps:
        // [0(blank), 1(H), 1(H dup), 2(e), 3(l), 0(blank), 3(l), 4(o), 18384(" "), 18384(" " dup), 5(!), 0]
        // Expected decoded string: "Hello !"
        let classes_seq: &[(usize, f32)] = &[
            (0, 0.99),
            (1, 0.90),
            (1, 0.80), // duplicate -> collapsed
            (2, 0.95),
            (3, 0.92),
            (0, 0.99), // blank allows repeated 'l' next
            (3, 0.94),
            (4, 0.96),
            (18_384, 0.88), // ASCII space at index 18384
            (18_384, 0.85), // duplicate space -> collapsed
            (5, 0.97),
            (0, 0.99),
        ];

        let num_classes = 18_385usize;
        let time_steps = classes_seq.len();
        let mut probs = vec![0.0_f32; time_steps * num_classes];
        for (t, &(cls, prob)) in classes_seq.iter().enumerate() {
            probs[t * num_classes + cls] = prob;
        }

        let (text, conf) = ctc_greedy_decode(&probs, time_steps, num_classes, &vocab);
        assert_eq!(text, "Hello !");

        let expected_conf = (0.90 + 0.95 + 0.92 + 0.94 + 0.96 + 0.88 + 0.97) / 7.0;
        assert!(
            (conf - expected_conf).abs() < 1e-4,
            "expected conf ~{expected_conf}, got {conf}"
        );
    }

    #[test]
    fn crop_text_region_handles_axis_and_rotated_quads() {
        let mut img = RgbImage::from_pixel(100, 60, Rgb([10, 20, 30]));
        for y in 20..36 {
            for x in 15..85 {
                img.put_pixel(x, y, Rgb([200, 210, 220]));
            }
        }

        // Axis-aligned crop
        let axis_crop = crop_text_region(
            &img,
            [[15.0, 20.0], [85.0, 20.0], [85.0, 36.0], [15.0, 36.0]],
        );
        assert_eq!(axis_crop.width(), 70);
        assert_eq!(axis_crop.height(), 16);
        assert_eq!(axis_crop.get_pixel(35, 8).0, [200, 210, 220]);

        // Slightly tilted quad -> uses bilinear warp without panicking
        let tilted_crop = crop_text_region(
            &img,
            [[16.0, 21.0], [84.0, 23.0], [83.0, 35.0], [15.0, 33.0]],
        );
        assert!(tilted_crop.width() >= 65 && tilted_crop.height() >= 10);
        assert_eq!(
            tilted_crop
                .get_pixel(tilted_crop.width() / 2, tilted_crop.height() / 2)
                .0,
            [200, 210, 220]
        );
    }
}
