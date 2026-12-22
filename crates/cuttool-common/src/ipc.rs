//! Length-prefixed JSON IPC protocol over Windows Named Pipes.
//!
//! Wire format:
//! - 4-byte little-endian unsigned length prefix (`u32`)
//! - UTF-8 JSON payload of that exact byte length
//!
//! Both synchronous (`std::io::{Read, Write}`) and asynchronous (encode/decode
//! byte slices) callers share the exact same framing helpers and types.

use std::io::{self, Read, Write};
use std::path::PathBuf;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::models::ModelInstallState;
use crate::settings::{OcrMode, OpenAiCompatibleConfig, TranslateEngine, TranslateProviderConfig};

/// Named pipe hosted by the on-demand `cuttool-ai.exe` worker.
pub const AI_PIPE_NAME: &str = r"\\.\pipe\cuttool-ai-v3";

/// Named pipe hosted by the resident `cuttool.exe` tray daemon.
pub const TRAY_PIPE_NAME: &str = r"\\.\pipe\cuttool-tray-v3";

/// Named pipe hosted by the ephemeral `cuttool-ui.exe` host process.
pub const UI_PIPE_NAME: &str = r"\\.\pipe\cuttool-ui-v3";

/// Maximum permitted single IPC frame payload size (64 MiB).
pub const MAX_IPC_FRAME_BYTES: usize = 64 * 1024 * 1024;

/// Standard machine-readable error codes used in [`AiEvent::Error`].
pub mod error_codes {
    pub const INVALID_REQUEST: &str = "invalid_request";
    pub const MODEL_NOT_INSTALLED: &str = "model_not_installed";
    pub const MODEL_LOAD_FAILED: &str = "model_load_failed";
    pub const OCR_FAILED: &str = "ocr_failed";
    pub const VLM_FAILED: &str = "vlm_failed";
    pub const TRANSLATE_FAILED: &str = "translate_failed";
    pub const AUTH_FAILED: &str = "auth_failed";
    pub const NETWORK_ERROR: &str = "network_error";
    pub const DOWNLOAD_FAILED: &str = "download_failed";
    pub const CANCELLED: &str = "cancelled";
    pub const INTERNAL_ERROR: &str = "internal_error";
}

/// Errors returned while framing, reading, or parsing IPC messages.
#[derive(Debug, Error)]
pub enum IpcError {
    #[error("IPC I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("IPC JSON codec error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("IPC frame size {len} exceeds maximum {max} bytes")]
    FrameTooLarge { len: usize, max: usize },
    #[error("IPC frame payload cannot be empty")]
    EmptyFrame,
    #[error("IPC stream closed unexpectedly")]
    UnexpectedEof,
}

/// Image input passed over IPC to OCR requests: either a file path or inline PNG bytes.
///
/// Serializes as `{"kind":"path","data":"..."}` or `{"kind":"bytes","data":"<base64>"}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImagePayload {
    /// Path to an existing PNG file on disk (avoids base64 serialization for large crops).
    Path(PathBuf),
    /// Raw PNG bytes serialized compactly as RFC 4648 base64 over JSON.
    Bytes(Vec<u8>),
}

impl Serialize for ImagePayload {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        #[derive(Serialize)]
        #[serde(tag = "kind", content = "data", rename_all = "snake_case")]
        enum Repr<'a> {
            Path(&'a std::path::Path),
            Bytes(String),
        }

        match self {
            Self::Path(path) => Repr::Path(path.as_path()).serialize(serializer),
            Self::Bytes(bytes) => Repr::Bytes(base64_serde::encode(bytes)).serialize(serializer),
        }
    }
}

impl<'de> Deserialize<'de> for ImagePayload {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(tag = "kind", content = "data", rename_all = "snake_case")]
        enum Repr {
            Path(PathBuf),
            Bytes(String),
        }

        match Repr::deserialize(deserializer)? {
            Repr::Path(path) => Ok(Self::Path(path)),
            Repr::Bytes(encoded) => base64_serde::decode(&encoded)
                .map(Self::Bytes)
                .map_err(serde::de::Error::custom),
        }
    }
}

