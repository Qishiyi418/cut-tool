//! Resumable multi-mirror model and runtime downloader with SHA-256 verification,
//! throttled progress events, cooperative cancellation, and ZIP extraction.

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cuttool_common::ipc::{AiEvent, DownloadStatus};
use cuttool_common::models::{
    default_install_dir, find_model, inspect_model_in_dir, InstallStatus, ModelArtifact,
    ModelInstallState, ModelSpec,
};
use cuttool_common::paths;
use cuttool_common::settings::ProxyMode;
use futures_util::StreamExt;
use reqwest::header::RANGE;
use reqwest::StatusCode;
use sha2::{Digest, Sha256};
use tracing::{debug, info, warn};
use zip::ZipArchive;

use crate::http_pool::{HttpClientPool, DOWNLOAD_READ_TIMEOUT_MS};
use crate::TranslateError;

const PROGRESS_THROTTLE: Duration = Duration::from_millis(150);
const WRITE_BUFFER_BYTES: usize = 256 * 1024;
const HASH_BUFFER_BYTES: usize = 256 * 1024;

/// Coordinates resumable model downloads and cooperative per-model cancellation.
#[derive(Debug, Default)]
pub struct ModelDownloader {
    cancels: Arc<Mutex<HashMap<String, Arc<AtomicBool>>>>,
}

struct CancelRegistrationGuard {
    cancels: Arc<Mutex<HashMap<String, Arc<AtomicBool>>>>,
    model_id: String,
    token: Arc<AtomicBool>,
}

impl Drop for CancelRegistrationGuard {
    fn drop(&mut self) {
        if let Ok(mut map) = self.cancels.lock() {
            let same_token = map
                .get(&self.model_id)
                .map(|existing| Arc::ptr_eq(existing, &self.token))
                .unwrap_or(false);
            if same_token {
                map.remove(&self.model_id);
            }
        }
    }
}

