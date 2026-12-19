//! Local offline RTX 4060 GPU translator powered by `HY-MT1.5-1.8B-Q4_K_M.gguf`
//! and an on-demand managed `llama-server.exe` (Vulkan) child process.
//!
//! The child process is attached to a Win32 Job Object (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`)
//! with `CREATE_NO_WINDOW` and is killed immediately on [`LocalLlmManager::stop`] or `Drop`,
//! ensuring VRAM returns to 0 MB after idle exit.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use cuttool_common::models::{
    find_model, MODEL_ID_HY_MT_1_5_1_8B_Q4, MODEL_ID_LLAMA_SERVER_WIN_X64,
};
use cuttool_common::paths;
use cuttool_common::settings::{LocalLlmConfig, ProxyMode, DEFAULT_LOCAL_LLM_PORT};
use serde_json::json;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::Mutex;
use tokio::time::sleep;
use tracing::{debug, info, warn};

use crate::cloud::{consume_openai_sse_stream, language_english_name, CloudTranslation};
use crate::http_pool::HttpClientPool;
use crate::TranslateError;

const HEALTH_POLL_TIMEOUT: Duration = Duration::from_secs(30);
const HEALTH_POLL_INTERVAL: Duration = Duration::from_millis(25);
const DEFAULT_GGUF_FILENAME: &str = "HY-MT1.5-1.8B-Q4_K_M.gguf";
const LLAMA_SERVER_EXE: &str = "llama-server.exe";

/// RAII Win32 Job Object handle configured with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`.
#[cfg(windows)]
struct JobObjectGuard {
    handle: windows::Win32::Foundation::HANDLE,
}

#[cfg(windows)]
unsafe impl Send for JobObjectGuard {}

#[cfg(windows)]
unsafe impl Sync for JobObjectGuard {}

#[cfg(windows)]
impl JobObjectGuard {
    fn create_kill_on_close() -> Result<Self, TranslateError> {
        use std::ffi::c_void;
        use windows::core::PCWSTR;
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::System::JobObjects::{
            CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        };

        let handle = unsafe { CreateJobObjectW(None, PCWSTR::null()) }.map_err(|err| {
            TranslateError::LocalRuntimeFailed(format!("CreateJobObjectW failed: {err}"))
        })?;

        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;

        let res = unsafe {
            SetInformationJobObject(
                handle,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const c_void,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        if let Err(err) = res {
            unsafe {
                let _ = CloseHandle(handle);
            }
            return Err(TranslateError::LocalRuntimeFailed(format!(
                "SetInformationJobObject failed: {err}"
            )));
        }

        Ok(Self { handle })
    }

    fn assign_pid(&self, pid: u32) -> Result<(), TranslateError> {
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::System::JobObjects::AssignProcessToJobObject;
        use windows::Win32::System::Threading::{
            OpenProcess, PROCESS_SET_QUOTA, PROCESS_TERMINATE,
        };

        let proc_handle = unsafe { OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, false, pid) }
            .map_err(|err| {
                TranslateError::LocalRuntimeFailed(format!(
                    "OpenProcess({pid}) for job assignment failed: {err}"
                ))
            })?;

        let assign_res = unsafe { AssignProcessToJobObject(self.handle, proc_handle) };
        unsafe {
            let _ = CloseHandle(proc_handle);
        }

        assign_res.map_err(|err| {
            TranslateError::LocalRuntimeFailed(format!("AssignProcessToJobObject failed: {err}"))
        })
    }
}

#[cfg(windows)]
impl Drop for JobObjectGuard {
    fn drop(&mut self) {
        use windows::Win32::Foundation::CloseHandle;
        unsafe {
            let _ = CloseHandle(self.handle);
        }
    }
}

#[cfg(not(windows))]
struct JobObjectGuard;

#[cfg(not(windows))]
impl JobObjectGuard {
    fn create_kill_on_close() -> Result<Self, TranslateError> {
        Ok(Self)
    }

    fn assign_pid(&self, _pid: u32) -> Result<(), TranslateError> {
        Ok(())
    }
}

struct RunningLlamaServer {
    child: Child,
    #[allow(dead_code)]
    job: Option<JobObjectGuard>,
    model_id: String,
    gguf_path: PathBuf,
    port: u16,
    gpu_layers: i32,
    stderr_tail: Arc<StdMutex<VecDeque<String>>>,
}

impl RunningLlamaServer {
    fn matches(&self, gguf_path: &Path, port: u16, gpu_layers: i32) -> bool {
        self.gguf_path == gguf_path && self.port == port && self.gpu_layers == gpu_layers
    }

