//! Cloud streaming translation providers:
//! - OpenAI-compatible SSE streaming (`qwen-mt`, `deepseek`, `gemini`, `custom-openai`)
//! - DeepL Free/Pro (`:fx` auto-routing + native multi-line batch array)
//! - Tencent Cloud TMT v3 (TC3-HMAC-SHA256 signing + `TextTranslate` / `TextTranslateBatch`)

use chrono::{DateTime, Utc};
use cuttool_common::settings::{TranslateProviderConfig, TranslateProviderKind};
use futures_util::StreamExt;
use hmac::{Hmac, Mac};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, AUTHORIZATION, CONTENT_TYPE};
use reqwest::Response;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tracing::warn;

use crate::http_pool::HttpClientPool;
use crate::TranslateError;

type HmacSha256 = Hmac<Sha256>;

const TENCENT_TMT_SERVICE: &str = "tmt";
const TENCENT_TMT_DEFAULT_HOST: &str = "tmt.tencentcloudapi.com";
const TENCENT_TMT_VERSION: &str = "2018-03-21";
const TENCENT_TMT_DEFAULT_REGION: &str = "ap-beijing";

const DEEPL_FREE_ENDPOINT: &str = "https://api-free.deepl.com/v2/translate";
const DEEPL_PRO_ENDPOINT: &str = "https://api.deepl.com/v2/translate";

/// Translation result returned by cloud or local providers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloudTranslation {
    pub translated: String,
    pub lines: Option<Vec<String>>,
}

/// Parsed outcome of one Server-Sent Events line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SseAction {
    /// Non-empty incremental text token.
    Delta(String),
    /// Terminal `[DONE]` sentinel.
    Done,
    /// Empty keep-alive, comment, metadata event, or chunk without text content.
    Ignore,
}

/// Computed Tencent Cloud TC3-HMAC-SHA256 signature bundle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tc3Signature {
    pub authorization: String,
    pub timestamp: i64,
    pub date: String,
    pub credential_scope: String,
    pub signature: String,
}

/// Dispatches a cloud translation request with live streaming token callbacks.
pub async fn translate_cloud<F>(
    pool: &HttpClientPool,
    config: &TranslateProviderConfig,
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

    match config.kind {
        TranslateProviderKind::OpenAiCompatible => {
            translate_openai_compatible(
                pool,
                config,
                text,
                from,
                to,
                lines_for_inplace,
                &mut on_delta,
            )
            .await
        }
        TranslateProviderKind::DeepL => {
            translate_deepl(
                pool,
                config,
                text,
                from,
                to,
                lines_for_inplace,
                &mut on_delta,
            )
            .await
        }
        TranslateProviderKind::TencentTmt => {
            translate_tencent_tmt(
                pool,
                config,
                text,
                from,
                to,
                lines_for_inplace,
                &mut on_delta,
            )
            .await
        }
    }
}

/// Translates using any OpenAI-compatible `/chat/completions` SSE endpoint
/// (`qwen-mt`, `deepseek`, `gemini`, `custom-openai`).
async fn translate_openai_compatible<F>(
    pool: &HttpClientPool,
    config: &TranslateProviderConfig,
    text: &str,
    from: &str,
    to: &str,
    lines_for_inplace: Option<&[String]>,
    on_delta: &mut F,
) -> Result<CloudTranslation, TranslateError>
where
    F: FnMut(String, String) + Send,
{
    let api_key = config.api_key.trim();
    if api_key.is_empty() {
        return Err(TranslateError::AuthFailed(format!(
            "API key is empty for provider '{}'",
            config.display_name
        )));
    }

    let base_url = config.base_url.trim();
    if base_url.is_empty() {
        return Err(TranslateError::InvalidConfig(format!(
            "base_url is empty for provider '{}'",
            config.display_name
        )));
    }

    let model = config.model.trim();
    if model.is_empty() {
        return Err(TranslateError::InvalidConfig(format!(
            "model is empty for provider '{}'",
            config.display_name
        )));
    }

    let endpoint = openai_chat_completions_url(base_url);
    let headers = build_extra_headers(config)?;
    let disable_thinking = is_gemini_openai_endpoint(base_url, model);

    let mut body = if is_qwen_mt_model(model) {
        // DashScope qwen-mt-* models require a single user message with top-level `translation_options`.
        let user_content = match lines_for_inplace {
            Some(lines) => lines.join("\n"),
            None => text.to_string(),
        };
        json!({
            "model": model,
            "stream": true,
            "messages": [
                { "role": "user", "content": user_content }
            ],
            "translation_options": {
                "source_lang": qwen_mt_lang_name(from, true),
                "target_lang": qwen_mt_lang_name(to, false),
            }
        })
    } else if let Some(lines) = lines_for_inplace {
        let from_desc = language_english_name(from);
        let to_desc = language_english_name(to);
        let system_prompt = format!(
            "You are a precise translator for an in-place image overlay tool. \
             Translate each item in the input JSON string array from {from_desc} into {to_desc}. \
             Return ONLY a valid JSON array of strings with the EXACT SAME length ({}) and exact 1-to-1 order. \
             Preserve technical terms, code identifiers, numbers, and URLs. \
             Keep translations concise so they fit cleanly in visual boxes. \
             Do not wrap the output in markdown fences or add any explanation.",
            lines.len()
        );
        let user_json = serde_json::to_string(lines).map_err(|err| {
            TranslateError::ParseError(format!("failed to serialize inplace lines: {err}"))
        })?;
        json!({
            "model": model,
            "stream": true,
            "temperature": 0.1,
            "messages": [
                { "role": "system", "content": system_prompt },
                { "role": "user", "content": user_json }
            ]
        })
    } else {
        let from_desc = language_english_name(from);
        let to_desc = language_english_name(to);
        let system_prompt = format!(
            "You are a fast, accurate translator. Translate the user's text from {from_desc} into {to_desc}. \
             Preserve code blocks, inline code, technical identifiers, URLs, numbers, and original line breaks/formatting. \
             Output ONLY the translated text with no explanations, prefixes, or extra quotes."
        );
        json!({
            "model": model,
            "stream": true,
            "temperature": 0.2,
            "messages": [
                { "role": "system", "content": system_prompt },
                { "role": "user", "content": text }
            ]
        })
    };

    // Disable hidden chain-of-thought thinking tokens on Gemini 2.5/3.x translation calls
    // for dramatically faster TTFT; transparently retried without it if a model rejects it.
    if disable_thinking {
        if let Some(obj) = body.as_object_mut() {
            obj.insert("reasoning_effort".to_string(), json!("none"));
        }
    }

    let mut response =
        send_openai_post_with_retry(pool, config, &endpoint, api_key, &headers, &body).await?;

    let mut status = response.status();
    if status.as_u16() == 400 && disable_thinking {
        if let Some(obj) = body.as_object_mut() {
            obj.remove("reasoning_effort");
        }
        response =
            send_openai_post_with_retry(pool, config, &endpoint, api_key, &headers, &body).await?;
        status = response.status();
    }

    if !status.is_success() {
        let err_body = response.text().await.unwrap_or_default();
        return Err(map_http_error(&config.id, status.as_u16(), &err_body));
    }

    let raw_output = consume_openai_sse_stream(response, &config.id, on_delta).await?;

    if let Some(lines) = lines_for_inplace {
        let aligned = if is_qwen_mt_model(model) {
            let split: Vec<String> = raw_output
                .replace("\r\n", "\n")
                .split('\n')
                .map(|s| s.trim().to_string())
                .collect();
            enforce_exact_line_count(split, lines.len())
        } else {
            parse_aligned_lines(&raw_output, lines.len())
        };
        let joined = aligned.join("\n");
        Ok(CloudTranslation {
            translated: joined,
            lines: Some(aligned),
        })
    } else {
        Ok(CloudTranslation {
            translated: raw_output.trim().to_string(),
            lines: None,
        })
    }
}

