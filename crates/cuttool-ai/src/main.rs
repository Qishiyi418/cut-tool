//! On-demand AI worker process (`cuttool-ai.exe`).
//!
//! Serves local/cloud OCR, streaming cloud/local translation, SQLite caching,
//! and resumable model downloads over `cuttool_common::ipc::AI_PIPE_NAME`
//! (`\\.\pipe\cuttool-ai-v3`). Exits cleanly after the configured idle TTL
//! (default 45s) so idle memory and GPU VRAM drop to 0 MB.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod ipc_async;

use std::io;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cuttool_common::ipc::{
    error_codes, AiEvent, AiRequest, DownloadStatus, ImagePayload, AI_PIPE_NAME,
};
use cuttool_common::models::inspect_all_under_local_data;
use cuttool_common::paths;
use cuttool_common::settings::SettingsStore;
use cuttool_ocr::OcrService;
use cuttool_translate::{TranslateRequest, TranslateService};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{mpsc, Notify};
use tokio::time::{interval, sleep};
use tracing::{debug, error, info, warn};

use crate::ipc_async::{read_async_frame_opt, write_async_frame};

const PIPE_BUFFER_BYTES: u32 = 64 * 1024;
const STARTUP_GRACE_SECS: u64 = 10;
const ZERO_TTL_FLUSH_GRACE: Duration = Duration::from_millis(250);
const WATCHDOG_TICK: Duration = Duration::from_secs(1);

struct WorkerState {
    started_at: Instant,
    ocr: Arc<Mutex<OcrService>>,
    translate: Arc<TranslateService>,
    in_flight: Arc<AtomicUsize>,
    active_downloads: Arc<AtomicUsize>,
    had_request: Arc<AtomicBool>,
    last_activity: Arc<Mutex<Instant>>,
    idle_ttl_secs: Arc<AtomicU32>,
    activity_done_notify: Arc<Notify>,
    shutdown_notify: Arc<Notify>,
}

impl WorkerState {
    fn new(initial_ttl_secs: u32) -> Self {
        let now = Instant::now();
        Self {
            started_at: now,
            ocr: Arc::new(Mutex::new(OcrService::new())),
            translate: Arc::new(TranslateService::new()),
            in_flight: Arc::new(AtomicUsize::new(0)),
            active_downloads: Arc::new(AtomicUsize::new(0)),
            had_request: Arc::new(AtomicBool::new(false)),
            last_activity: Arc::new(Mutex::new(now)),
            idle_ttl_secs: Arc::new(AtomicU32::new(initial_ttl_secs)),
            activity_done_notify: Arc::new(Notify::new()),
            shutdown_notify: Arc::new(Notify::new()),
        }
    }

    fn uptime_ms(&self) -> u64 {
        self.started_at.elapsed().as_millis() as u64
    }

    fn touch_activity(&self) {
        if let Ok(mut guard) = self.last_activity.lock() {
            *guard = Instant::now();
        }
    }

    fn refresh_idle_ttl(&self) -> u32 {
        let ttl = SettingsStore::new().load_or_default().ai_idle_ttl_secs;
        self.idle_ttl_secs.store(ttl, Ordering::Relaxed);
        ttl
    }

    fn begin_request(self: &Arc<Self>, is_download: bool) -> InFlightGuard {
        self.had_request.store(true, Ordering::SeqCst);
        self.in_flight.fetch_add(1, Ordering::SeqCst);
        if is_download {
            self.active_downloads.fetch_add(1, Ordering::SeqCst);
        }
        self.touch_activity();
        InFlightGuard {
            state: Arc::clone(self),
            is_download,
        }
    }

    async fn loaded_models(&self) -> Vec<String> {
        let mut models = self
            .ocr
            .lock()
            .map(|ocr| ocr.loaded_model_names())
            .unwrap_or_default();
        models.extend(self.translate.loaded_model_names().await);
        models
    }

    async fn cleanup_resources(&self) {
        info!("releasing local LLM and OCR sessions prior to exit");
        self.translate.stop_local_llm().await;
        if let Ok(mut ocr) = self.ocr.lock() {
            ocr.unload_models();
        }
    }
}

struct InFlightGuard {
    state: Arc<WorkerState>,
    is_download: bool,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        if self.is_download {
            self.state.active_downloads.fetch_sub(1, Ordering::SeqCst);
        }
        self.state.touch_activity();
        let remaining = self.state.in_flight.fetch_sub(1, Ordering::SeqCst) - 1;
        if remaining == 0 {
            self.state.activity_done_notify.notify_waiters();
        }
    }
}