    fn is_alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    fn recent_stderr(&self) -> String {
        self.stderr_tail
            .lock()
            .map(|buf| buf.iter().cloned().collect::<Vec<_>>().join(" | "))
            .unwrap_or_default()
    }
}

impl Drop for RunningLlamaServer {
    fn drop(&mut self) {
        let _ = self.child.start_kill();
        // Dropping `self.job` closes the Win32 Job Object handle, terminating any remaining child tree.
    }
}

/// Manages the lifecycle of the on-demand local `llama-server.exe` process.
pub struct LocalLlmManager {
    running: Mutex<Option<RunningLlamaServer>>,
}

impl std::fmt::Debug for LocalLlmManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalLlmManager").finish()
    }
}

impl Default for LocalLlmManager {
    fn default() -> Self {
        Self::new()
    }
}

impl LocalLlmManager {
    /// Creates an idle manager (no child process spawned until the first local translation).
    pub fn new() -> Self {
        Self {
            running: Mutex::new(None),
        }
    }

    /// Returns the loaded local model ID if `llama-server.exe` is currently alive.
    pub async fn loaded_model_id(&self) -> Option<String> {
        let mut guard = self.running.lock().await;
        if let Some(server) = guard.as_mut() {
            if server.is_alive() {
                return Some(server.model_id.clone());
            }
            *guard = None;
        }
        None
    }

    /// Immediately terminates `llama-server.exe` and releases all GPU VRAM.
    pub async fn stop(&self) {
        let server = {
            let mut guard = self.running.lock().await;
            guard.take()
        };

        if let Some(mut running) = server {
            info!(
                model_id = %running.model_id,
                port = running.port,
                "stopping managed llama-server.exe to release VRAM"
            );
            let _ = running.child.start_kill();
            let _ = tokio::time::timeout(Duration::from_secs(3), running.child.wait()).await;
            // Dropping `running` also closes the JobObjectGuard immediately.
            drop(running);
        }
    }

    /// Best-effort background pre-warm spawning `llama-server.exe` while OCR runs.
    pub async fn prewarm(&self, pool: &HttpClientPool, config: &LocalLlmConfig) {
        if let Err(err) = self.ensure_server_ready(pool, config).await {
            debug!(error = %err, "local llama-server background pre-warm skipped");
        }
    }

    /// Translates `text` (or 1-to-1 `lines_for_inplace`) using the local `HY-MT1.5-1.8B` GGUF model,
    /// spawning `llama-server.exe` lazily on first use and streaming tokens over SSE.
    pub async fn translate_stream<F>(
        &self,
        pool: &HttpClientPool,
        config: &LocalLlmConfig,
        text: &str,
        from: &str,
        to: &str,
        lines_for_inplace: Option<&[String]>,
        mut on_delta: F,
    ) -> Result<CloudTranslation, TranslateError>
    where
        F: FnMut(String, String) + Send,
    {
        if let Some(lines) = lines_for_inplace {
            if lines.is_empty() {
                return Ok(CloudTranslation {
                    translated: String::new(),
                    lines: Some(Vec::new()),
                });
            }
        } else if text.trim().is_empty() {
            return Ok(CloudTranslation {
                translated: String::new(),
                lines: None,
            });
        }

        let port = self.ensure_server_ready(pool, config).await?;
        let endpoint = format!("http://127.0.0.1:{port}/v1/chat/completions");

        if let Some(lines) = lines_for_inplace {
            let mut translated_lines = Vec::with_capacity(lines.len());
            let mut accumulated_all = String::new();

            for (idx, line) in lines.iter().enumerate() {
                if idx > 0 {
                    accumulated_all.push('\n');
                    on_delta("\n".to_string(), accumulated_all.clone());
                }
                if line.trim().is_empty() {
                    translated_lines.push(String::new());
                    continue;
                }

                let prompt = format_hymt_prompt(line, from, to);
                let prefix_len = accumulated_all.len();
                let mut line_callback = |delta: String, _line_acc: String| {
                    accumulated_all.push_str(&delta);
                    on_delta(delta, accumulated_all.clone());
                };
                let translated_line = self
                    .invoke_with_recovery(pool, config, &endpoint, &prompt, &mut line_callback)
                    .await?;
                let trimmed_line = translated_line.trim().to_string();
                // Keep accumulated_all consistent with trimmed final lines.
                accumulated_all.truncate(prefix_len);
                accumulated_all.push_str(&trimmed_line);
                translated_lines.push(trimmed_line);
            }

            let joined = translated_lines.join("\n");
            Ok(CloudTranslation {
                translated: joined,
                lines: Some(translated_lines),
            })
        } else {
            let prompt = format_hymt_prompt(text, from, to);
            let translated = self
                .invoke_with_recovery(pool, config, &endpoint, &prompt, &mut on_delta)
                .await?;
            Ok(CloudTranslation {
                translated: translated.trim().to_string(),
                lines: None,
            })
        }
    }