fn is_gemini_openai_endpoint(base_url: &str, model: &str) -> bool {
    base_url
        .to_ascii_lowercase()
        .contains("generativelanguage.googleapis.com")
        || model.trim().to_ascii_lowercase().starts_with("gemini-")
}

/// Sends an OpenAI-compatible POST with up to 2 automatic retries on transient/stale-socket
/// transport errors, evicting the pooled client so retries always use a fresh TCP+TLS socket.
async fn send_openai_post_with_retry(
    pool: &HttpClientPool,
    config: &TranslateProviderConfig,
    endpoint: &str,
    api_key: &str,
    headers: &HeaderMap,
    body: &Value,
) -> Result<Response, TranslateError> {
    const MAX_ATTEMPTS: usize = 3;
    let mut last_err_detail = String::new();

    for attempt in 0..MAX_ATTEMPTS {
        let client = if attempt == 0 {
            pool.client_with_timeout(&config.proxy_mode, config.timeout_ms)?
        } else {
            if attempt >= 2 {
                tokio::time::sleep(std::time::Duration::from_millis(150)).await;
            }
            pool.fresh_client_with_timeout(&config.proxy_mode, config.timeout_ms)?
        };

        match client
            .post(endpoint)
            .header(AUTHORIZATION, format!("Bearer {api_key}"))
            .header(CONTENT_TYPE, "application/json")
            .headers(headers.clone())
            .json(body)
            .send()
            .await
        {
            Ok(resp) => return Ok(resp),
            Err(err) => {
                let detail = format_reqwest_error_chain(&err);
                let retryable =
                    err.is_connect() || err.is_request() || err.is_timeout() || err.is_body();
                if retryable && attempt + 1 < MAX_ATTEMPTS {
                    warn!(
                        provider = %config.id,
                        attempt = attempt + 1,
                        error = %detail,
                        "transient transport error sending translation request; retrying on fresh socket"
                    );
                    last_err_detail = detail;
                    continue;
                }
                return Err(TranslateError::Network(format!(
                    "request to '{}' ({endpoint}) failed: {detail}",
                    config.id
                )));
            }
        }
    }

    Err(TranslateError::Network(format!(
        "request to '{}' ({endpoint}) failed after retries: {last_err_detail}",
        config.id
    )))
}

fn format_reqwest_error_chain(err: &reqwest::Error) -> String {
    use std::error::Error as StdError;
    let mut parts = vec![err.to_string()];
    let mut current = err.source();
    while let Some(src) = current {
        let text = src.to_string();
        if !text.is_empty() && !parts.iter().any(|p| p == &text) {
            parts.push(text);
        }
        current = src.source();
    }
    parts.join(" -> ")
}

/// Translates using the DeepL v2 REST API with automatic Free (`:fx`) vs Pro endpoint routing.
async fn translate_deepl<F>(
    pool: &HttpClientPool,
    config: &TranslateProviderConfig,
    text: &str,
    from: &str,
    to: &str,
    lines_for_inplace: Option<&[String]>,
    on_delta: &mut F,
) -> Result<CloudTranslation, TranslateError>
where
    F: FnMut(String, String) + Send,
{
    let api_key = config.api_key.trim();
    if api_key.is_empty() {
        return Err(TranslateError::AuthFailed(
            "DeepL API key is empty".to_string(),
        ));
    }

    let endpoint = resolve_deepl_endpoint(&config.base_url, api_key);
    let client = pool.client_with_timeout(&config.proxy_mode, config.timeout_ms)?;
    let headers = build_extra_headers(config)?;

    #[derive(Serialize)]
    struct DeepLRequest<'a> {
        text: Vec<&'a str>,
        target_lang: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        source_lang: Option<String>,
    }

    #[derive(Deserialize)]
    struct DeepLItem {
        text: String,
    }

    #[derive(Deserialize)]
    struct DeepLResponse {
        translations: Vec<DeepLItem>,
    }

    let texts: Vec<&str> = match lines_for_inplace {
        Some(lines) => lines.iter().map(String::as_str).collect(),
        None => vec![text],
    };

    let req_body = DeepLRequest {
        text: texts,
        target_lang: deepl_target_lang(to),
        source_lang: deepl_source_lang(from),
    };

    let response = client
        .post(&endpoint)
        .header(AUTHORIZATION, format!("DeepL-Auth-Key {api_key}"))
        .header(CONTENT_TYPE, "application/json")
        .headers(headers)
        .json(&req_body)
        .send()
        .await
        .map_err(|err| TranslateError::Network(format!("DeepL request failed: {err}")))?;

    let status = response.status();
    if !status.is_success() {
        let err_body = response.text().await.unwrap_or_default();
        return Err(map_http_error(&config.id, status.as_u16(), &err_body));
    }

    let parsed: DeepLResponse = response.json().await.map_err(|err| {
        TranslateError::ParseError(format!("failed to decode DeepL response JSON: {err}"))
    })?;

    if let Some(expected_lines) = lines_for_inplace {
        let translated_lines: Vec<String> =
            parsed.translations.into_iter().map(|t| t.text).collect();
        let aligned = enforce_exact_line_count(translated_lines, expected_lines.len());
        let joined = aligned.join("\n");
        if !joined.is_empty() {
            on_delta(joined.clone(), joined.clone());
        }
        Ok(CloudTranslation {
            translated: joined,
            lines: Some(aligned),
        })
    } else {
        let translated = parsed
            .translations
            .into_iter()
            .map(|t| t.text)
            .collect::<Vec<_>>()
            .join("\n");
        if !translated.is_empty() {
            on_delta(translated.clone(), translated.clone());
        }
        Ok(CloudTranslation {
            translated,
            lines: None,
        })
    }
}

