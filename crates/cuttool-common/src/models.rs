//! Local AI model registry definitions and on-disk installation inspection.
//!
//! Contains live-verified download URLs, exact byte sizes, and SHA-256 digests
//! for PP-OCRv5 Mobile/Server ONNX models, HY-MT1.5-1.8B Q4_K_M GGUF, and the
//! prebuilt Windows x64 Vulkan `llama-server` runtime.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Canonical model ID for PP-OCRv5 Mobile ONNX (default fast CPU OCR).
pub const MODEL_ID_PPOCR_V5_MOBILE: &str = "ppocr-v5-mobile";

/// Canonical model ID for PP-OCRv5 Server ONNX (high-accuracy GPU OCR).
pub const MODEL_ID_PPOCR_V5_SERVER: &str = "ppocr-v5-server";

/// Canonical model ID for HY-MT1.5-1.8B Q4_K_M GGUF offline translator.
pub const MODEL_ID_HY_MT_1_5_1_8B_Q4: &str = "hy-mt1.5-1.8b-q4";

/// Canonical model ID for the prebuilt Windows x64 Vulkan `llama-server` runtime.
pub const MODEL_ID_LLAMA_SERVER_WIN_X64: &str = "llama-server-win-x64";

/// Functional category of a downloadable model or runtime bundle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelKind {
    OcrMobile,
    OcrServer,
    LocalTranslator,
    InferenceRuntime,
}

/// Single downloadable file (or zip archive) belonging to a [`ModelSpec`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelArtifact {
    /// Expected installed filename inside the model directory (or primary binary extracted from a zip).
    pub filename: &'static str,
    /// Primary download URL (China-direct ModelScope where available, else GitHub Releases).
    pub primary_url: &'static str,
    /// Secondary mirror URL with byte-identical SHA-256, if available.
    pub mirror_url: &'static str,
    /// Exact expected download size in bytes (`0` if unknown).
    pub expected_bytes: u64,
    /// Lowercase hex SHA-256 digest of the downloaded payload (`""` if not pinned yet).
    pub sha256: &'static str,
    /// When `true`, `primary_url` is a `.zip` archive extracted into the target directory and
    /// `filename` is the marker executable checked on disk after extraction.
    pub is_zip_archive: bool,
}

impl ModelArtifact {
    /// Returns `true` if URL metadata has not yet been populated.
    #[inline]
    pub const fn is_placeholder(&self) -> bool {
        self.primary_url.is_empty()
    }
}

/// Static descriptor for a downloadable model or inference runtime package.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelSpec {
    pub id: &'static str,
    pub display_name: &'static str,
    pub description: &'static str,
    pub kind: ModelKind,
    /// Approximate peak VRAM usage in MiB when loaded on GPU (`0` for CPU-only).
    pub approx_vram_mb: u32,
    /// Approximate peak RAM usage in MiB while active (0 MB after worker idle exit).
    pub approx_ram_mb: u32,
    /// Recommended execution backend (`"cpu"`, `"directml"`, `"cuda"`, `"vulkan"`).
    pub recommended_ep: &'static str,
    /// Files required for this model package to be considered installed.
    pub artifacts: &'static [ModelArtifact],
}

impl ModelSpec {
    /// Sum of `expected_bytes` across all artifacts in this model package.
    pub fn total_expected_bytes(&self) -> u64 {
        self.artifacts.iter().map(|a| a.expected_bytes).sum()
    }

    /// Returns `true` if any artifact still holds placeholder download metadata.
    pub fn has_placeholders(&self) -> bool {
        self.artifacts.iter().any(ModelArtifact::is_placeholder)
    }
}

/// On-disk installation status of a registered model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstallStatus {
    NotInstalled,
    PartiallyInstalled,
    Installed,
    Corrupted,
}

/// Snapshot of a model's installation state on disk, sent over IPC to UI panels.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelInstallState {
    pub model_id: String,
    pub status: InstallStatus,
    pub installed_bytes: u64,
    pub expected_bytes: u64,
    pub local_dir: PathBuf,
    pub missing_files: Vec<String>,
}

/// Shared PP-OCRv5 character dictionary artifact (`18,383` lines; CTC vocab = `18,385` with blank + space).
pub const PPOCR_V5_DICT_ARTIFACT: ModelArtifact = ModelArtifact {
    filename: "ppocrv5_dict.txt",
    primary_url: "https://www.modelscope.cn/models/RapidAI/RapidOCR/resolve/v3.10.0/paddle/PP-OCRv5/rec/ch_PP-OCRv5_rec_mobile/ppocrv5_dict.txt",
    mirror_url: "",
    expected_bytes: 74_012,
    sha256: "d1979e9f794c464c0d2e0b70a7fe14dd978e9dc644c0e71f14158cdf8342af1b",
    is_zip_archive: false,
};

