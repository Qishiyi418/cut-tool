//! Cloud VLM 1-click OCR escalation via OpenAI-compatible Vision Chat Completions.
//!
//! Respects per-endpoint [`ProxyMode`] (`Direct`, Windows registry `System`, or `Custom(url)`),
//! sends high-detail base64 PNG/JPEG image payloads, and extracts verbatim OCR transcriptions
//! preserving code, tables, and LaTeX math with zero extra commentary.

use std::borrow::Cow;
use std::io::Cursor;
use std::time::{Duration, Instant};

use cuttool_common::ipc::{OcrLine, OcrResult};
use cuttool_common::settings::{OpenAiCompatibleConfig, ProxyMode};
use image::ImageFormat;
use serde_json::{json, Value};
use tracing::debug;
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Registry::{
    RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ, REG_DWORD,
    REG_SZ, REG_VALUE_TYPE,
};
use windows_core::w;

use crate::error::OcrError;
use crate::postprocess::detect_language;

/// Crisp verbatim system prompt instructing Vision LLMs to return exact OCR transcription only.
const VLM_OCR_SYSTEM_PROMPT: &str = "You are a high-precision OCR transcription engine. Transcribe ALL visible text from the image verbatim, preserving exact spelling, symbols, original line breaks, code indentation, Markdown tables, and mathematical formulas (in LaTeX $...$ or $$...$$). Do NOT translate, explain, summarize, or wrap plain prose in commentary. Output ONLY the transcribed text.";

/// Sends an image to an OpenAI-compatible Vision Chat Completions endpoint for verbatim OCR.
pub async fn recognize_vlm(
    image_bytes: &[u8],
    config: &OpenAiCompatibleConfig,
) -> Result<OcrResult, OcrError> {
    let start = Instant::now();

    if image_bytes.is_empty() {
        return Err(OcrError::InvalidImage("image byte buffer is empty".into()));
    }

    let base_url = config.base_url.trim();
    if base_url.is_empty() {
        return Err(OcrError::VlmConfig("VLM base_url must not be empty".into()));
    }

    let model = config.model.trim();
    if model.is_empty() {
        return Err(OcrError::VlmConfig("VLM model must not be empty".into()));
    }

    let api_key = config.api_key.trim();
    if api_key.is_empty() && !is_loopback_url(base_url) {
        return Err(OcrError::VlmConfig(
            "VLM API key is required for non-local endpoints".into(),
        ));
    }

    let endpoint = build_chat_completions_url(base_url);
    let (mime, encoded_bytes) = prepare_vlm_image_bytes(image_bytes)?;
    let data_uri = format!("data:{mime};base64,{}", encode_base64(&encoded_bytes));

    let payload = json!({
        "model": model,
        "temperature": 0.0,
        "messages": [
            {
                "role": "system",
                "content": VLM_OCR_SYSTEM_PROMPT,
            },
            {
                "role": "user",
                "content": [
                    {
                        "type": "text",
                        "text": "Transcribe all visible text in this image verbatim."
                    },
                    {
                        "type": "image_url",
                        "image_url": {
                            "url": data_uri,
                            "detail": "high"
                        }
                    }
                ]
            }
        ]
    });

    debug!(endpoint = %endpoint, model = %model, "sending VLM OCR request");

    let mut last_err = None;
    let mut resp_opt = None;
    for attempt in 0..2usize {
        let client = build_http_client(&config.proxy_mode, &endpoint)?;
        let mut req = client.post(&endpoint).json(&payload);
        if !api_key.is_empty() {
            req = req.bearer_auth(api_key);
        }
        match req.send().await {
            Ok(r) => {
                resp_opt = Some(r);
                break;
            }
            Err(err) => {
                let retryable = err.is_connect() || err.is_request() || err.is_timeout();
                if retryable && attempt == 0 {
                    last_err = Some(err);
                    continue;
                }
                return Err(err.into());
            }
        }
    }
    let resp = match resp_opt {
        Some(r) => r,
        None => return Err(last_err.unwrap().into()),
    };
    let status = resp.status();
    let body_text = resp.text().await?;

    if !status.is_success() {
        let message = extract_api_error_message(&body_text).unwrap_or_else(|| {
            let trimmed = body_text.trim();
            if trimmed.is_empty() {
                status.to_string()
            } else {
                trimmed.chars().take(400).collect()
            }
        });
        return Err(OcrError::VlmApi {
            status: status.as_u16(),
            message,
        });
    }

    let parsed: Value = serde_json::from_str(&body_text)
        .map_err(|e| OcrError::VlmParse(format!("invalid JSON response: {e}")))?;

    let raw_content = extract_completion_text(&parsed)?;
    let text = normalize_vlm_output(&raw_content);

    let lines: Vec<OcrLine> = text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| OcrLine {
            text: l.to_string(),
            bbox: [0.0; 4],
            polygon: [[0.0; 2]; 4],
            confidence: 1.0,
        })
        .collect();

    let detected_lang = if text.is_empty() {
        None
    } else {
        Some(detect_language(&text))
    };

    Ok(OcrResult {
        text,
        lines,
        engine: format!("vlm:{model}"),
        latency_ms: start.elapsed().as_millis() as u64,
        detected_lang,
    })
}