/// Translates using Tencent Cloud TMT v3 (`TextTranslate` / `TextTranslateBatch`)
/// signed with full TC3-HMAC-SHA256 authentication.
async fn translate_tencent_tmt<F>(
    pool: &HttpClientPool,
    config: &TranslateProviderConfig,
    text: &str,
    from: &str,
    to: &str,
    lines_for_inplace: Option<&[String]>,
    on_delta: &mut F,
) -> Result<CloudTranslation, TranslateError>
where
    F: FnMut(String, String) + Send,
{
    let (secret_id, secret_key) = parse_tencent_credentials(config)?;
    let region = if config.region.trim().is_empty() {
        TENCENT_TMT_DEFAULT_REGION
    } else {
        config.region.trim()
    };

    let endpoint = if config.base_url.trim().is_empty() {
        format!("https://{TENCENT_TMT_DEFAULT_HOST}")
    } else {
        config.base_url.trim().trim_end_matches('/').to_string()
    };
    let host = extract_url_host(&endpoint).unwrap_or(TENCENT_TMT_DEFAULT_HOST);

    let client = pool.client_with_timeout(&config.proxy_mode, config.timeout_ms)?;
    let extra_headers = build_extra_headers(config)?;
    let target = tencent_tmt_lang(to, false);

    if let Some(lines) = lines_for_inplace {
        let source = tencent_tmt_lang(from, true);
        let first_res = send_tencent_tmt_request(
            &client,
            &endpoint,
            host,
            region,
            &secret_id,
            &secret_key,
            "TextTranslateBatch",
            &json!({
                "Source": source,
                "Target": target,
                "ProjectId": 0,
                "SourceTextList": lines,
            }),
            &extra_headers,
        )
        .await;

        let resp_val = match first_res {
            Ok(val) => val,
            Err(err) if source == "auto" && matches!(err, TranslateError::ProviderError { .. }) => {
                // Some Tencent TMT batch plans require an explicit Source language instead of "auto".
                let inferred = infer_source_lang_for_tmt(lines);
                send_tencent_tmt_request(
                    &client,
                    &endpoint,
                    host,
                    region,
                    &secret_id,
                    &secret_key,
                    "TextTranslateBatch",
                    &json!({
                        "Source": inferred,
                        "Target": target,
                        "ProjectId": 0,
                        "SourceTextList": lines,
                    }),
                    &extra_headers,
                )
                .await?
            }
            Err(err) => return Err(err),
        };

        let target_list = resp_val
            .get("Response")
            .and_then(|r| r.get("TargetTextList"))
            .and_then(Value::as_array)
            .ok_or_else(|| {
                TranslateError::ParseError(
                    "Tencent TMT TextTranslateBatch response missing TargetTextList".to_string(),
                )
            })?
            .iter()
            .map(|item| item.as_str().unwrap_or_default().to_string())
            .collect::<Vec<_>>();

        let aligned = enforce_exact_line_count(target_list, lines.len());
        let joined = aligned.join("\n");
        if !joined.is_empty() {
            on_delta(joined.clone(), joined.clone());
        }

        Ok(CloudTranslation {
            translated: joined,
            lines: Some(aligned),
        })
    } else {
        let source = tencent_tmt_lang(from, true);
        let resp_val = send_tencent_tmt_request(
            &client,
            &endpoint,
            host,
            region,
            &secret_id,
            &secret_key,
            "TextTranslate",
            &json!({
                "SourceText": text,
                "Source": source,
                "Target": target,
                "ProjectId": 0,
            }),
            &extra_headers,
        )
        .await?;

        let target_text = resp_val
            .get("Response")
            .and_then(|r| r.get("TargetText"))
            .and_then(Value::as_str)
            .ok_or_else(|| {
                TranslateError::ParseError(
                    "Tencent TMT TextTranslate response missing TargetText".to_string(),
                )
            })?
            .to_string();

        if !target_text.is_empty() {
            on_delta(target_text.clone(), target_text.clone());
        }

        Ok(CloudTranslation {
            translated: target_text,
            lines: None,
        })
    }
}

#[allow(clippy::too_many_arguments)]
async fn send_tencent_tmt_request(
    client: &reqwest::Client,
    endpoint: &str,
    host: &str,
    region: &str,
    secret_id: &str,
    secret_key: &str,
    action: &str,
    payload_value: &Value,
    extra_headers: &HeaderMap,
) -> Result<Value, TranslateError> {
    let payload = serde_json::to_string(payload_value).map_err(|err| {
        TranslateError::ParseError(format!("failed to serialize Tencent TMT request: {err}"))
    })?;
    let timestamp = Utc::now().timestamp();
    let sig = sign_tencent_tc3(
        secret_id,
        secret_key,
        TENCENT_TMT_SERVICE,
        host,
        action,
        &payload,
        timestamp,
    );

    let response = client
        .post(endpoint)
        .header(AUTHORIZATION, sig.authorization)
        .header(CONTENT_TYPE, "application/json; charset=utf-8")
        .header("X-TC-Action", action)
        .header("X-TC-Version", TENCENT_TMT_VERSION)
        .header("X-TC-Timestamp", sig.timestamp.to_string())
        .header("X-TC-Region", region)
        .headers(extra_headers.clone())
        .body(payload)
        .send()
        .await
        .map_err(|err| TranslateError::Network(format!("Tencent TMT request failed: {err}")))?;

    let status = response.status();
    let body_text = response.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(map_http_error("tencent-tmt", status.as_u16(), &body_text));
    }

    let val: Value = serde_json::from_str(&body_text).map_err(|err| {
        TranslateError::ParseError(format!("invalid Tencent TMT JSON response: {err}"))
    })?;

    if let Some(err_obj) = val.get("Response").and_then(|r| r.get("Error")) {
        let code = err_obj
            .get("Code")
            .and_then(Value::as_str)
            .unwrap_or("UnknownError");
        let msg = err_obj
            .get("Message")
            .and_then(Value::as_str)
            .unwrap_or("Tencent TMT returned an error");
        if code.starts_with("AuthFailure") {
            return Err(TranslateError::AuthFailed(format!(
                "Tencent TMT {code}: {msg}"
            )));
        }
        return Err(TranslateError::ProviderError {
            provider: "tencent-tmt".to_string(),
            status: status.as_u16(),
            message: format!("{code}: {msg}"),
        });
    }

    Ok(val)
}