    /// Invokes local `llama-server` streaming completion with automatic 1-time recovery
    /// (fresh loopback client + `ensure_server_ready`) if the local socket or process dropped.
    async fn invoke_with_recovery<F>(
        &self,
        pool: &HttpClientPool,
        config: &LocalLlmConfig,
        endpoint: &str,
        prompt: &str,
        on_delta: &mut F,
    ) -> Result<String, TranslateError>
    where
        F: FnMut(String, String) + Send,
    {
        let client = pool.client_with_timeout(&ProxyMode::Direct, 120_000)?;
        match invoke_llama_chat_stream(&client, endpoint, prompt, on_delta).await {
            Ok(text) => Ok(text),
            Err(TranslateError::LocalRuntimeFailed(first_err)) => {
                warn!(
                    error = %first_err,
                    "local llama-server transport failed; ensuring server is alive and retrying once"
                );
                let port = self.ensure_server_ready(pool, config).await?;
                let fresh_client = pool.fresh_client_with_timeout(&ProxyMode::Direct, 120_000)?;
                let retry_endpoint = format!("http://127.0.0.1:{port}/v1/chat/completions");
                invoke_llama_chat_stream(&fresh_client, &retry_endpoint, prompt, on_delta).await
            }
            Err(other) => Err(other),
        }
    }

    async fn ensure_server_ready(
        &self,
        pool: &HttpClientPool,
        config: &LocalLlmConfig,
    ) -> Result<u16, TranslateError> {
        let model_id = if config.model_id.trim().is_empty() {
            MODEL_ID_HY_MT_1_5_1_8B_Q4
        } else {
            config.model_id.trim()
        };
        let gguf_path = resolve_gguf_path(model_id)?;
        let llama_exe = resolve_llama_server_path()?;
        let port = if config.port == 0 {
            DEFAULT_LOCAL_LLM_PORT
        } else {
            config.port
        };
        let gpu_layers = config.gpu_layers.max(0);

        let mut guard = self.running.lock().await;
        if let Some(existing) = guard.as_mut() {
            if existing.matches(&gguf_path, port, gpu_layers) && existing.is_alive() {
                return Ok(port);
            }
            debug!("restarting llama-server due to exited process or changed config");
            *guard = None;
        }

        let args = build_llama_server_args(&gguf_path, port, gpu_layers);
        info!(
            exe = %llama_exe.display(),
            model = %gguf_path.display(),
            port,
            gpu_layers,
            "spawning on-demand llama-server.exe"
        );

        let runtime_dir = paths::llama_runtime_dir();
        let mut cmd = Command::new(&llama_exe);
        cmd.args(&args)
            .current_dir(&runtime_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());

        #[cfg(windows)]
        {
            use windows::Win32::System::Threading::CREATE_NO_WINDOW;
            cmd.creation_flags(CREATE_NO_WINDOW.0);
        }

        let mut child = cmd.spawn().map_err(|err| {
            TranslateError::LocalRuntimeFailed(format!(
                "failed to spawn '{}': {err}",
                llama_exe.display()
            ))
        })?;

        let job = match JobObjectGuard::create_kill_on_close() {
            Ok(job) => {
                if let Some(pid) = child.id() {
                    if let Err(err) = job.assign_pid(pid) {
                        warn!(error = %err, pid, "could not assign llama-server to Win32 Job Object");
                    }
                }
                Some(job)
            }
            Err(err) => {
                warn!(error = %err, "could not create Win32 Job Object for llama-server");
                None
            }
        };

        let stderr_tail = Arc::new(StdMutex::new(VecDeque::with_capacity(40)));
        if let Some(stderr) = child.stderr.take() {
            let tail_clone = Arc::clone(&stderr_tail);
            tokio::spawn(async move {
                let mut lines = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    if let Ok(mut buf) = tail_clone.lock() {
                        if buf.len() >= 40 {
                            buf.pop_front();
                        }
                        buf.push_back(line);
                    }
                }
            });
        }