/// Single recognized text region returned by OCR.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OcrLine {
    pub text: String,
    /// Axis-aligned bounding box `[x, y, width, height]` in physical crop pixels.
    pub bbox: [f32; 4],
    /// Four polygon corners `[[x0, y0], [x1, y1], [x2, y2], [x3, y3]]` clockwise from top-left.
    pub polygon: [[f32; 2]; 4],
    /// Mean recognition confidence score in `[0.0, 1.0]`.
    pub confidence: f32,
}

/// Complete OCR output returned by `cuttool-ai`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OcrResult {
    pub text: String,
    pub lines: Vec<OcrLine>,
    pub engine: String,
    pub latency_ms: u64,
    pub detected_lang: Option<String>,
}

/// Lifecycle state reported inside [`AiEvent::DownloadProgress`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", content = "detail", rename_all = "snake_case")]
pub enum DownloadStatus {
    Queued,
    Downloading,
    Verifying,
    Completed,
    Cancelled,
    Failed { message: String },
}

/// Request messages sent from `cuttool-ui` / `cuttool-tray` to `cuttool-ai`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "payload", rename_all = "snake_case")]
pub enum AiRequest {
    Ping,
    Shutdown,
    Ocr {
        image_png_path_or_bytes: ImagePayload,
        mode: OcrMode,
        #[serde(default = "default_lang_hint")]
        lang_hint: String,
    },
    OcrVlm {
        #[serde(with = "base64_serde")]
        image_png_bytes: Vec<u8>,
        config: OpenAiCompatibleConfig,
    },
    TranslateStream {
        text: String,
        from: String,
        to: String,
        engine: TranslateEngine,
        #[serde(default)]
        provider_id: Option<String>,
        #[serde(default)]
        lines_for_inplace: Option<Vec<String>>,
        /// When `true`, skips both SQLite cache read and write (used by Settings connection test).
        #[serde(default)]
        bypass_cache: bool,
        /// Optional unsaved provider config override (used to test edited Settings before saving).
        #[serde(default)]
        override_provider: Option<TranslateProviderConfig>,
    },
    ModelStatus,
    DownloadModel {
        model_id: String,
    },
    CancelDownload {
        model_id: String,
    },
}

/// Streaming response events sent from `cuttool-ai` back to the caller.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "payload", rename_all = "snake_case")]
pub enum AiEvent {
    Pong {
        uptime_ms: u64,
        loaded_models: Vec<String>,
    },
    OcrDone(OcrResult),
    TranslateDelta {
        delta: String,
        accumulated: String,
    },
    TranslateDone {
        translated: String,
        lines: Option<Vec<String>>,
        provider: String,
        cached: bool,
        latency_ms: u64,
    },
    ModelStatusResult(Vec<ModelInstallState>),
    DownloadProgress {
        model_id: String,
        downloaded_bytes: u64,
        total_bytes: Option<u64>,
        status: DownloadStatus,
    },
    Error {
        code: String,
        message: String,
    },
}

impl AiEvent {
    /// Convenience constructor for [`AiEvent::Error`].
    pub fn error(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::Error {
            code: code.into(),
            message: message.into(),
        }
    }
}

/// Control commands sent over [`TRAY_PIPE_NAME`] to the resident `cuttool.exe` tray daemon.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "payload", rename_all = "snake_case")]
pub enum TrayCommand {
    Ping,
    TriggerCapture,
    OpenSettings,
    ReloadSettings,
    Quit,
}

/// Response sent by the resident `cuttool.exe` tray daemon over [`TRAY_PIPE_NAME`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "payload", rename_all = "snake_case")]
pub enum TrayResponse {
    Ok,
    Pong { pid: u32 },
    Error { message: String },
}

/// Commands sent from `cuttool.exe` (tray daemon) to `cuttool-ui.exe` over [`UI_PIPE_NAME`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "payload", rename_all = "snake_case")]
pub enum UiCommand {
    Capture,
    OpenSettings,
    PinImage { path: PathBuf },
    OcrImage { path: PathBuf },
    TranslateImage { path: PathBuf },
    Ping,
}

/// Responses sent by `cuttool-ui.exe` back over [`UI_PIPE_NAME`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "payload", rename_all = "snake_case")]
pub enum UiResponse {
    Ok,
    Busy,
    Error(String),
}