/// Consumes an OpenAI-compatible SSE streaming response (with UTF-8 boundary buffering
/// and non-streaming JSON fallback), invoking `on_delta(delta, accumulated)` on every token.
pub async fn consume_openai_sse_stream<F>(
    response: Response,
    provider_label: &str,
    on_delta: &mut F,
) -> Result<String, TranslateError>
where
    F: FnMut(String, String) + Send,
{
    let is_plain_json = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(|ct| {
            let lower = ct.to_ascii_lowercase();
            lower.contains("application/json") && !lower.contains("text/event-stream")
        })
        .unwrap_or(false);

    if is_plain_json {
        let body = response.text().await.map_err(|err| {
            TranslateError::Network(format!("failed reading '{provider_label}' response: {err}"))
        })?;
        let text = extract_non_stream_openai_content(&body, provider_label)?;
        if !text.is_empty() {
            on_delta(text.clone(), text.clone());
        }
        return Ok(text);
    }

    let mut accumulated = String::new();
    let mut line_buf: Vec<u8> = Vec::with_capacity(4096);
    let mut stream = response.bytes_stream();
    let mut finished = false;

    while let Some(chunk_res) = stream.next().await {
        let chunk = chunk_res.map_err(|err| {
            TranslateError::Network(format!("stream read failed for '{provider_label}': {err}"))
        })?;

        for &byte in chunk.as_ref() {
            if byte == b'\n' {
                if let Some(&b'\r') = line_buf.last() {
                    line_buf.pop();
                }
                let line = std::str::from_utf8(&line_buf)
                    .map(std::borrow::Cow::Borrowed)
                    .unwrap_or_else(|_| String::from_utf8_lossy(&line_buf));

                match parse_sse_data_line(&line)? {
                    SseAction::Delta(delta) => {
                        accumulated.push_str(&delta);
                        on_delta(delta, accumulated.clone());
                    }
                    SseAction::Done => {
                        finished = true;
                        line_buf.clear();
                        break;
                    }
                    SseAction::Ignore => {}
                }
                line_buf.clear();
            } else {
                line_buf.push(byte);
            }
        }

        if finished {
            break;
        }
    }

    // Flush any trailing line without a final newline.
    if !finished && !line_buf.is_empty() {
        if let Some(&b'\r') = line_buf.last() {
            line_buf.pop();
        }
        let line = std::str::from_utf8(&line_buf)
            .map(std::borrow::Cow::Borrowed)
            .unwrap_or_else(|_| String::from_utf8_lossy(&line_buf));
        if let SseAction::Delta(delta) = parse_sse_data_line(&line)? {
            accumulated.push_str(&delta);
            on_delta(delta, accumulated.clone());
        }
    }

    Ok(accumulated)
}

/// Parses a single SSE line (`data: {...}` or `data: [DONE]`) into a [`SseAction`].
pub fn parse_sse_data_line(line: &str) -> Result<SseAction, TranslateError> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with(':') {
        return Ok(SseAction::Ignore);
    }

    let Some(rest) = trimmed.strip_prefix("data:") else {
        return Ok(SseAction::Ignore);
    };
    let payload = rest.trim();
    if payload.is_empty() {
        return Ok(SseAction::Ignore);
    }
    if payload == "[DONE]" {
        return Ok(SseAction::Done);
    }

    let val: Value = serde_json::from_str(payload).map_err(|err| {
        TranslateError::ParseError(format!("malformed SSE JSON chunk '{payload}': {err}"))
    })?;

    if let Some(err_obj) = val.get("error") {
        let msg = err_obj
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("streaming provider returned an error");
        return Err(TranslateError::ProviderError {
            provider: "openai-compatible".to_string(),
            status: 500,
            message: msg.to_string(),
        });
    }

    if let Some(choice) = val
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
    {
        if let Some(content) = choice
            .get("delta")
            .and_then(|d| d.get("content"))
            .and_then(Value::as_str)
        {
            if !content.is_empty() {
                return Ok(SseAction::Delta(content.to_string()));
            }
        }
        // Some non-standard gateways put full text in `message.content` or `text`.
        if let Some(content) = choice
            .get("message")
            .and_then(|m| m.get("content"))
            .and_then(Value::as_str)
        {
            if !content.is_empty() {
                return Ok(SseAction::Delta(content.to_string()));
            }
        }
    }

    Ok(SseAction::Ignore)
}

fn extract_non_stream_openai_content(
    body: &str,
    provider_label: &str,
) -> Result<String, TranslateError> {
    let val: Value = serde_json::from_str(body).map_err(|err| {
        TranslateError::ParseError(format!("invalid JSON from '{provider_label}': {err}"))
    })?;

    if let Some(err_obj) = val.get("error") {
        let msg = err_obj
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("provider returned an error");
        return Err(TranslateError::ProviderError {
            provider: provider_label.to_string(),
            status: 500,
            message: msg.to_string(),
        });
    }

    val.get("choices")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .and_then(|c| c.get("message"))
        .and_then(|m| m.get("content"))
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| {
            TranslateError::ParseError(format!(
                "response from '{provider_label}' missing choices[0].message.content"
            ))
        })
}