impl ModelDownloader {
    /// Creates a new model downloader coordinator.
    pub fn new() -> Self {
        Self {
            cancels: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Requests cooperative cancellation for an in-progress download of `model_id`.
    /// Returns `true` if an active download token was found and signalled.
    pub fn cancel(&self, model_id: &str) -> bool {
        if let Ok(map) = self.cancels.lock() {
            if let Some(flag) = map.get(model_id) {
                flag.store(true, Ordering::SeqCst);
                return true;
            }
        }
        false
    }

    /// Returns `true` if `model_id` currently has an active download running.
    pub fn is_downloading(&self, model_id: &str) -> bool {
        self.cancels
            .lock()
            .map(|map| map.contains_key(model_id))
            .unwrap_or(false)
    }

    /// Downloads and verifies every artifact of `model_id` into its canonical CutTool local directory.
    pub async fn download_model<F>(
        &self,
        pool: &HttpClientPool,
        model_id: &str,
        on_progress: F,
    ) -> Result<ModelInstallState, TranslateError>
    where
        F: FnMut(AiEvent) + Send,
    {
        let spec = find_model(model_id).ok_or_else(|| {
            TranslateError::InvalidConfig(format!("unknown model_id '{model_id}'"))
        })?;
        let target_dir = default_install_dir(spec, &paths::local_data_dir());
        self.download_model_into_dir(pool, spec, &target_dir, on_progress)
            .await
    }

    /// Downloads and verifies `spec` into an explicit `target_dir`, emitting throttled
    /// [`AiEvent::DownloadProgress`] events via `on_progress`.
    pub async fn download_model_into_dir<F>(
        &self,
        pool: &HttpClientPool,
        spec: &ModelSpec,
        target_dir: &Path,
        mut on_progress: F,
    ) -> Result<ModelInstallState, TranslateError>
    where
        F: FnMut(AiEvent) + Send,
    {
        let cancel_flag = Arc::new(AtomicBool::new(false));
        {
            let mut map = self
                .cancels
                .lock()
                .map_err(|_| TranslateError::DownloadFailed("downloader mutex poisoned".into()))?;
            if map.contains_key(spec.id) {
                return Err(TranslateError::DownloadFailed(format!(
                    "download for '{}' is already in progress",
                    spec.id
                )));
            }
            map.insert(spec.id.to_string(), Arc::clone(&cancel_flag));
        }
        let _guard = CancelRegistrationGuard {
            cancels: Arc::clone(&self.cancels),
            model_id: spec.id.to_string(),
            token: Arc::clone(&cancel_flag),
        };

        let total_expected = spec.total_expected_bytes();
        let total_opt = if total_expected > 0 {
            Some(total_expected)
        } else {
            None
        };

        emit_progress(
            &mut on_progress,
            spec.id,
            0,
            total_opt,
            DownloadStatus::Queued,
        );

        let result = self
            .run_download_inner(
                pool,
                spec,
                target_dir,
                total_opt,
                &cancel_flag,
                &mut on_progress,
            )
            .await;

        match result {
            Ok(state) => {
                let final_bytes = total_expected.max(state.installed_bytes);
                emit_progress(
                    &mut on_progress,
                    spec.id,
                    final_bytes,
                    Some(final_bytes),
                    DownloadStatus::Completed,
                );
                Ok(state)
            }
            Err(TranslateError::Cancelled) => {
                emit_progress(
                    &mut on_progress,
                    spec.id,
                    0,
                    total_opt,
                    DownloadStatus::Cancelled,
                );
                Err(TranslateError::Cancelled)
            }
            Err(err) => {
                emit_progress(
                    &mut on_progress,
                    spec.id,
                    0,
                    total_opt,
                    DownloadStatus::Failed {
                        message: err.to_string(),
                    },
                );
                Err(err)
            }
        }
    }

    async fn run_download_inner<F>(
        &self,
        pool: &HttpClientPool,
        spec: &ModelSpec,
        target_dir: &Path,
        total_opt: Option<u64>,
        cancel_flag: &Arc<AtomicBool>,
        on_progress: &mut F,
    ) -> Result<ModelInstallState, TranslateError>
    where
        F: FnMut(AiEvent) + Send,
    {
        paths::ensure_dir(target_dir)?;

        let mut completed_bytes: u64 = 0;

        for artifact in spec.artifacts {
            check_cancelled(cancel_flag)?;

            // Skip artifacts already present and verified on disk.
            if artifact_already_installed(spec, artifact, target_dir, cancel_flag).await? {
                let already_bytes = if artifact.expected_bytes > 0 {
                    artifact.expected_bytes
                } else {
                    fs::metadata(target_dir.join(artifact.filename))
                        .map(|m| m.len())
                        .unwrap_or(0)
                };
                completed_bytes = completed_bytes.saturating_add(already_bytes);
                emit_progress(
                    on_progress,
                    spec.id,
                    completed_bytes,
                    total_opt,
                    DownloadStatus::Downloading,
                );
                continue;
            }

            let part_path = part_file_path(spec, artifact, target_dir);
            let downloaded_artifact_bytes = download_and_verify_artifact(
                pool,
                spec.id,
                artifact,
                &part_path,
                completed_bytes,
                total_opt,
                cancel_flag,
                on_progress,
            )
            .await?;

            if artifact.is_zip_archive {
                let zip_part = part_path.clone();
                let dst_dir = target_dir.to_path_buf();
                let marker = artifact.filename.to_string();
                tokio::task::spawn_blocking(move || {
                    extract_llama_runtime_zip(&zip_part, &dst_dir, &marker)
                })
                .await
                .map_err(|err| {
                    TranslateError::DownloadFailed(format!("ZIP extraction task failed: {err}"))
                })??;
                let _ = fs::remove_file(&part_path);
            } else {
                let final_path = target_dir.join(artifact.filename);
                atomic_replace_file(&part_path, &final_path)?;
            }

            completed_bytes = completed_bytes
                .saturating_add(artifact.expected_bytes.max(downloaded_artifact_bytes));
        }

        let state = inspect_model_in_dir(spec, target_dir);
        if state.status != InstallStatus::Installed {
            return Err(TranslateError::DownloadFailed(format!(
                "model '{}' verification after download reported {:?} (missing: {:?})",
                spec.id, state.status, state.missing_files
            )));
        }

        info!(
            model_id = spec.id,
            dir = %target_dir.display(),
            bytes = state.installed_bytes,
            "model download completed and verified"
        );
        Ok(state)
    }
}

/// Builds the ordered `(url, proxy_mode)` attempts for an artifact.
///
/// - China-direct ModelScope URLs try [`ProxyMode::Direct`] first, falling back to [`ProxyMode::System`].
/// - Non-ModelScope URLs (e.g. GitHub Releases / HuggingFace) try [`ProxyMode::System`] first,
///   falling back to [`ProxyMode::Direct`].
/// - Primary URL attempts always precede fallback mirror URL attempts.
pub fn build_download_attempts(artifact: &ModelArtifact) -> Vec<(String, ProxyMode)> {
    let mut attempts = Vec::new();
    push_url_attempts(&mut attempts, artifact.primary_url);
    if !artifact.mirror_url.is_empty() && artifact.mirror_url != artifact.primary_url {
        push_url_attempts(&mut attempts, artifact.mirror_url);
    }
    attempts
}

fn push_url_attempts(out: &mut Vec<(String, ProxyMode)>, url: &str) {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return;
    }

    if is_china_direct_host(trimmed) {
        out.push((trimmed.to_string(), ProxyMode::Direct));
        out.push((trimmed.to_string(), ProxyMode::System));
    } else {
        out.push((trimmed.to_string(), ProxyMode::System));
        out.push((trimmed.to_string(), ProxyMode::Direct));
    }
}

fn is_china_direct_host(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.contains("://www.modelscope.cn/")
        || lower.contains("://modelscope.cn/")
        || lower.contains("://hf-mirror.com/")
}

#[allow(clippy::too_many_arguments)]
async fn download_and_verify_artifact<F>(
    pool: &HttpClientPool,
    model_id: &str,
    artifact: &ModelArtifact,
    part_path: &Path,
    base_completed_bytes: u64,
    total_opt: Option<u64>,
    cancel_flag: &Arc<AtomicBool>,
    on_progress: &mut F,
) -> Result<u64, TranslateError>
where
    F: FnMut(AiEvent) + Send,
{
    let attempts = build_download_attempts(artifact);
    if attempts.is_empty() {
        return Err(TranslateError::InvalidConfig(format!(
            "artifact '{}' has no download URL configured",
            artifact.filename
        )));
    }

    let mut last_error: Option<TranslateError> = None;

    for (url, proxy_mode) in attempts {
        check_cancelled(cancel_flag)?;

        let mut existing_len = fs::metadata(part_path).map(|m| m.len()).unwrap_or(0);
        if artifact.expected_bytes > 0 && existing_len > artifact.expected_bytes {
            let _ = fs::remove_file(part_path);
            existing_len = 0;
        }

        let need_http_fetch =
            !(artifact.expected_bytes > 0 && existing_len == artifact.expected_bytes);

        let downloaded_len = if need_http_fetch {
            debug!(
                model_id,
                file = artifact.filename,
                url = %url,
                ?proxy_mode,
                resume_offset = existing_len,
                "starting artifact download attempt"
            );
            match fetch_artifact_to_part(
                pool,
                model_id,
                artifact,
                &url,
                &proxy_mode,
                part_path,
                existing_len,
                base_completed_bytes,
                total_opt,
                cancel_flag,
                on_progress,
            )
            .await
            {
                Ok(len) => len,
                Err(TranslateError::Cancelled) => return Err(TranslateError::Cancelled),
                Err(err) => {
                    warn!(
                        model_id,
                        file = artifact.filename,
                        url = %url,
                        ?proxy_mode,
                        error = %err,
                        "download attempt failed; trying next fallback if available"
                    );
                    last_error = Some(err);
                    continue;
                }
            }
        } else {
            existing_len
        };

        check_cancelled(cancel_flag)?;

        // Verify SHA-256 checksum when pinned on the artifact.
        emit_progress(
            on_progress,
            model_id,
            base_completed_bytes.saturating_add(downloaded_len),
            total_opt,
            DownloadStatus::Verifying,
        );

        if !artifact.sha256.is_empty() {
            let verify_path = part_path.to_path_buf();
            let cancel_clone = Arc::clone(cancel_flag);
            let actual_sha = tokio::task::spawn_blocking(move || {
                compute_file_sha256(&verify_path, &cancel_clone)
            })
            .await
            .map_err(|err| {
                TranslateError::DownloadFailed(format!("SHA-256 verification task failed: {err}"))
            })??;

            if !actual_sha.eq_ignore_ascii_case(artifact.sha256) {
                warn!(
                    model_id,
                    file = artifact.filename,
                    expected = artifact.sha256,
                    actual = %actual_sha,
                    "SHA-256 checksum mismatch; removing corrupt .part file"
                );
                let _ = fs::remove_file(part_path);
                last_error = Some(TranslateError::DownloadFailed(format!(
                    "SHA-256 mismatch for '{}': expected {}, got {}",
                    artifact.filename, artifact.sha256, actual_sha
                )));
                continue;
            }
        }

        return Ok(downloaded_len);
    }

    Err(last_error.unwrap_or_else(|| {
        TranslateError::DownloadFailed(format!(
            "all download attempts failed for '{}'",
            artifact.filename
        ))
    }))
}

#[allow(clippy::too_many_arguments)]
async fn fetch_artifact_to_part<F>(
    pool: &HttpClientPool,
    model_id: &str,
    artifact: &ModelArtifact,
    url: &str,
    proxy_mode: &ProxyMode,
    part_path: &Path,
    mut resume_offset: u64,
    base_completed_bytes: u64,
    total_opt: Option<u64>,
    cancel_flag: &Arc<AtomicBool>,
    on_progress: &mut F,
) -> Result<u64, TranslateError>
where
    F: FnMut(AiEvent) + Send,
{
    let client = pool.client_with_timeout(proxy_mode, DOWNLOAD_READ_TIMEOUT_MS)?;

    let mut req = client.get(url);
    if resume_offset > 0 {
        req = req.header(RANGE, format!("bytes={resume_offset}-"));
    }

    let response = req
        .send()
        .await
        .map_err(|err| TranslateError::Network(format!("GET {url} failed: {err}")))?;

    let status = response.status();
    if status == StatusCode::RANGE_NOT_SATISFIABLE {
        if artifact.expected_bytes > 0 && resume_offset >= artifact.expected_bytes {
            return Ok(resume_offset);
        }
        let _ = fs::remove_file(part_path);
        return Err(TranslateError::DownloadFailed(format!(
            "HTTP 416 Range Not Satisfiable for '{}' at offset {resume_offset}",
            artifact.filename
        )));
    }

    if !status.is_success() {
        return Err(TranslateError::DownloadFailed(format!(
            "HTTP {} downloading '{}'",
            status.as_u16(),
            artifact.filename
        )));
    }

    let append_mode = status == StatusCode::PARTIAL_CONTENT && resume_offset > 0;
    if !append_mode {
        resume_offset = 0;
    }

    let effective_total = total_opt.or_else(|| {
        response
            .content_length()
            .map(|len| base_completed_bytes.saturating_add(resume_offset.saturating_add(len)))
    });

    paths::ensure_parent_dir(part_path)?;
    let file = if append_mode {
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(part_path)?
    } else {
        OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(part_path)?
    };

    let mut writer = BufWriter::with_capacity(WRITE_BUFFER_BYTES, file);
    let mut written_for_artifact = resume_offset;
    let mut last_emit = Instant::now()
        .checked_sub(PROGRESS_THROTTLE)
        .unwrap_or_else(Instant::now);

    let mut stream = response.bytes_stream();
    while let Some(chunk_res) = stream.next().await {
        if cancel_flag.load(Ordering::Relaxed) {
            let _ = writer.flush();
            return Err(TranslateError::Cancelled);
        }

        let chunk = chunk_res.map_err(|err| {
            let _ = writer.flush();
            TranslateError::Network(format!(
                "network error while streaming '{}': {err}",
                artifact.filename
            ))
        })?;

        writer.write_all(&chunk)?;
        written_for_artifact = written_for_artifact.saturating_add(chunk.len() as u64);

        if last_emit.elapsed() >= PROGRESS_THROTTLE {
            emit_progress(
                on_progress,
                model_id,
                base_completed_bytes.saturating_add(written_for_artifact),
                effective_total,
                DownloadStatus::Downloading,
            );
            last_emit = Instant::now();
        }
    }

    writer.flush()?;

    // Emit final chunk progress right after stream completion.
    emit_progress(
        on_progress,
        model_id,
        base_completed_bytes.saturating_add(written_for_artifact),
        effective_total,
        DownloadStatus::Downloading,
    );

    if artifact.expected_bytes > 0 && written_for_artifact != artifact.expected_bytes {
        return Err(TranslateError::DownloadFailed(format!(
            "incomplete download for '{}': got {} bytes, expected {} bytes",
            artifact.filename, written_for_artifact, artifact.expected_bytes
        )));
    }

    Ok(written_for_artifact)
}

async fn artifact_already_installed(
    spec: &ModelSpec,
    artifact: &ModelArtifact,
    target_dir: &Path,
    cancel_flag: &Arc<AtomicBool>,
) -> Result<bool, TranslateError> {
    let final_path = target_dir.join(artifact.filename);
    let Ok(meta) = fs::metadata(&final_path) else {
        return Ok(false);
    };
    if !meta.is_file() || meta.len() == 0 {
        return Ok(false);
    }

    if artifact.is_zip_archive {
        let state = inspect_model_in_dir(spec, target_dir);
        return Ok(state.status == InstallStatus::Installed);
    }

    if artifact.expected_bytes > 0 && meta.len() != artifact.expected_bytes {
        return Ok(false);
    }

    if artifact.sha256.is_empty() {
        return Ok(true);
    }

    let check_path = final_path.clone();
    let cancel_clone = Arc::clone(cancel_flag);
    let actual_sha =
        tokio::task::spawn_blocking(move || compute_file_sha256(&check_path, &cancel_clone))
            .await
            .map_err(|err| {
                TranslateError::DownloadFailed(format!("hash check task failed: {err}"))
            })??;

    Ok(actual_sha.eq_ignore_ascii_case(artifact.sha256))
}

fn part_file_path(spec: &ModelSpec, artifact: &ModelArtifact, target_dir: &Path) -> PathBuf {
    if artifact.is_zip_archive {
        target_dir.join(format!("{}.zip.part", spec.id))
    } else {
        target_dir.join(format!("{}.part", artifact.filename))
    }
}

/// Computes the lowercase hex SHA-256 digest of a file on disk with cooperative cancellation.
pub fn compute_file_sha256(
    path: &Path,
    cancel_flag: &AtomicBool,
) -> Result<String, TranslateError> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; HASH_BUFFER_BYTES];

    loop {
        if cancel_flag.load(Ordering::Relaxed) {
            return Err(TranslateError::Cancelled);
        }
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }

    Ok(hex::encode(hasher.finalize()))
}