/// Pure decision function for the idle auto-exit watchdog (unit-tested directly).
fn should_idle_exit(
    in_flight: usize,
    active_downloads: usize,
    had_request: bool,
    idle_elapsed: Duration,
    ttl_secs: u32,
) -> bool {
    if in_flight > 0 || active_downloads > 0 {
        return false;
    }

    if !had_request {
        // Give the spawning caller a grace window before any request has arrived.
        let grace = Duration::from_secs((ttl_secs as u64).max(STARTUP_GRACE_SECS));
        return idle_elapsed >= grace;
    }

    if ttl_secs == 0 {
        return true;
    }

    idle_elapsed >= Duration::from_secs(ttl_secs as u64)
}

#[tokio::main]
async fn main() {
    let _ = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .with_ansi(false)
        .try_init();

    let initial_settings = SettingsStore::new().load_or_default();
    let state = Arc::new(WorkerState::new(initial_settings.ai_idle_ttl_secs));

    info!(
        version = env!("CARGO_PKG_VERSION"),
        pipe = AI_PIPE_NAME,
        idle_ttl_secs = initial_settings.ai_idle_ttl_secs,
        "starting cuttool-ai worker"
    );

    if let Err(err) = run_worker(Arc::clone(&state)).await {
        error!(error = %err, "cuttool-ai worker terminated with error");
    }

    state.cleanup_resources().await;
    info!("cuttool-ai worker exited cleanly (0 MB RAM / 0 MB VRAM)");
}

#[cfg(windows)]
async fn run_worker(state: Arc<WorkerState>) -> io::Result<()> {
    use tokio::net::windows::named_pipe::ServerOptions;

    let mut server = match ServerOptions::new()
        .first_pipe_instance(true)
        .in_buffer_size(PIPE_BUFFER_BYTES)
        .out_buffer_size(PIPE_BUFFER_BYTES)
        .create(AI_PIPE_NAME)
    {
        Ok(pipe) => pipe,
        Err(err)
            if err.kind() == io::ErrorKind::PermissionDenied
                || err.raw_os_error() == Some(5)
                || err.raw_os_error() == Some(231) =>
        {
            info!("another cuttool-ai instance already owns {AI_PIPE_NAME}; exiting");
            return Ok(());
        }
        Err(err) => return Err(err),
    };

    let watchdog_handle = tokio::spawn(run_idle_watchdog(Arc::clone(&state)));

    loop {
        tokio::select! {
            _ = state.shutdown_notify.notified() => {
                debug!("shutdown signal received; stopping named pipe accept loop");
                break;
            }
            connect_res = server.connect() => {
                match connect_res {
                    Ok(()) => {
                        let connected_pipe = server;
                        // Create the next pipe instance immediately before dispatching the client
                        // so concurrent callers never encounter ERROR_FILE_NOT_FOUND.
                        server = ServerOptions::new()
                            .in_buffer_size(PIPE_BUFFER_BYTES)
                            .out_buffer_size(PIPE_BUFFER_BYTES)
                            .create(AI_PIPE_NAME)?;

                        let client_state = Arc::clone(&state);
                        tokio::spawn(async move {
                            handle_connection(connected_pipe, client_state).await;
                        });
                    }
                    Err(err) => {
                        warn!(error = %err, "named pipe connect() failed; recreating pipe instance");
                        server = ServerOptions::new()
                            .in_buffer_size(PIPE_BUFFER_BYTES)
                            .out_buffer_size(PIPE_BUFFER_BYTES)
                            .create(AI_PIPE_NAME)?;
                    }
                }
            }
        }
    }

    watchdog_handle.abort();
    Ok(())
}

#[cfg(not(windows))]
async fn run_worker(_state: Arc<WorkerState>) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "cuttool-ai named pipe server is only supported on Windows",
    ))
}

async fn run_idle_watchdog(state: Arc<WorkerState>) {
    let mut ticker = interval(WATCHDOG_TICK);
    // First tick fires immediately; skip it so the loop waits cleanly.
    ticker.tick().await;

    loop {
        tokio::select! {
            _ = state.shutdown_notify.notified() => return,
            _ = ticker.tick() => {}
            _ = state.activity_done_notify.notified() => {}
        }

        let in_flight = state.in_flight.load(Ordering::SeqCst);
        let active_downloads = state.active_downloads.load(Ordering::SeqCst);
        let had_request = state.had_request.load(Ordering::SeqCst);
        let ttl_secs = state.idle_ttl_secs.load(Ordering::Relaxed);
        let elapsed = state
            .last_activity
            .lock()
            .map(|t| t.elapsed())
            .unwrap_or_default();

        if should_idle_exit(in_flight, active_downloads, had_request, elapsed, ttl_secs) {
            if ttl_secs == 0 && had_request {
                // Allow a brief window so the client reads the final flushed IPC frame before exit.
                sleep(ZERO_TTL_FLUSH_GRACE).await;
                if state.in_flight.load(Ordering::SeqCst) > 0
                    || state.active_downloads.load(Ordering::SeqCst) > 0
                {
                    continue;
                }
            }

            info!(
                ttl_secs,
                idle_secs = elapsed.as_secs(),
                "idle timeout reached with 0 active tasks; triggering auto-exit"
            );
            state.shutdown_notify.notify_waiters();
            return;
        }
    }
}