/// Parses an LLM in-place line-aligned translation response (JSON array, JSON object wrapper,
/// markdown-fenced JSON, or numbered-line fallback) and guarantees exact length `expected_len`.
pub fn parse_aligned_lines(raw: &str, expected_len: usize) -> Vec<String> {
    if expected_len == 0 {
        return Vec::new();
    }

    let cleaned = strip_markdown_fences(raw);

    // 1. Direct JSON parse (array or object wrapper).
    if let Some(parsed) = try_parse_json_lines(&cleaned) {
        return enforce_exact_line_count(parsed, expected_len);
    }

    // 2. Extract embedded JSON array `[...]` if the model emitted extra prose.
    if let (Some(start), Some(end)) = (cleaned.find('['), cleaned.rfind(']')) {
        if start < end {
            if let Some(parsed) = try_parse_json_lines(&cleaned[start..=end]) {
                return enforce_exact_line_count(parsed, expected_len);
            }
        }
    }

    // 3. Extract embedded JSON object `{...}`.
    if let (Some(start), Some(end)) = (cleaned.find('{'), cleaned.rfind('}')) {
        if start < end {
            if let Some(parsed) = try_parse_json_lines(&cleaned[start..=end]) {
                return enforce_exact_line_count(parsed, expected_len);
            }
        }
    }

    // 4. Numbered-line fallback (e.g. "1. 你好", "[2] 世界", "3) 测试").
    let numbered = parse_numbered_lines(&cleaned);
    if !numbered.is_empty() {
        return enforce_exact_line_count(numbered, expected_len);
    }

    // 5. Raw line split fallback.
    let raw_lines: Vec<String> = cleaned
        .replace("\r\n", "\n")
        .split('\n')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    enforce_exact_line_count(raw_lines, expected_len)
}

fn strip_markdown_fences(raw: &str) -> String {
    let trimmed = raw.trim();
    if !trimmed.starts_with("```") {
        return trimmed.to_string();
    }
    let after_open = match trimmed.find('\n') {
        Some(idx) => &trimmed[idx + 1..],
        None => return trimmed.trim_matches('`').trim().to_string(),
    };
    let without_close = match after_open.rfind("```") {
        Some(idx) => &after_open[..idx],
        None => after_open,
    };
    without_close.trim().to_string()
}

fn try_parse_json_lines(candidate: &str) -> Option<Vec<String>> {
    let value: Value = serde_json::from_str(candidate).ok()?;
    match value {
        Value::Array(items) => Some(items.into_iter().map(json_value_to_line).collect()),
        Value::Object(map) => {
            for key in ["translations", "lines", "items", "results", "data"] {
                if let Some(Value::Array(items)) = map.get(key) {
                    return Some(items.iter().cloned().map(json_value_to_line).collect());
                }
            }
            // Support indexed maps like {"0": "...", "1": "..."} or {"1": "...", "2": "..."}.
            let mut indexed: Vec<(i64, String)> = Vec::with_capacity(map.len());
            let mut all_numeric = !map.is_empty();
            for (k, v) in &map {
                match k.trim().parse::<i64>() {
                    Ok(idx) => indexed.push((idx, json_value_to_line(v.clone()))),
                    Err(_) => {
                        all_numeric = false;
                        break;
                    }
                }
            }
            if all_numeric {
                indexed.sort_by_key(|(idx, _)| *idx);
                return Some(indexed.into_iter().map(|(_, s)| s).collect());
            }
            // Fallback: sole array field inside the object.
            let mut arrays = map.values().filter_map(|v| v.as_array());
            if let (Some(first), None) = (arrays.next(), arrays.next()) {
                return Some(first.iter().cloned().map(json_value_to_line).collect());
            }
            None
        }
        _ => None,
    }
}

fn json_value_to_line(value: Value) -> String {
    match value {
        Value::String(s) => s,
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn parse_numbered_lines(text: &str) -> Vec<String> {
    let mut parsed = Vec::new();
    let mut matched_count = 0usize;

    for raw_line in text.replace("\r\n", "\n").lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(stripped) = strip_number_prefix(line) {
            matched_count += 1;
            parsed.push(stripped.to_string());
        } else if !parsed.is_empty() {
            // Continuation line belonging to the previous numbered entry.
            if let Some(last) = parsed.last_mut() {
                last.push(' ');
                last.push_str(line);
            }
        }
    }

    if matched_count >= 1 {
        parsed
    } else {
        Vec::new()
    }
}

fn strip_number_prefix(line: &str) -> Option<&str> {
    // Handle "[1] text"
    if let Some(after_open) = line.strip_prefix('[') {
        if let Some((digits, rest)) = after_open.split_once(']') {
            if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
                return Some(rest.trim_start_matches([':', '.', ' ', '\t', '：']));
            }
        }
    }

    // Handle "1. text", "1) text", "1: text", "1、text", "1：text"
    let digit_len = line.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digit_len == 0 {
        return None;
    }
    let rest = &line[digit_len..];
    for delim in [".", ")", ":", "、", "："] {
        if let Some(after_delim) = rest.strip_prefix(delim) {
            return Some(after_delim.trim());
        }
    }
    None
}

/// Guarantees that `lines.len() == expected_len` for safe 1-to-1 In-Place Image Overlay mapping.
pub fn enforce_exact_line_count(mut lines: Vec<String>, expected_len: usize) -> Vec<String> {
    if expected_len == 0 {
        return Vec::new();
    }

    if lines.len() == 1 && expected_len > 1 && lines[0].contains('\n') {
        lines = lines[0]
            .replace("\r\n", "\n")
            .split('\n')
            .map(|s| s.trim().to_string())
            .collect();
    }

    while lines.len() > expected_len && lines.last().is_some_and(|s| s.trim().is_empty()) {
        lines.pop();
    }

    if lines.len() > expected_len {
        let tail = lines.split_off(expected_len);
        if let Some(last) = lines.last_mut() {
            for extra in tail {
                let trimmed = extra.trim();
                if !trimmed.is_empty() {
                    if !last.is_empty() {
                        last.push(' ');
                    }
                    last.push_str(trimmed);
                }
            }
        }
    }

    while lines.len() < expected_len {
        lines.push(String::new());
    }

    lines
}