/// Extracts only the needed `llama-server.exe` executable and companion `*.dll` runtime libraries
/// from a llama.cpp Windows release ZIP archive into `target_dir` (flattening any archive subfolder).
pub fn extract_llama_runtime_zip(
    zip_path: &Path,
    target_dir: &Path,
    marker_exe: &str,
) -> Result<Vec<String>, TranslateError> {
    paths::ensure_dir(target_dir)?;

    let file = File::open(zip_path)?;
    let mut archive = ZipArchive::new(file).map_err(|err| {
        TranslateError::DownloadFailed(format!(
            "failed to open ZIP archive '{}': {err}",
            zip_path.display()
        ))
    })?;

    let mut extracted = Vec::new();
    let mut marker_found = false;

    for idx in 0..archive.len() {
        let mut entry = archive.by_index(idx).map_err(|err| {
            TranslateError::DownloadFailed(format!("failed reading ZIP entry #{idx}: {err}"))
        })?;

        if entry.is_dir() {
            continue;
        }

        let Some(safe_rel_path) = entry.enclosed_name() else {
            continue;
        };
        let Some(file_name_os) = safe_rel_path.file_name() else {
            continue;
        };
        let file_name = file_name_os.to_string_lossy().into_owned();
        if !should_extract_llama_runtime_file(&file_name, marker_exe) {
            continue;
        }

        let final_path = target_dir.join(&file_name);
        let tmp_path = target_dir.join(format!("{file_name}.extract.tmp"));

        {
            let out_file = File::create(&tmp_path)?;
            let mut out_writer = BufWriter::with_capacity(WRITE_BUFFER_BYTES, out_file);
            std::io::copy(&mut entry, &mut out_writer)?;
            out_writer.flush()?;
        }

        atomic_replace_file(&tmp_path, &final_path)?;
        if file_name.eq_ignore_ascii_case(marker_exe) {
            marker_found = true;
        }
        extracted.push(file_name);
    }

    if !marker_found {
        return Err(TranslateError::DownloadFailed(format!(
            "ZIP archive '{}' did not contain required binary '{marker_exe}'",
            zip_path.display()
        )));
    }

    Ok(extracted)
}