async fn handle_connection<S>(mut stream: S, state: Arc<WorkerState>)
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    loop {
        let req = match read_async_frame_opt::<_, AiRequest>(&mut stream).await {
            Ok(Some(req)) => req,
            Ok(None) => break,
            Err(err) => {
                debug!(error = %err, "IPC connection closed or invalid frame");
                let _ = write_async_frame(
                    &mut stream,
                    &AiEvent::error(error_codes::INVALID_REQUEST, err.to_string()),
                )
                .await;
                break;
            }
        };

        let should_close = dispatch_request(&mut stream, req, &state).await;
        if should_close {
            break;
        }
    }
}

/// Handles a single [`AiRequest`], writing one or more [`AiEvent`] frames.
/// Returns `true` when the connection should be closed afterward.
async fn dispatch_request<S>(stream: &mut S, req: AiRequest, state: &Arc<WorkerState>) -> bool
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    match req {
        AiRequest::Ping => {
            state.touch_activity();
            let loaded_models = state.loaded_models().await;
            let ev = AiEvent::Pong {
                uptime_ms: state.uptime_ms(),
                loaded_models,
            };
            write_async_frame(stream, &ev).await.is_err()
        }

        AiRequest::Shutdown => {
            info!("received explicit AiRequest::Shutdown");
            let ev = AiEvent::Pong {
                uptime_ms: state.uptime_ms(),
                loaded_models: Vec::new(),
            };
            let _ = write_async_frame(stream, &ev).await;
            state.shutdown_notify.notify_waiters();
            true
        }

        AiRequest::Ocr {
            image_png_path_or_bytes,
            mode,
            lang_hint,
        } => {
            let _guard = state.begin_request(false);
            state.refresh_idle_ttl();

            // Speculatively pre-warm the active translation engine (cloud TCP+TLS or
            // local RTX 4060 Vulkan llama-server) in parallel while PP-OCRv5 runs on CPU!
            {
                let translate_svc = Arc::clone(&state.translate);
                tokio::spawn(async move {
                    let settings = SettingsStore::new().load_or_default();
                    translate_svc.prewarm_for_settings(&settings).await;
                });
            }

            let ocr_arc = Arc::clone(&state.ocr);
            let ocr_res = tokio::task::spawn_blocking(move || {
                let mut ocr = ocr_arc
                    .lock()
                    .map_err(|_| "OCR service mutex poisoned".to_string())?;
                match image_png_path_or_bytes {
                    ImagePayload::Path(path) => ocr
                        .recognize_path(&path, mode, &lang_hint)
                        .map_err(|err| err.to_string()),
                    ImagePayload::Bytes(bytes) => ocr
                        .recognize_bytes(&bytes, mode, &lang_hint)
                        .map_err(|err| err.to_string()),
                }
            })
            .await;

            let ev = match ocr_res {
                Ok(Ok(result)) => AiEvent::OcrDone(result),
                Ok(Err(msg)) => AiEvent::error(error_codes::OCR_FAILED, msg),
                Err(join_err) => AiEvent::error(
                    error_codes::INTERNAL_ERROR,
                    format!("OCR task failed: {join_err}"),
                ),
            };
            write_async_frame(stream, &ev).await.is_err()
        }

        AiRequest::OcrVlm {
            image_png_bytes,
            config,
        } => {
            let _guard = state.begin_request(false);
            state.refresh_idle_ttl();

            let ev = match OcrService::recognize_vlm(&image_png_bytes, &config).await {
                Ok(result) => AiEvent::OcrDone(result),
                Err(err) => AiEvent::error(error_codes::VLM_FAILED, err.to_string()),
            };
            write_async_frame(stream, &ev).await.is_err()
        }

        AiRequest::TranslateStream {
            text,
            from,
            to,
            engine,
            provider_id,
            lines_for_inplace,
            bypass_cache,
            override_provider,
        } => {
            let _guard = state.begin_request(false);
            let settings = SettingsStore::new().load_or_default();
            state
                .idle_ttl_secs
                .store(settings.ai_idle_ttl_secs, Ordering::Relaxed);

            let translate_req = TranslateRequest {
                text,
                from,
                to,
                engine,
                provider_id,
                lines_for_inplace,
                bypass_cache,
                override_provider,
            };

            let (delta_tx, mut delta_rx) = mpsc::unbounded_channel::<AiEvent>();
            let translate_svc = Arc::clone(&state.translate);
            let task = tokio::spawn(async move {
                translate_svc
                    .translate_stream(&translate_req, &settings, move |delta, accumulated| {
                        let _ = delta_tx.send(AiEvent::TranslateDelta { delta, accumulated });
                    })
                    .await
            });

            while let Some(delta_event) = delta_rx.recv().await {
                if write_async_frame(stream, &delta_event).await.is_err() {
                    task.abort();
                    return true;
                }
            }

            let terminal_event = match task.await {
                Ok(Ok(output)) => AiEvent::TranslateDone {
                    translated: output.translated,
                    lines: output.lines,
                    provider: output.provider,
                    cached: output.cached,
                    latency_ms: output.latency_ms,
                },
                Ok(Err(err)) => AiEvent::error(err.error_code(), err.to_string()),
                Err(join_err) => AiEvent::error(
                    error_codes::INTERNAL_ERROR,
                    format!("translation task failed: {join_err}"),
                ),
            };
            write_async_frame(stream, &terminal_event).await.is_err()
        }

        AiRequest::ModelStatus => {
            state.touch_activity();
            let states = tokio::task::spawn_blocking(|| {
                inspect_all_under_local_data(&paths::local_data_dir())
            })
            .await;

            let ev = match states {
                Ok(list) => AiEvent::ModelStatusResult(list),
                Err(join_err) => AiEvent::error(
                    error_codes::INTERNAL_ERROR,
                    format!("model status inspection failed: {join_err}"),
                ),
            };
            write_async_frame(stream, &ev).await.is_err()
        }

        AiRequest::DownloadModel { model_id } => {
            let _guard = state.begin_request(true);
            state.refresh_idle_ttl();

            let (prog_tx, mut prog_rx) = mpsc::unbounded_channel::<AiEvent>();
            let translate_svc = Arc::clone(&state.translate);
            let id_for_task = model_id.clone();

            let task = tokio::spawn(async move {
                translate_svc
                    .downloader()
                    .download_model(translate_svc.http_pool(), &id_for_task, move |ev| {
                        let _ = prog_tx.send(ev);
                    })
                    .await
            });

            let mut saw_terminal_status = false;
            while let Some(progress_ev) = prog_rx.recv().await {
                if let AiEvent::DownloadProgress { ref status, .. } = progress_ev {
                    if matches!(
                        status,
                        DownloadStatus::Completed
                            | DownloadStatus::Cancelled
                            | DownloadStatus::Failed { .. }
                    ) {
                        saw_terminal_status = true;
                    }
                }
                if write_async_frame(stream, &progress_ev).await.is_err() {
                    // Client closed pipe mid-download; cooperatively cancel the download.
                    state.translate.downloader().cancel(&model_id);
                    return true;
                }
            }

            match task.await {
                Ok(Ok(_state)) => false,
                Ok(Err(err)) => {
                    if !saw_terminal_status {
                        let status = if matches!(err, cuttool_translate::TranslateError::Cancelled)
                        {
                            DownloadStatus::Cancelled
                        } else {
                            DownloadStatus::Failed {
                                message: err.to_string(),
                            }
                        };
                        let ev = AiEvent::DownloadProgress {
                            model_id,
                            downloaded_bytes: 0,
                            total_bytes: None,
                            status,
                        };
                        return write_async_frame(stream, &ev).await.is_err();
                    }
                    false
                }
                Err(join_err) => {
                    let ev = AiEvent::error(
                        error_codes::DOWNLOAD_FAILED,
                        format!("download task panicked: {join_err}"),
                    );
                    write_async_frame(stream, &ev).await.is_err()
                }
            }
        }

        AiRequest::CancelDownload { model_id } => {
            state.touch_activity();
            let signalled = state.translate.downloader().cancel(&model_id);
            debug!(%model_id, signalled, "processed AiRequest::CancelDownload");
            let ev = AiEvent::DownloadProgress {
                model_id,
                downloaded_bytes: 0,
                total_bytes: None,
                status: DownloadStatus::Cancelled,
            };
            write_async_frame(stream, &ev).await.is_err()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_watchdog_respects_in_flight_downloads_and_ttl() {
        // Never exits while requests or downloads are in flight.
        assert!(!should_idle_exit(1, 0, true, Duration::from_secs(999), 45));
        assert!(!should_idle_exit(0, 1, true, Duration::from_secs(999), 0));

        // Startup grace window prevents exiting immediately on ttl == 0 before first request.
        assert!(!should_idle_exit(0, 0, false, Duration::from_secs(2), 0));
        assert!(should_idle_exit(0, 0, false, Duration::from_secs(10), 0));

        // Once a request has completed, ttl == 0 triggers immediate exit.
        assert!(should_idle_exit(0, 0, true, Duration::from_millis(0), 0));

        // Standard 45s TTL exits at >= 45s idle.
        assert!(!should_idle_exit(0, 0, true, Duration::from_secs(44), 45));
        assert!(should_idle_exit(0, 0, true, Duration::from_secs(45), 45));
    }
}