/// Builds a [`reqwest::Client`] honoring [`ProxyMode`] (Direct, Windows System proxy, or Custom).
fn build_http_client(
    proxy_mode: &ProxyMode,
    target_url: &str,
) -> Result<reqwest::Client, OcrError> {
    let mut builder = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(60))
        .tcp_nodelay(true);

    match proxy_mode {
        ProxyMode::Direct => {
            builder = builder.no_proxy();
        }
        ProxyMode::Custom(raw_proxy) => {
            let trimmed = raw_proxy.trim();
            if trimmed.is_empty() {
                return Err(OcrError::VlmConfig(
                    "custom proxy mode selected but proxy URL is empty".into(),
                ));
            }
            let normalized = normalize_proxy_url(trimmed);
            let proxy = reqwest::Proxy::all(&normalized).map_err(|e| {
                OcrError::VlmConfig(format!("invalid custom proxy '{trimmed}': {e}"))
            })?;
            builder = builder.http1_only().no_proxy().proxy(proxy);
        }
        ProxyMode::System => {
            builder = builder.no_proxy();
            if !is_loopback_url(target_url) {
                if let Some(sys_proxy) = resolve_system_proxy() {
                    debug!(proxy = %sys_proxy, "applying Windows system proxy for VLM OCR");
                    let proxy = reqwest::Proxy::all(&sys_proxy).map_err(|e| {
                        OcrError::VlmConfig(format!("invalid system proxy '{sys_proxy}': {e}"))
                    })?;
                    builder = builder.http1_only().proxy(proxy);
                }
            }
        }
    }

    Ok(builder.build()?)
}

/// Resolves the active system proxy from Windows `Internet Settings` registry first,
/// falling back to standard proxy environment variables (`HTTPS_PROXY`, `HTTP_PROXY`, `ALL_PROXY`).
pub(crate) fn resolve_system_proxy() -> Option<String> {
    if let Some(reg_proxy) = read_windows_registry_proxy() {
        return Some(reg_proxy);
    }

    for var in [
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
        "ALL_PROXY",
        "all_proxy",
    ] {
        if let Ok(val) = std::env::var(var) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(normalize_proxy_url(trimmed));
            }
        }
    }

    None
}

/// RAII guard closing an opened Win32 registry key handle on drop.
struct RegKeyGuard(HKEY);

impl Drop for RegKeyGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

/// Reads `ProxyEnable` and `ProxyServer` from
/// `HKCU\Software\Microsoft\Windows\CurrentVersion\Internet Settings`.
fn read_windows_registry_proxy() -> Option<String> {
    let mut hkey = HKEY::default();
    let open_err = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings"),
            Some(0),
            KEY_READ,
            &mut hkey,
        )
    };
    if open_err != ERROR_SUCCESS {
        return None;
    }
    let _guard = RegKeyGuard(hkey);

    // Check ProxyEnable (REG_DWORD) == 1
    let mut val_type = REG_VALUE_TYPE::default();
    let mut proxy_enable: u32 = 0;
    let mut data_len: u32 = std::mem::size_of::<u32>() as u32;
    let enable_err = unsafe {
        RegQueryValueExW(
            hkey,
            w!("ProxyEnable"),
            None,
            Some(&mut val_type),
            Some((&mut proxy_enable as *mut u32).cast::<u8>()),
            Some(&mut data_len),
        )
    };
    if enable_err != ERROR_SUCCESS || val_type != REG_DWORD || proxy_enable == 0 {
        return None;
    }

    // Query ProxyServer (REG_SZ) byte size first
    let mut str_type = REG_VALUE_TYPE::default();
    let mut byte_len: u32 = 0;
    let size_err = unsafe {
        RegQueryValueExW(
            hkey,
            w!("ProxyServer"),
            None,
            Some(&mut str_type),
            None,
            Some(&mut byte_len),
        )
    };
    if size_err != ERROR_SUCCESS || str_type != REG_SZ || byte_len == 0 {
        return None;
    }

    let mut wide_buf = vec![0u16; (byte_len as usize).div_ceil(2)];
    let mut actual_len = (wide_buf.len() * 2) as u32;
    let read_err = unsafe {
        RegQueryValueExW(
            hkey,
            w!("ProxyServer"),
            None,
            Some(&mut str_type),
            Some(wide_buf.as_mut_ptr().cast::<u8>()),
            Some(&mut actual_len),
        )
    };
    if read_err != ERROR_SUCCESS || str_type != REG_SZ {
        return None;
    }

    let u16_len = (actual_len as usize / 2).min(wide_buf.len());
    let slice = &wide_buf[..u16_len];
    let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
    let raw_server = String::from_utf16_lossy(&slice[..end]);
    parse_windows_proxy_server(&raw_server)
}