/// Computes the full Tencent Cloud TC3-HMAC-SHA256 `Authorization` header and signature metadata.
pub fn sign_tencent_tc3(
    secret_id: &str,
    secret_key: &str,
    service: &str,
    host: &str,
    action: &str,
    payload: &str,
    timestamp: i64,
) -> Tc3Signature {
    let date = DateTime::<Utc>::from_timestamp(timestamp, 0)
        .unwrap_or_else(Utc::now)
        .format("%Y-%m-%d")
        .to_string();

    let content_type = "application/json; charset=utf-8";
    let canonical_headers = format!(
        "content-type:{content_type}\nhost:{host}\nx-tc-action:{}\n",
        action.to_ascii_lowercase()
    );
    let signed_headers = "content-type;host;x-tc-action";
    let hashed_payload = sha256_hex(payload.as_bytes());
    let canonical_request =
        format!("POST\n/\n\n{canonical_headers}\n{signed_headers}\n{hashed_payload}");

    let credential_scope = format!("{date}/{service}/tc3_request");
    let hashed_canonical_request = sha256_hex(canonical_request.as_bytes());
    let string_to_sign =
        format!("TC3-HMAC-SHA256\n{timestamp}\n{credential_scope}\n{hashed_canonical_request}");

    let secret_date = hmac_sha256(format!("TC3{secret_key}").as_bytes(), date.as_bytes());
    let secret_service = hmac_sha256(&secret_date, service.as_bytes());
    let secret_signing = hmac_sha256(&secret_service, b"tc3_request");
    let signature = hex::encode(hmac_sha256(&secret_signing, string_to_sign.as_bytes()));

    let authorization = format!(
        "TC3-HMAC-SHA256 Credential={secret_id}/{credential_scope}, SignedHeaders={signed_headers}, Signature={signature}"
    );

    Tc3Signature {
        authorization,
        timestamp,
        date,
        credential_scope,
        signature,
    }
}

/// Extracts Tencent Cloud `(SecretId, SecretKey)` from either separate `api_key`/`api_secret`
/// fields or a combined `SecretId:SecretKey` / `SecretId|SecretKey` string in `api_key`.
pub fn parse_tencent_credentials(
    config: &TranslateProviderConfig,
) -> Result<(String, String), TranslateError> {
    let key = config.api_key.trim();
    let secret = config.api_secret.trim();

    if !key.is_empty() && !secret.is_empty() {
        return Ok((key.to_string(), secret.to_string()));
    }

    if let Some((id, sk)) = key.split_once(':').or_else(|| key.split_once('|')) {
        let id = id.trim();
        let sk = sk.trim();
        if !id.is_empty() && !sk.is_empty() {
            return Ok((id.to_string(), sk.to_string()));
        }
    }

    Err(TranslateError::AuthFailed(
        "Tencent Cloud TMT requires SecretId and SecretKey (either `SecretId:SecretKey` or `SecretId|SecretKey` in api_key, or separate api_key + api_secret)".to_string(),
    ))
}

/// Routes DeepL `:fx` free keys to `api-free.deepl.com` and paid keys to `api.deepl.com`,
/// while preserving any custom non-DeepL mirror URL configured by the user.
pub fn resolve_deepl_endpoint(base_url: &str, api_key: &str) -> String {
    let trimmed = base_url.trim();
    let is_default_host = trimmed.is_empty()
        || trimmed.contains("api-free.deepl.com")
        || trimmed.contains("api.deepl.com");

    if is_default_host {
        if api_key.trim().ends_with(":fx") {
            DEEPL_FREE_ENDPOINT.to_string()
        } else {
            DEEPL_PRO_ENDPOINT.to_string()
        }
    } else {
        let clean = trimmed.trim_end_matches('/');
        if clean.ends_with("/translate") {
            clean.to_string()
        } else {
            format!("{clean}/v2/translate")
        }
    }
}

/// Maps CutTool language codes to DeepL `target_lang` codes.
pub fn deepl_target_lang(code: &str) -> String {
    match code.trim().to_ascii_lowercase().as_str() {
        "zh" | "zh-cn" | "zh-hans" => "ZH-HANS".to_string(),
        "zh-tw" | "zh-hk" | "zh-hant" => "ZH-HANT".to_string(),
        "en" => "EN".to_string(),
        "en-us" => "EN-US".to_string(),
        "en-gb" => "EN-GB".to_string(),
        "ja" | "jp" => "JA".to_string(),
        "ko" | "kr" => "KO".to_string(),
        "fr" => "FR".to_string(),
        "de" => "DE".to_string(),
        "es" => "ES".to_string(),
        "ru" => "RU".to_string(),
        "pt" | "pt-pt" => "PT-PT".to_string(),
        "pt-br" => "PT-BR".to_string(),
        "it" => "IT".to_string(),
        "ar" => "AR".to_string(),
        other => other.to_ascii_uppercase(),
    }
}

/// Maps CutTool language codes to DeepL `source_lang` codes (`None` for `"auto"`).
pub fn deepl_source_lang(code: &str) -> Option<String> {
    let norm = code.trim().to_ascii_lowercase();
    if norm.is_empty() || norm == "auto" {
        return None;
    }
    let mapped = match norm.as_str() {
        "zh" | "zh-cn" | "zh-hans" | "zh-tw" | "zh-hk" | "zh-hant" => "ZH",
        "en" | "en-us" | "en-gb" => "EN",
        "ja" | "jp" => "JA",
        "ko" | "kr" => "KO",
        "fr" => "FR",
        "de" => "DE",
        "es" => "ES",
        "ru" => "RU",
        "pt" | "pt-pt" | "pt-br" => "PT",
        "it" => "IT",
        "ar" => "AR",
        other => return Some(other.to_ascii_uppercase()),
    };
    Some(mapped.to_string())
}

fn tencent_tmt_lang(code: &str, allow_auto: bool) -> String {
    let norm = code.trim().to_ascii_lowercase();
    if norm.is_empty() || norm == "auto" {
        return if allow_auto {
            "auto".to_string()
        } else {
            "zh".to_string()
        };
    }
    match norm.as_str() {
        "zh" | "zh-cn" | "zh-hans" => "zh".to_string(),
        "zh-tw" | "zh-hk" | "zh-hant" => "zh-TW".to_string(),
        "en" | "en-us" | "en-gb" => "en".to_string(),
        "ja" | "jp" => "ja".to_string(),
        "ko" | "kr" => "ko".to_string(),
        "fr" => "fr".to_string(),
        "de" => "de".to_string(),
        "es" => "es".to_string(),
        "ru" => "ru".to_string(),
        "pt" | "pt-pt" | "pt-br" => "pt".to_string(),
        "it" => "it".to_string(),
        "ar" => "ar".to_string(),
        "th" => "th".to_string(),
        "vi" => "vi".to_string(),
        other => other.to_string(),
    }
}