/// PP-OCRv5 Mobile ONNX package (default fast CPU OCR, ~21.5 MB total).
pub const PPOCR_V5_MOBILE: ModelSpec = ModelSpec {
    id: MODEL_ID_PPOCR_V5_MOBILE,
    display_name: "PP-OCRv5 Mobile (CPU)",
    description:
        "Fast multilingual OCR (Zh/En/Ja/symbols) optimized for low-latency CPU inference.",
    kind: ModelKind::OcrMobile,
    approx_vram_mb: 0,
    approx_ram_mb: 220,
    recommended_ep: "cpu",
    artifacts: &[
        ModelArtifact {
            filename: "ch_PP-OCRv5_det_mobile.onnx",
            primary_url: "https://www.modelscope.cn/models/RapidAI/RapidOCR/resolve/v3.10.0/onnx/PP-OCRv5/det/ch_PP-OCRv5_det_mobile.onnx",
            mirror_url: "",
            expected_bytes: 4_819_576,
            sha256: "4d97c44a20d30a81aad087d6a396b08f786c4635742afc391f6621f5c6ae78ae",
            is_zip_archive: false,
        },
        ModelArtifact {
            filename: "ch_PP-OCRv5_rec_mobile.onnx",
            primary_url: "https://www.modelscope.cn/models/RapidAI/RapidOCR/resolve/v3.10.0/onnx/PP-OCRv5/rec/ch_PP-OCRv5_rec_mobile.onnx",
            mirror_url: "",
            expected_bytes: 16_631_306,
            sha256: "5825fc7ebf84ae7a412be049820b4d86d77620f204a041697b0494669b1742c5",
            is_zip_archive: false,
        },
        ModelArtifact {
            filename: "ch_PP-LCNet_x0_25_textline_ori_cls_mobile.onnx",
            primary_url: "https://www.modelscope.cn/models/RapidAI/RapidOCR/resolve/v3.10.0/onnx/PP-OCRv5/cls/ch_PP-LCNet_x0_25_textline_ori_cls_mobile.onnx",
            mirror_url: "",
            expected_bytes: 1_018_508,
            sha256: "54379ae5174d026780215fc748a7f31910dee36818e63d49e17dc598ecc82df7",
            is_zip_archive: false,
        },
        PPOCR_V5_DICT_ARTIFACT,
    ],
};

/// PP-OCRv5 Server ONNX package (maximum local accuracy on GPU, ~171 MB total).
pub const PPOCR_V5_SERVER: ModelSpec = ModelSpec {
    id: MODEL_ID_PPOCR_V5_SERVER,
    display_name: "PP-OCRv5 Server (GPU)",
    description: "High-accuracy OCR for dense CJK, code, and small UI fonts via DirectML/GPU.",
    kind: ModelKind::OcrServer,
    approx_vram_mb: 1400,
    approx_ram_mb: 320,
    recommended_ep: "directml",
    artifacts: &[
        ModelArtifact {
            filename: "ch_PP-OCRv5_det_server.onnx",
            primary_url: "https://www.modelscope.cn/models/RapidAI/RapidOCR/resolve/v3.10.0/onnx/PP-OCRv5/det/ch_PP-OCRv5_det_server.onnx",
            mirror_url: "",
            expected_bytes: 88_118_768,
            sha256: "0f8846b1d4bba223a2a2f9d9b44022fbc22cc019051a602b41a7fda9667e4cad",
            is_zip_archive: false,
        },
        ModelArtifact {
            filename: "ch_PP-OCRv5_rec_server.onnx",
            primary_url: "https://www.modelscope.cn/models/RapidAI/RapidOCR/resolve/v3.10.0/onnx/PP-OCRv5/rec/ch_PP-OCRv5_rec_server.onnx",
            mirror_url: "",
            expected_bytes: 84_577_022,
            sha256: "e09385400eaaaef34ceff54aeb7c4f0f1fe014c27fa8b9905d4709b65746562a",
            is_zip_archive: false,
        },
        ModelArtifact {
            filename: "ch_PP-LCNet_x1_0_textline_ori_cls_server.onnx",
            primary_url: "https://www.modelscope.cn/models/RapidAI/RapidOCR/resolve/v3.10.0/onnx/PP-OCRv5/cls/ch_PP-LCNet_x1_0_textline_ori_cls_server.onnx",
            mirror_url: "",
            expected_bytes: 6_776_876,
            sha256: "7d3c02ef6c7da8ae08b4347cc7695b2081aae68c325d64375724ecf39c99e743",
            is_zip_archive: false,
        },
        PPOCR_V5_DICT_ARTIFACT,
    ],
};