/// Parses Windows `ProxyServer` registry strings such as:
/// - `"127.0.0.1:7897"` -> `"http://127.0.0.1:7897"`
/// - `"http=127.0.0.1:7897;https=127.0.0.1:7898"` -> `"http://127.0.0.1:7898"`
/// - `"socks=127.0.0.1:1080"` -> `"socks5://127.0.0.1:1080"`
pub(crate) fn parse_windows_proxy_server(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    if !trimmed.contains('=') {
        return Some(normalize_proxy_url(trimmed));
    }

    let mut https_entry: Option<&str> = None;
    let mut http_entry: Option<&str> = None;
    let mut socks_entry: Option<&str> = None;

    for part in trimmed.split(';') {
        let part = part.trim();
        let Some((scheme, addr)) = part.split_once('=') else {
            continue;
        };
        let addr = addr.trim();
        if addr.is_empty() {
            continue;
        }
        match scheme.trim().to_ascii_lowercase().as_str() {
            "https" => https_entry = Some(addr),
            "http" => http_entry = Some(addr),
            "socks" | "socks5" => socks_entry = Some(addr),
            _ => {}
        }
    }

    if let Some(addr) = https_entry.or(http_entry) {
        return Some(normalize_proxy_url(addr));
    }
    if let Some(addr) = socks_entry {
        if addr.contains("://") {
            return Some(addr.to_string());
        }
        return Some(format!("socks5://{addr}"));
    }

    None
}

fn normalize_proxy_url(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.contains("://") {
        trimmed.to_string()
    } else {
        format!("http://{trimmed}")
    }
}

fn is_loopback_url(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    let without_scheme = lower
        .strip_prefix("http://")
        .or_else(|| lower.strip_prefix("https://"))
        .unwrap_or(&lower);
    let host = without_scheme.split(['/', ':', '?']).next().unwrap_or("");
    matches!(host, "127.0.0.1" | "localhost" | "[::1]" | "::1")
}

/// Builds `{base_url}/chat/completions` cleanly without duplicating the suffix.
pub(crate) fn build_chat_completions_url(base_url: &str) -> String {
    let trimmed = base_url.trim().trim_end_matches('/');
    if trimmed.ends_with("/chat/completions") {
        trimmed.to_string()
    } else {
        format!("{trimmed}/chat/completions")
    }
}

/// Detects PNG/JPEG directly (zero re-encode) or transcodes BMP/other formats to PNG for VLM upload.
fn prepare_vlm_image_bytes(image_bytes: &[u8]) -> Result<(&'static str, Cow<'_, [u8]>), OcrError> {
    if image_bytes.len() >= 8
        && image_bytes[..8] == [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]
    {
        return Ok(("image/png", Cow::Borrowed(image_bytes)));
    }
    if image_bytes.len() >= 3 && image_bytes[..3] == [0xFF, 0xD8, 0xFF] {
        return Ok(("image/jpeg", Cow::Borrowed(image_bytes)));
    }

    let decoded = image::load_from_memory(image_bytes)?;
    let mut png_buf = Cursor::new(Vec::new());
    decoded.write_to(&mut png_buf, ImageFormat::Png)?;
    Ok(("image/png", Cow::Owned(png_buf.into_inner())))
}