        let mut server = RunningLlamaServer {
            child,
            job,
            model_id: model_id.to_string(),
            gguf_path,
            port,
            gpu_layers,
            stderr_tail,
        };

        // Poll `http://127.0.0.1:<port>/health` until llama-server finishes loading the GGUF model.
        let health_client = pool.client_with_timeout(&ProxyMode::Direct, 5_000)?;
        let health_url = format!("http://127.0.0.1:{port}/health");
        let deadline = Instant::now() + HEALTH_POLL_TIMEOUT;

        loop {
            if let Ok(Some(exit_status)) = server.child.try_wait() {
                let stderr = server.recent_stderr();
                return Err(TranslateError::LocalRuntimeFailed(format!(
                    "llama-server.exe exited prematurely ({exit_status}): {stderr}"
                )));
            }

            if let Ok(resp) = health_client.get(&health_url).send().await {
                if resp.status().is_success() {
                    info!(port, "llama-server.exe health check passed");
                    *guard = Some(server);
                    return Ok(port);
                }
            }

            if Instant::now() >= deadline {
                let stderr = server.recent_stderr();
                drop(server);
                return Err(TranslateError::LocalRuntimeFailed(format!(
                    "timed out after {}s waiting for llama-server.exe on port {port}: {stderr}",
                    HEALTH_POLL_TIMEOUT.as_secs()
                )));
            }

            sleep(HEALTH_POLL_INTERVAL).await;
        }
    }
}

async fn invoke_llama_chat_stream<F>(
    client: &reqwest::Client,
    endpoint: &str,
    prompt: &str,
    on_delta: &mut F,
) -> Result<String, TranslateError>
where
    F: FnMut(String, String) + Send,
{
    // Exact official HY-MT1.5-1.8B sampling parameters (NO system message!).
    let body = json!({
        "messages": [
            { "role": "user", "content": prompt }
        ],
        "stream": true,
        "temperature": 0.7,
        "top_k": 20,
        "top_p": 0.6,
        "repeat_penalty": 1.05
    });

    let response = client
        .post(endpoint)
        .json(&body)
        .send()
        .await
        .map_err(|err| {
            TranslateError::LocalRuntimeFailed(format!("local llama-server request failed: {err}"))
        })?;

    let status = response.status();
    if !status.is_success() {
        let err_text = response.text().await.unwrap_or_default();
        return Err(TranslateError::ProviderError {
            provider: MODEL_ID_HY_MT_1_5_1_8B_Q4.to_string(),
            status: status.as_u16(),
            message: err_text,
        });
    }

    consume_openai_sse_stream(response, MODEL_ID_HY_MT_1_5_1_8B_Q4, on_delta).await
}

/// Builds the exact verified Vulkan `llama-server.exe` command-line flags.
pub fn build_llama_server_args(gguf_path: &Path, port: u16, gpu_layers: i32) -> Vec<String> {
    let mut args = vec![
        "-m".to_string(),
        gguf_path.to_string_lossy().into_owned(),
        "--host".to_string(),
        "127.0.0.1".to_string(),
        "--port".to_string(),
        port.to_string(),
        "-ngl".to_string(),
        gpu_layers.max(0).to_string(),
    ];

    if gpu_layers > 0 {
        args.push("--device".to_string());
        args.push("Vulkan0".to_string());
    }

    args.extend([
        "-c".to_string(),
        "2048".to_string(),
        "-np".to_string(),
        "1".to_string(),
        "-fa".to_string(),
        "on".to_string(),
        "--cache-reuse".to_string(),
        "16".to_string(),
        "--jinja".to_string(),
        "--no-warmup".to_string(),
    ]);

    args
}

/// Formats the exact official `HY-MT1.5-1.8B` prompt template (no system prompt).
///
/// - Pairs involving Chinese (`zh` / `zh-CN` / `zh-TW` / `auto -> zh-CN`):
///   `将以下文本翻译为{target_zh_name}，注意只需要输出翻译后的结果，不要额外解释：\n\n{source_text}`
/// - Non-Chinese pairs:
///   `Translate the following segment into {target_en_name}, without additional explanation.\n\n{source_text}`
pub fn format_hymt_prompt(source_text: &str, from: &str, to: &str) -> String {
    if is_chinese_code(from) || is_chinese_code(to) {
        let target_zh = hymt_target_zh_name(to);
        format!(
            "将以下文本翻译为{target_zh}，注意只需要输出翻译后的结果，不要额外解释：\n\n{source_text}"
        )
    } else {
        let target_en = language_english_name(to);
        format!(
            "Translate the following segment into {target_en}, without additional explanation.\n\n{source_text}"
        )
    }
}