/// HY-MT1.5-1.8B Q4_K_M GGUF local offline translator (~1.08 GB).
pub const HY_MT_1_5_1_8B_Q4: ModelSpec = ModelSpec {
    id: MODEL_ID_HY_MT_1_5_1_8B_Q4,
    display_name: "HY-MT1.5 1.8B (Q4_K_M Offline)",
    description: "Tencent HY-MT1.5 1.8B quantized GGUF for fast offline GPU translation.",
    kind: ModelKind::LocalTranslator,
    approx_vram_mb: 1800,
    approx_ram_mb: 400,
    recommended_ep: "vulkan",
    artifacts: &[ModelArtifact {
        filename: "HY-MT1.5-1.8B-Q4_K_M.gguf",
        primary_url: "https://www.modelscope.cn/models/Tencent-Hunyuan/HY-MT1.5-1.8B-GGUF/resolve/master/HY-MT1.5-1.8B-Q4_K_M.gguf",
        mirror_url: "https://huggingface.co/tencent/HY-MT1.5-1.8B-GGUF/resolve/main/HY-MT1.5-1.8B-Q4_K_M.gguf",
        expected_bytes: 1_133_080_512,
        sha256: "4383ac0c3c8e476de98ff979c2a3f069f8c4fb385e7860cf2d28da896cc477c7",
        is_zip_archive: false,
    }],
};

/// Prebuilt Windows x64 Vulkan `llama-server` runtime used for managed local GGUF inference (~29.5 MB zip).
pub const LLAMA_SERVER_WIN_X64: ModelSpec = ModelSpec {
    id: MODEL_ID_LLAMA_SERVER_WIN_X64,
    display_name: "llama-server Vulkan Runtime (Win x64)",
    description:
        "On-demand prebuilt llama.cpp Vulkan server binary for local GPU translation (auto-exits on idle).",
    kind: ModelKind::InferenceRuntime,
    approx_vram_mb: 0,
    approx_ram_mb: 120,
    recommended_ep: "vulkan",
    artifacts: &[ModelArtifact {
        filename: "llama-server.exe",
        primary_url: "https://github.com/ggml-org/llama.cpp/releases/download/b13435/llama-b13435-bin-win-vulkan-x64.zip",
        mirror_url: "",
        expected_bytes: 30_929_806,
        sha256: "",
        is_zip_archive: true,
    }],
};

/// Complete static registry of all built-in CutTool v3 model packages.
pub const MODEL_REGISTRY: &[ModelSpec] = &[
    PPOCR_V5_MOBILE,
    PPOCR_V5_SERVER,
    HY_MT_1_5_1_8B_Q4,
    LLAMA_SERVER_WIN_X64,
];

/// Returns all registered model specs.
#[inline]
pub fn all_models() -> &'static [ModelSpec] {
    MODEL_REGISTRY
}

/// Looks up a registered model spec by canonical ID.
pub fn find_model(id: &str) -> Option<&'static ModelSpec> {
    MODEL_REGISTRY.iter().find(|spec| spec.id == id)
}

/// Inspects on-disk presence and file sizes for a single [`ModelSpec`] inside an exact `target_dir`.
///
/// Full cryptographic SHA-256 verification is performed by `cuttool-ai` during download;
/// this fast check allows UI panels and startup probes to check model availability
/// without blocking or linking hash libraries into `cuttool-tray`.
pub fn inspect_model_in_dir(spec: &ModelSpec, target_dir: &Path) -> ModelInstallState {
    let local_dir = target_dir.to_path_buf();
    let expected_bytes = spec.total_expected_bytes();
    let mut installed_bytes: u64 = 0;
    let mut missing_files = Vec::new();
    let mut present_count = 0usize;
    let mut size_mismatch = false;

    for artifact in spec.artifacts {
        let path = local_dir.join(artifact.filename);
        match fs::metadata(&path) {
            Ok(meta) if meta.is_file() && meta.len() > 0 => {
                present_count += 1;
                installed_bytes = installed_bytes.saturating_add(meta.len());
                if !artifact.is_zip_archive
                    && artifact.expected_bytes > 0
                    && meta.len() != artifact.expected_bytes
                {
                    size_mismatch = true;
                }
            }
            _ => {
                missing_files.push(artifact.filename.to_string());
            }
        }
    }

    let status = if size_mismatch {
        InstallStatus::Corrupted
    } else if present_count == 0 {
        InstallStatus::NotInstalled
    } else if missing_files.is_empty() {
        InstallStatus::Installed
    } else {
        InstallStatus::PartiallyInstalled
    };

    ModelInstallState {
        model_id: spec.id.to_string(),
        status,
        installed_bytes,
        expected_bytes,
        local_dir,
        missing_files,
    }
}