fn infer_source_lang_for_tmt(lines: &[String]) -> &'static str {
    let mut han = 0usize;
    let mut kana = 0usize;
    let mut hangul = 0usize;
    let mut latin = 0usize;

    for line in lines {
        for ch in line.chars() {
            match ch as u32 {
                0x3040..=0x30FF | 0x31F0..=0x31FF => kana += 1,
                0xAC00..=0xD7AF | 0x1100..=0x11FF => hangul += 1,
                0x4E00..=0x9FFF | 0x3400..=0x4DBF => han += 1,
                0x0041..=0x005A | 0x0061..=0x007A => latin += 1,
                _ => {}
            }
        }
    }

    if kana > 0 {
        "ja"
    } else if hangul > han && hangul > latin {
        "ko"
    } else if han >= latin && han > 0 {
        "zh"
    } else {
        "en"
    }
}

fn is_qwen_mt_model(model: &str) -> bool {
    model.trim().to_ascii_lowercase().starts_with("qwen-mt")
}

fn qwen_mt_lang_name(code: &str, allow_auto: bool) -> String {
    let norm = code.trim().to_ascii_lowercase();
    if norm.is_empty() || norm == "auto" {
        return if allow_auto {
            "auto".to_string()
        } else {
            "Chinese".to_string()
        };
    }
    language_english_name(code)
}

/// Converts a BCP-47 / short language code into a clear English display name for LLM prompts.
pub fn language_english_name(code: &str) -> String {
    match code.trim().to_ascii_lowercase().as_str() {
        "" | "auto" => "the detected source language".to_string(),
        "zh" | "zh-cn" | "zh-hans" => "Simplified Chinese".to_string(),
        "zh-tw" | "zh-hk" | "zh-hant" => "Traditional Chinese".to_string(),
        "en" | "en-us" | "en-gb" => "English".to_string(),
        "ja" | "jp" => "Japanese".to_string(),
        "ko" | "kr" => "Korean".to_string(),
        "fr" => "French".to_string(),
        "de" => "German".to_string(),
        "es" => "Spanish".to_string(),
        "ru" => "Russian".to_string(),
        "pt" | "pt-pt" | "pt-br" => "Portuguese".to_string(),
        "it" => "Italian".to_string(),
        "ar" => "Arabic".to_string(),
        "th" => "Thai".to_string(),
        "vi" => "Vietnamese".to_string(),
        other => other.to_string(),
    }
}

fn openai_chat_completions_url(base_url: &str) -> String {
    let trimmed = base_url.trim().trim_end_matches('/');
    if trimmed.ends_with("/chat/completions") {
        trimmed.to_string()
    } else {
        format!("{trimmed}/chat/completions")
    }
}

fn build_extra_headers(config: &TranslateProviderConfig) -> Result<HeaderMap, TranslateError> {
    let mut map = HeaderMap::new();
    for (k, v) in &config.extra_headers {
        let name = match HeaderName::from_bytes(k.trim().as_bytes()) {
            Ok(name) => name,
            Err(err) => {
                warn!(header = %k, error = %err, "skipping invalid custom header name");
                continue;
            }
        };
        let value = match HeaderValue::from_str(v.trim()) {
            Ok(val) => val,
            Err(err) => {
                warn!(header = %k, error = %err, "skipping invalid custom header value");
                continue;
            }
        };
        map.insert(name, value);
    }
    Ok(map)
}

fn extract_url_host(url: &str) -> Option<&str> {
    let without_scheme = url.split_once("://").map(|(_, rest)| rest).unwrap_or(url);
    let authority = without_scheme.split('/').next()?;
    let host = authority.split(':').next()?;
    if host.is_empty() {
        None
    } else {
        Some(host)
    }
}

fn map_http_error(provider: &str, status: u16, body: &str) -> TranslateError {
    let detail = extract_error_detail(body);
    if status == 401 || status == 403 {
        return TranslateError::AuthFailed(format!(
            "provider '{provider}' rejected credentials (HTTP {status}): {detail}"
        ));
    }
    TranslateError::ProviderError {
        provider: provider.to_string(),
        status,
        message: detail,
    }
}

fn extract_error_detail(body: &str) -> String {
    if let Ok(val) = serde_json::from_str::<Value>(body) {
        if let Some(msg) = val
            .get("error")
            .and_then(|e| e.get("message"))
            .and_then(Value::as_str)
        {
            return msg.to_string();
        }
        if let Some(msg) = val.get("message").and_then(Value::as_str) {
            return msg.to_string();
        }
    }
    let trimmed = body.trim();
    if trimmed.is_empty() {
        "empty error response".to_string()
    } else if trimmed.chars().count() > 280 {
        let truncated: String = trimmed.chars().take(280).collect();
        format!("{truncated}...")
    } else {
        trimmed.to_string()
    }
}