fn is_chinese_code(code: &str) -> bool {
    matches!(
        code.trim().to_ascii_lowercase().as_str(),
        "zh" | "zh-cn" | "zh-hans" | "zh-tw" | "zh-hk" | "zh-hant"
    )
}

fn hymt_target_zh_name(code: &str) -> String {
    match code.trim().to_ascii_lowercase().as_str() {
        "zh" | "zh-cn" | "zh-hans" => "中文".to_string(),
        "zh-tw" | "zh-hk" | "zh-hant" => "繁体中文".to_string(),
        "en" | "en-us" | "en-gb" => "英语".to_string(),
        "ja" | "jp" => "日语".to_string(),
        "ko" | "kr" => "韩语".to_string(),
        "fr" => "法语".to_string(),
        "de" => "德语".to_string(),
        "es" => "西班牙语".to_string(),
        "ru" => "俄语".to_string(),
        "pt" | "pt-pt" | "pt-br" => "葡萄牙语".to_string(),
        "it" => "意大利语".to_string(),
        "ar" => "阿拉伯语".to_string(),
        "th" => "泰语".to_string(),
        "vi" => "越南语".to_string(),
        other => other.to_string(),
    }
}

fn resolve_gguf_path(model_id: &str) -> Result<PathBuf, TranslateError> {
    let dir = paths::model_dir(model_id);
    let filename = find_model(model_id)
        .and_then(|spec| spec.artifacts.first())
        .map(|artifact| artifact.filename)
        .unwrap_or(DEFAULT_GGUF_FILENAME);
    let path = dir.join(filename);

    if path.is_file() {
        return Ok(path);
    }

    Err(TranslateError::ModelNotInstalled {
        model_id: model_id.to_string(),
        missing: vec![filename.to_string()],
    })
}

fn resolve_llama_server_path() -> Result<PathBuf, TranslateError> {
    let path = paths::llama_runtime_dir().join(LLAMA_SERVER_EXE);
    if path.is_file() {
        return Ok(path);
    }

    Err(TranslateError::ModelNotInstalled {
        model_id: MODEL_ID_LLAMA_SERVER_WIN_X64.to_string(),
        missing: vec![LLAMA_SERVER_EXE.to_string()],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_official_hymt_prompt_for_chinese_and_non_chinese_pairs() {
        let p_en_zh = format_hymt_prompt("Hello world", "auto", "zh-CN");
        assert_eq!(
            p_en_zh,
            "将以下文本翻译为中文，注意只需要输出翻译后的结果，不要额外解释：\n\nHello world"
        );

        let p_zh_en = format_hymt_prompt("你好世界", "zh-CN", "en");
        assert_eq!(
            p_zh_en,
            "将以下文本翻译为英语，注意只需要输出翻译后的结果，不要额外解释：\n\n你好世界"
        );

        let p_zh_tw = format_hymt_prompt("Hello", "en", "zh-TW");
        assert_eq!(
            p_zh_tw,
            "将以下文本翻译为繁体中文，注意只需要输出翻译后的结果，不要额外解释：\n\nHello"
        );

        let p_en_ja = format_hymt_prompt("Good morning", "en", "ja");
        assert_eq!(
            p_en_ja,
            "Translate the following segment into Japanese, without additional explanation.\n\nGood morning"
        );
    }

    #[test]
    fn builds_verified_vulkan_llama_server_cli_flags() {
        let args =
            build_llama_server_args(Path::new(r"C:\models\HY-MT1.5-1.8B-Q4_K_M.gguf"), 18432, 99);
        assert_eq!(
            args,
            vec![
                "-m",
                r"C:\models\HY-MT1.5-1.8B-Q4_K_M.gguf",
                "--host",
                "127.0.0.1",
                "--port",
                "18432",
                "-ngl",
                "99",
                "--device",
                "Vulkan0",
                "-c",
                "2048",
                "-np",
                "1",
                "-fa",
                "on",
                "--cache-reuse",
                "16",
                "--jinja",
                "--no-warmup",
            ]
        );
    }
}