/// Returns `true` for `llama-server.exe` (or `marker_exe`) and any companion `*.dll` file.
pub fn should_extract_llama_runtime_file(file_name: &str, marker_exe: &str) -> bool {
    let lower = file_name.to_ascii_lowercase();
    lower == marker_exe.to_ascii_lowercase() || lower.ends_with(".dll")
}

fn atomic_replace_file(src: &Path, dst: &Path) -> Result<(), TranslateError> {
    if dst.exists() {
        fs::remove_file(dst)?;
    }
    fs::rename(src, dst)?;
    Ok(())
}

fn check_cancelled(cancel_flag: &AtomicBool) -> Result<(), TranslateError> {
    if cancel_flag.load(Ordering::Relaxed) {
        Err(TranslateError::Cancelled)
    } else {
        Ok(())
    }
}

fn emit_progress<F>(
    on_progress: &mut F,
    model_id: &str,
    downloaded_bytes: u64,
    total_bytes: Option<u64>,
    status: DownloadStatus,
) where
    F: FnMut(AiEvent),
{
    on_progress(AiEvent::DownloadProgress {
        model_id: model_id.to_string(),
        downloaded_bytes,
        total_bytes,
        status,
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use cuttool_common::models::{HY_MT_1_5_1_8B_Q4, LLAMA_SERVER_WIN_X64, PPOCR_V5_MOBILE};
    use std::time::UNIX_EPOCH;

    fn unique_temp_dir(label: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!(
            "cuttool-downloader-{}-{}-{}",
            label,
            std::process::id(),
            nanos
        ))
    }

    #[test]
    fn orders_china_direct_modelscope_before_system_proxy_and_mirror() {
        let hy_attempts = build_download_attempts(&HY_MT_1_5_1_8B_Q4.artifacts[0]);
        assert_eq!(hy_attempts.len(), 4);
        assert!(hy_attempts[0].0.contains("modelscope.cn"));
        assert_eq!(hy_attempts[0].1, ProxyMode::Direct);
        assert!(hy_attempts[1].0.contains("modelscope.cn"));
        assert_eq!(hy_attempts[1].1, ProxyMode::System);
        assert!(hy_attempts[2].0.contains("huggingface.co"));
        assert_eq!(hy_attempts[2].1, ProxyMode::System);
        assert!(hy_attempts[3].0.contains("huggingface.co"));
        assert_eq!(hy_attempts[3].1, ProxyMode::Direct);

        let ocr_attempts = build_download_attempts(&PPOCR_V5_MOBILE.artifacts[0]);
        assert_eq!(ocr_attempts.len(), 2);
        assert_eq!(ocr_attempts[0].1, ProxyMode::Direct);
        assert_eq!(ocr_attempts[1].1, ProxyMode::System);

        let llama_attempts = build_download_attempts(&LLAMA_SERVER_WIN_X64.artifacts[0]);
        assert_eq!(llama_attempts.len(), 2);
        assert!(llama_attempts[0].0.contains("github.com"));
        assert_eq!(llama_attempts[0].1, ProxyMode::System);
        assert_eq!(llama_attempts[1].1, ProxyMode::Direct);
    }

    #[test]
    fn filters_only_needed_llama_runtime_files() {
        assert!(should_extract_llama_runtime_file(
            "llama-server.exe",
            "llama-server.exe"
        ));
        assert!(should_extract_llama_runtime_file(
            "ggml-vulkan.dll",
            "llama-server.exe"
        ));
        assert!(should_extract_llama_runtime_file(
            "LIBOMP.DLL",
            "llama-server.exe"
        ));
        assert!(!should_extract_llama_runtime_file(
            "llama-cli.exe",
            "llama-server.exe"
        ));
        assert!(!should_extract_llama_runtime_file(
            "README.md",
            "llama-server.exe"
        ));
    }

    #[test]
    fn computes_file_sha256_and_respects_cancellation() {
        let dir = unique_temp_dir("sha");
        fs::create_dir_all(&dir).unwrap();
        let file_path = dir.join("sample.bin");
        fs::write(&file_path, b"hello world").unwrap();

        let not_cancelled = AtomicBool::new(false);
        let digest = compute_file_sha256(&file_path, &not_cancelled).unwrap();
        assert_eq!(
            digest,
            "b94d27b9934d3e08a52e52d7da7dabfac484efe37a5380ee9088f7ace2efcde9"
        );

        let cancelled = AtomicBool::new(true);
        assert!(matches!(
            compute_file_sha256(&file_path, &cancelled),
            Err(TranslateError::Cancelled)
        ));

        let _ = fs::remove_dir_all(&dir);
    }
}