/// Encodes any serializable message into a length-prefixed JSON frame
/// (`[u32 LE length][UTF-8 JSON payload]`).
pub fn encode_frame<T: Serialize>(msg: &T) -> Result<Vec<u8>, IpcError> {
    let payload = serde_json::to_vec(msg)?;
    if payload.is_empty() {
        return Err(IpcError::EmptyFrame);
    }
    if payload.len() > MAX_IPC_FRAME_BYTES {
        return Err(IpcError::FrameTooLarge {
            len: payload.len(),
            max: MAX_IPC_FRAME_BYTES,
        });
    }

    let len_u32 = u32::try_from(payload.len()).map_err(|_| IpcError::FrameTooLarge {
        len: payload.len(),
        max: MAX_IPC_FRAME_BYTES,
    })?;

    let mut frame = Vec::with_capacity(4 + payload.len());
    frame.extend_from_slice(&len_u32.to_le_bytes());
    frame.extend_from_slice(&payload);
    Ok(frame)
}

/// Decodes a JSON payload slice (without the 4-byte length prefix).
pub fn decode_frame_payload<T: DeserializeOwned>(payload: &[u8]) -> Result<T, IpcError> {
    if payload.is_empty() {
        return Err(IpcError::EmptyFrame);
    }
    if payload.len() > MAX_IPC_FRAME_BYTES {
        return Err(IpcError::FrameTooLarge {
            len: payload.len(),
            max: MAX_IPC_FRAME_BYTES,
        });
    }
    Ok(serde_json::from_slice(payload)?)
}

/// Writes one length-prefixed JSON frame to a synchronous writer and flushes it.
pub fn write_frame<W: Write, T: Serialize>(writer: &mut W, msg: &T) -> Result<(), IpcError> {
    let frame = encode_frame(msg)?;
    writer.write_all(&frame)?;
    writer.flush()?;
    Ok(())
}

/// Reads one length-prefixed JSON frame from a synchronous reader.
///
/// Returns `Ok(None)` when the reader hits clean EOF before the first byte of a frame.
pub fn read_frame_opt<R: Read, T: DeserializeOwned>(reader: &mut R) -> Result<Option<T>, IpcError> {
    let mut len_buf = [0u8; 4];
    let mut read_so_far = 0usize;

    while read_so_far < 4 {
        match reader.read(&mut len_buf[read_so_far..]) {
            Ok(0) => {
                if read_so_far == 0 {
                    return Ok(None);
                }
                return Err(IpcError::UnexpectedEof);
            }
            Ok(n) => read_so_far += n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(IpcError::Io(err)),
        }
    }

    let len = u32::from_le_bytes(len_buf) as usize;
    if len == 0 {
        return Err(IpcError::EmptyFrame);
    }
    if len > MAX_IPC_FRAME_BYTES {
        return Err(IpcError::FrameTooLarge {
            len,
            max: MAX_IPC_FRAME_BYTES,
        });
    }

    let mut payload = vec![0u8; len];
    if let Err(err) = reader.read_exact(&mut payload) {
        if err.kind() == io::ErrorKind::UnexpectedEof {
            return Err(IpcError::UnexpectedEof);
        }
        return Err(IpcError::Io(err));
    }

    decode_frame_payload(&payload).map(Some)
}

/// Reads one length-prefixed JSON frame, treating clean EOF as [`IpcError::UnexpectedEof`].
pub fn read_frame<R: Read, T: DeserializeOwned>(reader: &mut R) -> Result<T, IpcError> {
    read_frame_opt(reader)?.ok_or(IpcError::UnexpectedEof)
}

fn default_lang_hint() -> String {
    "auto".to_string()
}

/// Zero-dependency RFC 4648 standard base64 serde adapter for binary image payloads.
mod base64_serde {
    use serde::{de, Deserializer, Serializer};

    const ENCODE_TABLE: &[u8; 64] =
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