/// Extracts `choices[0].message.content` (supports string content or array-of-text-parts content).
pub(crate) fn extract_completion_text(json_resp: &Value) -> Result<String, OcrError> {
    let content = json_resp
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .and_then(|choice| choice.get("message"))
        .and_then(|msg| msg.get("content"))
        .ok_or_else(|| {
            OcrError::VlmParse("VLM response missing choices[0].message.content".into())
        })?;

    if let Some(text) = content.as_str() {
        return Ok(text.to_string());
    }

    if let Some(parts) = content.as_array() {
        let mut combined = String::new();
        for part in parts {
            if let Some(t) = part.get("text").and_then(Value::as_str) {
                combined.push_str(t);
            }
        }
        if !combined.is_empty() {
            return Ok(combined);
        }
    }

    Err(OcrError::VlmParse(
        "VLM choices[0].message.content contained no text".into(),
    ))
}

fn extract_api_error_message(body: &str) -> Option<String> {
    let val: Value = serde_json::from_str(body).ok()?;
    val.get("error")
        .and_then(|e| e.get("message").or(Some(e)))
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| {
            val.get("message")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
}

fn normalize_vlm_output(raw: &str) -> String {
    let normalized_nl = raw.replace("\r\n", "\n").replace('\r', "\n");
    normalized_nl.trim_matches('\n').trim_end().to_string()
}

/// Zero-dependency RFC 4648 standard base64 encoder for image data URIs.
pub(crate) fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    if input.is_empty() {
        return String::new();
    }

    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    let mut chunks = input.chunks_exact(3);

    for chunk in &mut chunks {
        let n = ((chunk[0] as u32) << 16) | ((chunk[1] as u32) << 8) | (chunk[2] as u32);
        out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 6) & 0x3F) as usize] as char);
        out.push(TABLE[(n & 0x3F) as usize] as char);
    }

    let rem = chunks.remainder();
    match rem.len() {
        1 => {
            let n = (rem[0] as u32) << 16;
            out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
            out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
            out.push('=');
            out.push('=');
        }
        2 => {
            let n = ((rem[0] as u32) << 16) | ((rem[1] as u32) << 8);
            out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
            out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
            out.push(TABLE[((n >> 6) & 0x3F) as usize] as char);
            out.push('=');
        }
        _ => {}
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_windows_proxy_server_formats() {
        assert_eq!(
            parse_windows_proxy_server("127.0.0.1:7897"),
            Some("http://127.0.0.1:7897".to_string())
        );
        assert_eq!(
            parse_windows_proxy_server("http=127.0.0.1:7897;https=127.0.0.1:7898"),
            Some("http://127.0.0.1:7898".to_string())
        );
        assert_eq!(
            parse_windows_proxy_server("socks=127.0.0.1:1080"),
            Some("socks5://127.0.0.1:1080".to_string())
        );
        assert_eq!(parse_windows_proxy_server("   "), None);
    }

    #[test]
    fn normalizes_chat_completions_endpoint_url() {
        assert_eq!(
            build_chat_completions_url("https://dashscope.aliyuncs.com/compatible-mode/v1/"),
            "https://dashscope.aliyuncs.com/compatible-mode/v1/chat/completions"
        );
        assert_eq!(
            build_chat_completions_url("https://api.openai.com/v1/chat/completions"),
            "https://api.openai.com/v1/chat/completions"
        );
    }

    #[test]
    fn extracts_vlm_string_and_multipart_responses() {
        let str_resp = json!({
            "choices": [{
                "message": {
                    "content": "E = mc^2\n你好世界"
                }
            }]
        });
        assert_eq!(
            extract_completion_text(&str_resp).unwrap(),
            "E = mc^2\n你好世界"
        );

        let parts_resp = json!({
            "choices": [{
                "message": {
                    "content": [
                        { "type": "text", "text": "Line 1\n" },
                        { "type": "text", "text": "Line 2" }
                    ]
                }
            }]
        });
        assert_eq!(
            extract_completion_text(&parts_resp).unwrap(),
            "Line 1\nLine 2"
        );
    }

    #[test]
    fn encodes_rfc4648_base64_vectors() {
        assert_eq!(encode_base64(b""), "");
        assert_eq!(encode_base64(b"f"), "Zg==");
        assert_eq!(encode_base64(b"fo"), "Zm8=");
        assert_eq!(encode_base64(b"foo"), "Zm9v");
        assert_eq!(encode_base64(b"foobar"), "Zm9vYmFy");
    }
}