fn sha256_hex(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC-SHA256 accepts any key length");
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;
    use cuttool_common::settings::ProxyMode;
    use std::collections::BTreeMap;

    #[test]
    fn parses_openai_sse_chunks_done_and_ignores_comments() {
        assert_eq!(parse_sse_data_line("").unwrap(), SseAction::Ignore);
        assert_eq!(
            parse_sse_data_line(": keep-alive").unwrap(),
            SseAction::Ignore
        );
        assert_eq!(
            parse_sse_data_line("event: message").unwrap(),
            SseAction::Ignore
        );
        assert_eq!(
            parse_sse_data_line("data: [DONE]").unwrap(),
            SseAction::Done
        );

        let chunk = r#"data: {"id":"1","choices":[{"index":0,"delta":{"content":"你好"}}]}"#;
        assert_eq!(
            parse_sse_data_line(chunk).unwrap(),
            SseAction::Delta("你好".to_string())
        );

        let no_space = r#"data:{"choices":[{"delta":{"content":"世界"}}]}"#;
        assert_eq!(
            parse_sse_data_line(no_space).unwrap(),
            SseAction::Delta("世界".to_string())
        );

        let role_only = r#"data: {"choices":[{"delta":{"role":"assistant"}}]}"#;
        assert_eq!(parse_sse_data_line(role_only).unwrap(), SseAction::Ignore);

        let err_chunk = r#"data: {"error":{"message":"rate limit"}}"#;
        assert!(matches!(
            parse_sse_data_line(err_chunk),
            Err(TranslateError::ProviderError { .. })
        ));
    }

    #[test]
    fn parses_aligned_json_fenced_object_and_numbered_fallbacks() {
        // Pure JSON array
        assert_eq!(
            parse_aligned_lines(r#"["你好", "世界"]"#, 2),
            vec!["你好", "世界"]
        );

        // Markdown-fenced JSON array
        let fenced = "```json\n[\"第一行\", \"第二行\", \"第三行\"]\n```";
        assert_eq!(
            parse_aligned_lines(fenced, 3),
            vec!["第一行", "第二行", "第三行"]
        );

        // Embedded JSON array with chatter
        let chatter = "Here is the translation:\n[\"保存\", \"取消\"]\nDone.";
        assert_eq!(parse_aligned_lines(chatter, 2), vec!["保存", "取消"]);

        // Object wrapper
        let wrapped = r#"{"translations": ["打开", "关闭"]}"#;
        assert_eq!(parse_aligned_lines(wrapped, 2), vec!["打开", "关闭"]);

        // Numbered list fallback
        let numbered = "1. 截图工具\n2. 识别文字\n3. 实时翻译";
        assert_eq!(
            parse_aligned_lines(numbered, 3),
            vec!["截图工具", "识别文字", "实时翻译"]
        );

        // Length mismatch safety: always matches expected_len
        assert_eq!(
            parse_aligned_lines(r#"["一", "二", "三"]"#, 2),
            vec!["一", "二 三"]
        );
        assert_eq!(parse_aligned_lines(r#"["唯一"]"#, 3), vec!["唯一", "", ""]);
    }

    #[test]
    fn routes_deepl_endpoints_and_maps_language_codes() {
        assert_eq!(
            resolve_deepl_endpoint("https://api-free.deepl.com/v2/translate", "abc-123:fx"),
            DEEPL_FREE_ENDPOINT
        );
        assert_eq!(
            resolve_deepl_endpoint("https://api-free.deepl.com/v2/translate", "paid-key-999"),
            DEEPL_PRO_ENDPOINT
        );
        assert_eq!(
            resolve_deepl_endpoint("https://proxy.example.com/deepl", "paid-key"),
            "https://proxy.example.com/deepl/v2/translate"
        );

        assert_eq!(deepl_target_lang("zh-CN"), "ZH-HANS");
        assert_eq!(deepl_target_lang("en"), "EN");
        assert_eq!(deepl_target_lang("ja"), "JA");
        assert_eq!(deepl_target_lang("ko"), "KO");
        assert_eq!(deepl_source_lang("auto"), None);
        assert_eq!(deepl_source_lang("zh-CN"), Some("ZH".to_string()));
        assert_eq!(deepl_source_lang("en"), Some("EN".to_string()));
    }

    #[test]
    fn generates_deterministic_tencent_tc3_signature() {
        let sig = sign_tencent_tc3(
            "AKIDtestSecretId",
            "testSecretKey123",
            "tmt",
            "tmt.tencentcloudapi.com",
            "TextTranslate",
            r#"{"ProjectId":0,"Source":"en","SourceText":"hello","Target":"zh"}"#,
            1_700_000_000,
        );

        assert_eq!(sig.date, "2023-11-14");
        assert_eq!(sig.credential_scope, "2023-11-14/tmt/tc3_request");
        assert_eq!(sig.signature.len(), 64);
        assert!(sig.signature.chars().all(|c| c.is_ascii_hexdigit()));
        assert!(sig.authorization.starts_with(
            "TC3-HMAC-SHA256 Credential=AKIDtestSecretId/2023-11-14/tmt/tc3_request, SignedHeaders=content-type;host;x-tc-action, Signature="
        ));

        // Must be deterministic for identical inputs and sensitive to payload changes.
        let sig_same = sign_tencent_tc3(
            "AKIDtestSecretId",
            "testSecretKey123",
            "tmt",
            "tmt.tencentcloudapi.com",
            "TextTranslate",
            r#"{"ProjectId":0,"Source":"en","SourceText":"hello","Target":"zh"}"#,
            1_700_000_000,
        );
        assert_eq!(sig, sig_same);

        let sig_diff = sign_tencent_tc3(
            "AKIDtestSecretId",
            "testSecretKey123",
            "tmt",
            "tmt.tencentcloudapi.com",
            "TextTranslate",
            r#"{"ProjectId":0,"Source":"en","SourceText":"world","Target":"zh"}"#,
            1_700_000_000,
        );
        assert_ne!(sig.signature, sig_diff.signature);
    }

    #[test]
    fn parses_tencent_credentials_from_colon_pipe_and_separate_fields() {
        let mut cfg = TranslateProviderConfig {
            id: "tencent-tmt".to_string(),
            display_name: "Tencent TMT".to_string(),
            kind: TranslateProviderKind::TencentTmt,
            enabled: true,
            base_url: "https://tmt.tencentcloudapi.com".to_string(),
            api_key: " id123 : key456 ".to_string(),
            api_secret: String::new(),
            region: "ap-beijing".to_string(),
            model: String::new(),
            proxy_mode: ProxyMode::Direct,
            timeout_ms: 15_000,
            extra_headers: BTreeMap::new(),
        };
        assert_eq!(
            parse_tencent_credentials(&cfg).unwrap(),
            ("id123".to_string(), "key456".to_string())
        );

        cfg.api_key = "id123|key789".to_string();
        assert_eq!(
            parse_tencent_credentials(&cfg).unwrap(),
            ("id123".to_string(), "key789".to_string())
        );

        cfg.api_key = "id123".to_string();
        cfg.api_secret = "secret000".to_string();
        assert_eq!(
            parse_tencent_credentials(&cfg).unwrap(),
            ("id123".to_string(), "secret000".to_string())
        );

        cfg.api_secret.clear();
        assert!(parse_tencent_credentials(&cfg).is_err());
    }
}