    pub fn serialize<S>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&encode(bytes))
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<Vec<u8>, D::Error>
    where
        D: Deserializer<'de>,
    {
        let encoded: String = serde::Deserialize::deserialize(deserializer)?;
        decode(&encoded).map_err(de::Error::custom)
    }

    pub(crate) fn encode(input: &[u8]) -> String {
        if input.is_empty() {
            return String::new();
        }
        let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
        let mut chunks = input.chunks_exact(3);

        for chunk in &mut chunks {
            let n = ((chunk[0] as u32) << 16) | ((chunk[1] as u32) << 8) | (chunk[2] as u32);
            out.push(ENCODE_TABLE[((n >> 18) & 0x3F) as usize] as char);
            out.push(ENCODE_TABLE[((n >> 12) & 0x3F) as usize] as char);
            out.push(ENCODE_TABLE[((n >> 6) & 0x3F) as usize] as char);
            out.push(ENCODE_TABLE[(n & 0x3F) as usize] as char);
        }

        let rem = chunks.remainder();
        match rem.len() {
            1 => {
                let n = (rem[0] as u32) << 16;
                out.push(ENCODE_TABLE[((n >> 18) & 0x3F) as usize] as char);
                out.push(ENCODE_TABLE[((n >> 12) & 0x3F) as usize] as char);
                out.push('=');
                out.push('=');
            }
            2 => {
                let n = ((rem[0] as u32) << 16) | ((rem[1] as u32) << 8);
                out.push(ENCODE_TABLE[((n >> 18) & 0x3F) as usize] as char);
                out.push(ENCODE_TABLE[((n >> 12) & 0x3F) as usize] as char);
                out.push(ENCODE_TABLE[((n >> 6) & 0x3F) as usize] as char);
                out.push('=');
            }
            _ => {}
        }

        out
    }

    pub(crate) fn decode(input: &str) -> Result<Vec<u8>, &'static str> {
        let bytes = input.as_bytes();
        if bytes.is_empty() {
            return Ok(Vec::new());
        }
        if bytes.len() % 4 != 0 {
            return Err("invalid base64 length");
        }

        let mut out = Vec::with_capacity((bytes.len() / 4) * 3);
        let num_quads = bytes.len() / 4;

        for (idx, quad) in bytes.chunks_exact(4).enumerate() {
            let is_last = idx + 1 == num_quads;
            let a = decode_val(quad[0]).ok_or("invalid base64 character")?;
            let b = decode_val(quad[1]).ok_or("invalid base64 character")?;

            if quad[2] == b'=' {
                if !is_last || quad[3] != b'=' {
                    return Err("invalid base64 padding");
                }
                if (b & 0x0F) != 0 {
                    return Err("non-zero trailing base64 bits");
                }
                out.push((a << 2) | (b >> 4));
            } else if quad[3] == b'=' {
                if !is_last {
                    return Err("invalid base64 padding");
                }
                let c = decode_val(quad[2]).ok_or("invalid base64 character")?;
                if (c & 0x03) != 0 {
                    return Err("non-zero trailing base64 bits");
                }
                out.push((a << 2) | (b >> 4));
                out.push((b << 4) | (c >> 2));
            } else {
                let c = decode_val(quad[2]).ok_or("invalid base64 character")?;
                let d = decode_val(quad[3]).ok_or("invalid base64 character")?;
                out.push((a << 2) | (b >> 4));
                out.push((b << 4) | (c >> 2));
                out.push((c << 6) | d);
            }
        }

        Ok(out)
    }

    #[inline]
    fn decode_val(byte: u8) -> Option<u8> {
        match byte {
            b'A'..=b'Z' => Some(byte - b'A'),
            b'a'..=b'z' => Some(byte - b'a' + 26),
            b'0'..=b'9' => Some(byte - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::InstallStatus;
    use std::io::Cursor;

    #[test]
    fn base64_matches_rfc4648_vectors_and_all_byte_values() {
        let vectors = [
            (b"".as_slice(), ""),
            (b"f", "Zg=="),
            (b"fo", "Zm8="),
            (b"foo", "Zm9v"),
            (b"foob", "Zm9vYg=="),
            (b"fooba", "Zm9vYmE="),
            (b"foobar", "Zm9vYmFy"),
        ];
        for (raw, expected) in vectors {
            assert_eq!(base64_serde::encode(raw), expected);
            assert_eq!(base64_serde::decode(expected).unwrap(), raw);
        }

        let all_bytes: Vec<u8> = (0u8..=255u8).collect();
        let enc = base64_serde::encode(&all_bytes);
        let dec = base64_serde::decode(&enc).unwrap();
        assert_eq!(dec, all_bytes);
    }

    #[test]
    fn round_trips_all_ai_requests_and_streaming_events_over_frames() {
        let mut wire = Vec::new();

        let reqs = vec![
            AiRequest::Ping,
            AiRequest::Shutdown,
            AiRequest::Ocr {
                image_png_path_or_bytes: ImagePayload::Path(PathBuf::from(r"C:\tmp\crop.png")),
                mode: OcrMode::MobileCpu,
                lang_hint: "auto".to_string(),
            },
            AiRequest::Ocr {
                image_png_path_or_bytes: ImagePayload::Bytes(vec![137, 80, 78, 71, 13, 10, 26, 10]),
                mode: OcrMode::ServerGpu,
                lang_hint: "zh-CN".to_string(),
            },
            AiRequest::OcrVlm {
                image_png_bytes: vec![1, 2, 3, 4, 5],
                config: OpenAiCompatibleConfig::default(),
            },
            AiRequest::TranslateStream {
                text: "Hello world".to_string(),
                from: "en".to_string(),
                to: "zh-CN".to_string(),
                engine: TranslateEngine::CloudStream,
                provider_id: Some("qwen-mt".to_string()),
                lines_for_inplace: Some(vec!["Hello".to_string(), "world".to_string()]),
                bypass_cache: false,
                override_provider: None,
            },
            AiRequest::ModelStatus,
            AiRequest::DownloadModel {
                model_id: "ppocr-v5-mobile".to_string(),
            },
            AiRequest::CancelDownload {
                model_id: "ppocr-v5-mobile".to_string(),
            },
        ];

        for req in &reqs {
            write_frame(&mut wire, req).unwrap();
        }

        let mut cursor = Cursor::new(wire);
        let mut decoded_reqs = Vec::new();
        while let Some(req) = read_frame_opt::<_, AiRequest>(&mut cursor).unwrap() {
            decoded_reqs.push(req);
        }
        assert_eq!(decoded_reqs, reqs);

        let mut ev_wire = Vec::new();
        let events = vec![
            AiEvent::Pong {
                uptime_ms: 1234,
                loaded_models: vec!["ppocr-v5-mobile".to_string()],
            },
            AiEvent::OcrDone(OcrResult {
                text: "你好世界".to_string(),
                lines: vec![OcrLine {
                    text: "你好世界".to_string(),
                    bbox: [10.0, 20.0, 100.0, 24.0],
                    polygon: [[10.0, 20.0], [110.0, 20.0], [110.0, 44.0], [10.0, 44.0]],
                    confidence: 0.992,
                }],
                engine: "ppocr-v5-mobile".to_string(),
                latency_ms: 38,
                detected_lang: Some("zh-CN".to_string()),
            }),
            AiEvent::TranslateDelta {
                delta: "Hello ".to_string(),
                accumulated: "Hello ".to_string(),
            },
            AiEvent::TranslateDone {
                translated: "Hello world".to_string(),
                lines: Some(vec!["Hello world".to_string()]),
                provider: "qwen-mt".to_string(),
                cached: false,
                latency_ms: 310,
            },
            AiEvent::ModelStatusResult(vec![ModelInstallState {
                model_id: "ppocr-v5-mobile".to_string(),
                status: InstallStatus::Installed,
                installed_bytes: 20_000_000,
                expected_bytes: 20_000_000,
                local_dir: PathBuf::from(
                    r"C:\Users\Demo\AppData\Local\CutTool\models\ppocr-v5-mobile",
                ),
                missing_files: Vec::new(),
            }]),
            AiEvent::DownloadProgress {
                model_id: "ppocr-v5-mobile".to_string(),
                downloaded_bytes: 1024,
                total_bytes: Some(4096),
                status: DownloadStatus::Downloading,
            },
            AiEvent::error(error_codes::NETWORK_ERROR, "connection timed out"),
        ];

        for ev in &events {
            write_frame(&mut ev_wire, ev).unwrap();
        }

        let mut ev_cursor = Cursor::new(ev_wire);
        let mut decoded_events = Vec::new();
        while let Some(ev) = read_frame_opt::<_, AiEvent>(&mut ev_cursor).unwrap() {
            decoded_events.push(ev);
        }
        assert_eq!(decoded_events, events);
    }

    #[test]
    fn rejects_truncated_or_oversized_frames() {
        let mut partial = Cursor::new(vec![10u8, 0, 0]);
        assert!(matches!(
            read_frame_opt::<_, AiRequest>(&mut partial),
            Err(IpcError::UnexpectedEof)
        ));

        let huge_len = ((MAX_IPC_FRAME_BYTES as u32) + 1).to_le_bytes();
        let mut oversized = Cursor::new(huge_len.to_vec());
        assert!(matches!(
            read_frame_opt::<_, AiRequest>(&mut oversized),
            Err(IpcError::FrameTooLarge { .. })
        ));
    }

    #[test]
    fn pipe_names_match_v3_contract() {
        assert_eq!(AI_PIPE_NAME, r"\\.\pipe\cuttool-ai-v3");
        assert_eq!(TRAY_PIPE_NAME, r"\\.\pipe\cuttool-tray-v3");
        assert_eq!(UI_PIPE_NAME, r"\\.\pipe\cuttool-ui-v3");
    }

    #[test]
    fn round_trips_ui_commands_and_responses() {
        let mut wire = Vec::new();
        let cmds = vec![
            UiCommand::Capture,
            UiCommand::OpenSettings,
            UiCommand::PinImage {
                path: PathBuf::from(r"C:\tmp\pin.png"),
            },
            UiCommand::OcrImage {
                path: PathBuf::from(r"C:\tmp\ocr.png"),
            },
            UiCommand::TranslateImage {
                path: PathBuf::from(r"C:\tmp\tr.png"),
            },
            UiCommand::Ping,
        ];
        for cmd in &cmds {
            write_frame(&mut wire, cmd).unwrap();
        }
        let mut cursor = Cursor::new(wire);
        let mut decoded = Vec::new();
        while let Some(cmd) = read_frame_opt::<_, UiCommand>(&mut cursor).unwrap() {
            decoded.push(cmd);
        }
        assert_eq!(decoded, cmds);

        let mut resp_wire = Vec::new();
        let resps = vec![
            UiResponse::Ok,
            UiResponse::Busy,
            UiResponse::Error("capture already active".to_string()),
        ];
        for resp in &resps {
            write_frame(&mut resp_wire, resp).unwrap();
        }
        let mut resp_cursor = Cursor::new(resp_wire);
        let mut decoded_resps = Vec::new();
        while let Some(resp) = read_frame_opt::<_, UiResponse>(&mut resp_cursor).unwrap() {
            decoded_resps.push(resp);
        }
        assert_eq!(decoded_resps, resps);
    }

    #[test]
    fn round_trips_tray_commands_and_responses() {
        let mut wire = Vec::new();
        let cmds = vec![
            TrayCommand::Ping,
            TrayCommand::TriggerCapture,
            TrayCommand::OpenSettings,
            TrayCommand::ReloadSettings,
            TrayCommand::Quit,
        ];
        for cmd in &cmds {
            write_frame(&mut wire, cmd).unwrap();
        }
        let mut cursor = Cursor::new(wire);
        let mut decoded = Vec::new();
        while let Some(cmd) = read_frame_opt::<_, TrayCommand>(&mut cursor).unwrap() {
            decoded.push(cmd);
        }
        assert_eq!(decoded, cmds);

        let mut resp_wire = Vec::new();
        let resps = vec![
            TrayResponse::Ok,
            TrayResponse::Pong { pid: 4242 },
            TrayResponse::Error {
                message: "busy".to_string(),
            },
        ];
        for resp in &resps {
            write_frame(&mut resp_wire, resp).unwrap();
        }
        let mut resp_cursor = Cursor::new(resp_wire);
        let mut decoded_resps = Vec::new();
        while let Some(resp) = read_frame_opt::<_, TrayResponse>(&mut resp_cursor).unwrap() {
            decoded_resps.push(resp);
        }
        assert_eq!(decoded_resps, resps);
    }
}