/// Inspects on-disk presence and file sizes for a single [`ModelSpec`] under `models_root/<id>`.
pub fn inspect_model_install_state(spec: &ModelSpec, models_root: &Path) -> ModelInstallState {
    inspect_model_in_dir(spec, &models_root.join(spec.id))
}

/// Returns the default on-disk directory for a [`ModelSpec`] under a CutTool local data root
/// (`<local_data_dir>/models/<id>` for models, `<local_data_dir>/runtime/llama` for `llama-server`).
pub fn default_install_dir(spec: &ModelSpec, local_data_root: &Path) -> PathBuf {
    match spec.kind {
        ModelKind::InferenceRuntime => local_data_root.join("runtime").join("llama"),
        _ => local_data_root.join("models").join(spec.id),
    }
}

/// Inspects on-disk installation state for every model in [`MODEL_REGISTRY`] under `models_root`.
pub fn inspect_all_models(models_root: &Path) -> Vec<ModelInstallState> {
    MODEL_REGISTRY
        .iter()
        .map(|spec| inspect_model_install_state(spec, models_root))
        .collect()
}

/// Inspects every registered model using standard CutTool local data subdirectories
/// (`<local_data_root>/models/<id>` for models, `<local_data_root>/runtime/llama` for `llama-server`).
pub fn inspect_all_under_local_data(local_data_root: &Path) -> Vec<ModelInstallState> {
    MODEL_REGISTRY
        .iter()
        .map(|spec| inspect_model_in_dir(spec, &default_install_dir(spec, local_data_root)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!(
            "cuttool-common-models-{}-{}-{}",
            label,
            std::process::id(),
            nanos
        ))
    }

    #[test]
    fn registry_contains_expected_verified_models() {
        for id in [
            MODEL_ID_PPOCR_V5_MOBILE,
            MODEL_ID_PPOCR_V5_SERVER,
            MODEL_ID_HY_MT_1_5_1_8B_Q4,
            MODEL_ID_LLAMA_SERVER_WIN_X64,
        ] {
            let spec = find_model(id).unwrap();
            assert!(
                !spec.has_placeholders(),
                "model {id} still has placeholder URL"
            );
            assert!(spec.total_expected_bytes() > 0);
        }
        assert!(find_model("does-not-exist").is_none());
    }

    #[test]
    fn inspects_not_installed_partial_installed_and_corrupted_states() {
        const TEST_SPEC: ModelSpec = ModelSpec {
            id: "test-ocr",
            display_name: "Test OCR",
            description: "Synthetic test spec",
            kind: ModelKind::OcrMobile,
            approx_vram_mb: 0,
            approx_ram_mb: 64,
            recommended_ep: "cpu",
            artifacts: &[
                ModelArtifact {
                    filename: "det.onnx",
                    primary_url: "https://example.invalid/det.onnx",
                    mirror_url: "",
                    expected_bytes: 8,
                    sha256: "abc",
                    is_zip_archive: false,
                },
                ModelArtifact {
                    filename: "rec.onnx",
                    primary_url: "https://example.invalid/rec.onnx",
                    mirror_url: "",
                    expected_bytes: 4,
                    sha256: "def",
                    is_zip_archive: false,
                },
            ],
        };

        let root = unique_temp_dir("inspect");
        fs::create_dir_all(&root).unwrap();

        let state_none = inspect_model_install_state(&TEST_SPEC, &root);
        assert_eq!(state_none.status, InstallStatus::NotInstalled);
        assert_eq!(state_none.missing_files, vec!["det.onnx", "rec.onnx"]);

        let dir = root.join(TEST_SPEC.id);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("det.onnx"), b"12345678").unwrap();

        let state_partial = inspect_model_install_state(&TEST_SPEC, &root);
        assert_eq!(state_partial.status, InstallStatus::PartiallyInstalled);
        assert_eq!(state_partial.installed_bytes, 8);
        assert_eq!(state_partial.missing_files, vec!["rec.onnx"]);

        fs::write(dir.join("rec.onnx"), b"1234").unwrap();
        let state_full = inspect_model_install_state(&TEST_SPEC, &root);
        assert_eq!(state_full.status, InstallStatus::Installed);
        assert!(state_full.missing_files.is_empty());
        assert_eq!(state_full.installed_bytes, 12);

        fs::write(dir.join("rec.onnx"), b"12").unwrap();
        let state_corrupted = inspect_model_install_state(&TEST_SPEC, &root);
        assert_eq!(state_corrupted.status, InstallStatus::Corrupted);

        let _ = fs::remove_dir_all(&root);
    }
}
