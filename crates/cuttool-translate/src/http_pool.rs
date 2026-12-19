//! Per-provider proxy-aware HTTP/2 connection pool.
//!
//! Resolves Windows system proxy settings directly from
//! `HKCU\Software\Microsoft\Windows\CurrentVersion\Internet Settings` as well
//! as standard environment variables (`HTTPS_PROXY`, `HTTP_PROXY`, `ALL_PROXY`),
//! and caches configured `reqwest::Client` instances for low-latency connection reuse.

use std::collections::HashMap;
use std::env;
use std::ffi::c_void;
use std::sync::RwLock;
use std::time::Duration;

use cuttool_common::settings::ProxyMode;
use reqwest::{Client, NoProxy, Proxy};
use tracing::debug;

use crate::TranslateError;

/// Default connection establishment timeout.
const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Default per-read/chunk timeout for translation requests.
pub const DEFAULT_READ_TIMEOUT_MS: u64 = 30_000;

/// Default per-read/chunk timeout for large model downloads.
pub const DOWNLOAD_READ_TIMEOUT_MS: u64 = 60_000;

/// Connection pool idle keep-alive timeout.
/// Kept short (20s) so local desktop proxies (e.g. Clash/Mihomo) never silently
/// close an upstream tunnel out from under an idle pooled socket.
const POOL_IDLE_TIMEOUT: Duration = Duration::from_secs(20);

/// Effective normalized proxy configuration used as the HTTP client cache key.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ResolvedProxy {
    /// Bypass all proxies completely.
    Direct,
    /// Route both HTTP and HTTPS traffic through a single proxy URL.
    All {
        url: String,
        no_proxy: Option<String>,
    },
    /// Route HTTP and HTTPS traffic through distinct proxy URLs.
    Split {
        http: Option<String>,
        https: Option<String>,
        no_proxy: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct ClientCacheKey {
    proxy: ResolvedProxy,
    read_timeout_ms: u64,
}

/// Pool of reusable HTTP/2 `reqwest::Client` instances keyed by effective proxy + timeout.
#[derive(Debug, Default)]
pub struct HttpClientPool {
    clients: RwLock<HashMap<ClientCacheKey, Client>>,
}

impl HttpClientPool {
    /// Creates an empty HTTP client pool.
    pub fn new() -> Self {
        Self {
            clients: RwLock::new(HashMap::new()),
        }
    }

    /// Returns a pooled `reqwest::Client` configured for `proxy_mode` with the default read timeout.
    pub fn client_for(&self, proxy_mode: &ProxyMode) -> Result<Client, TranslateError> {
        self.client_with_timeout(proxy_mode, DEFAULT_READ_TIMEOUT_MS)
    }

    /// Returns a pooled `reqwest::Client` configured for `proxy_mode` and an explicit read timeout.
    pub fn client_with_timeout(
        &self,
        proxy_mode: &ProxyMode,
        read_timeout_ms: u64,
    ) -> Result<Client, TranslateError> {
        let effective_timeout_ms = if read_timeout_ms == 0 {
            DEFAULT_READ_TIMEOUT_MS
        } else {
            read_timeout_ms
        };
        let resolved = resolve_proxy_mode(proxy_mode)?;
        let key = ClientCacheKey {
            proxy: resolved.clone(),
            read_timeout_ms: effective_timeout_ms,
        };

        if let Ok(guard) = self.clients.read() {
            if let Some(client) = guard.get(&key) {
                return Ok(client.clone());
            }
        }

        let client = build_client(&resolved, Duration::from_millis(effective_timeout_ms))?;

        if let Ok(mut guard) = self.clients.write() {
            // Keep cache bounded in case the user cycles through many custom proxies.
            if guard.len() >= 32 {
                guard.clear();
            }
            guard.insert(key, client.clone());
        }

        Ok(client)
    }

    /// Evicts any cached client for `(proxy_mode, read_timeout_ms)` and creates a brand-new
    /// `reqwest::Client` with an empty connection pool (used when retrying after a stale-socket error).
    pub fn fresh_client_with_timeout(
        &self,
        proxy_mode: &ProxyMode,
        read_timeout_ms: u64,
    ) -> Result<Client, TranslateError> {
        let effective_timeout_ms = if read_timeout_ms == 0 {
            DEFAULT_READ_TIMEOUT_MS
        } else {
            read_timeout_ms
        };
        let resolved = resolve_proxy_mode(proxy_mode)?;
        let key = ClientCacheKey {
            proxy: resolved.clone(),
            read_timeout_ms: effective_timeout_ms,
        };

        let client = build_client(&resolved, Duration::from_millis(effective_timeout_ms))?;

        if let Ok(mut guard) = self.clients.write() {
            if guard.len() >= 32 {
                guard.clear();
            }
            guard.insert(key, client.clone());
        }

        Ok(client)
    }

    /// Best-effort background TCP+TLS pre-warm into the connection pool (e.g. while OCR runs).
    pub async fn prewarm_origin(&self, proxy_mode: &ProxyMode, read_timeout_ms: u64, url: &str) {
        let Ok(client) = self.client_with_timeout(proxy_mode, read_timeout_ms) else {
            return;
        };
        // A tiny HEAD request establishes the proxy CONNECT + TLS session so the
        // subsequent POST translation reuses the warm socket with 0 ms handshake.
        let _ = client
            .head(url)
            .timeout(Duration::from_secs(5))
            .send()
            .await;
    }
}

/// Resolves a user-facing [`ProxyMode`] into a concrete [`ResolvedProxy`].
pub fn resolve_proxy_mode(mode: &ProxyMode) -> Result<ResolvedProxy, TranslateError> {
    match mode {
        ProxyMode::Direct => Ok(ResolvedProxy::Direct),
        ProxyMode::Custom(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Ok(ResolvedProxy::Direct);
            }
            let normalized = normalize_proxy_url(trimmed).ok_or_else(|| {
                TranslateError::InvalidConfig(format!("invalid custom proxy URL: {trimmed}"))
            })?;
            Ok(ResolvedProxy::All {
                url: normalized,
                no_proxy: Some("localhost,127.0.0.1,::1".to_string()),
            })
        }
        ProxyMode::System => Ok(detect_system_proxy()),
    }
}

/// Detects the active system proxy from Windows Internet Settings registry or environment variables.
pub fn detect_system_proxy() -> ResolvedProxy {
    if let Some(win_proxy) = read_windows_registry_proxy() {
        debug!(?win_proxy, "resolved Windows registry system proxy");
        return win_proxy;
    }

    if let Some(env_proxy) = read_env_proxy() {
        debug!(?env_proxy, "resolved environment system proxy");
        return env_proxy;
    }

    ResolvedProxy::Direct
}

fn build_client(proxy: &ResolvedProxy, read_timeout: Duration) -> Result<Client, TranslateError> {
    let mut builder = Client::builder()
        .no_proxy()
        .pool_idle_timeout(POOL_IDLE_TIMEOUT)
        .pool_max_idle_per_host(4)
        .connect_timeout(DEFAULT_CONNECT_TIMEOUT)
        .read_timeout(read_timeout)
        .tcp_nodelay(true)
        .tcp_keepalive(Duration::from_secs(15))
        .user_agent(concat!("CutTool/", env!("CARGO_PKG_VERSION")));

    match proxy {
        ResolvedProxy::Direct => {
            builder = builder
                .http2_keep_alive_interval(Duration::from_secs(20))
                .http2_keep_alive_timeout(Duration::from_secs(10))
                .http2_keep_alive_while_idle(true);
        }
        ResolvedProxy::All { url, no_proxy } => {
            // Local HTTP CONNECT proxies (e.g. Clash/Mihomo on 127.0.0.1:7897) frequently
            // drop or reset multiplexed HTTP/2 streams and idle H2 PINGs; forcing HTTP/1.1
            // over proxied tunnels eliminates spurious `error sending request for url` failures.
            builder = builder.http1_only();
            let mut p = Proxy::all(url).map_err(|err| {
                TranslateError::InvalidConfig(format!("invalid proxy URL '{url}': {err}"))
            })?;
            if let Some(bypass) = no_proxy
                .as_deref()
                .and_then(sanitize_no_proxy_for_reqwest)
                .and_then(|s| NoProxy::from_string(&s))
            {
                p = p.no_proxy(Some(bypass));
            }
            builder = builder.proxy(p);
        }
        ResolvedProxy::Split {
            http,
            https,
            no_proxy,
        } => {
            builder = builder.http1_only();
            let bypass_spec = no_proxy.as_deref().and_then(sanitize_no_proxy_for_reqwest);
            if let Some(http_url) = http {
                let mut p = Proxy::http(http_url).map_err(|err| {
                    TranslateError::InvalidConfig(format!(
                        "invalid HTTP proxy URL '{http_url}': {err}"
                    ))
                })?;
                if let Some(bypass) = bypass_spec.as_deref().and_then(NoProxy::from_string) {
                    p = p.no_proxy(Some(bypass));
                }
                builder = builder.proxy(p);
            }
            if let Some(https_url) = https {
                let mut p = Proxy::https(https_url).map_err(|err| {
                    TranslateError::InvalidConfig(format!(
                        "invalid HTTPS proxy URL '{https_url}': {err}"
                    ))
                })?;
                if let Some(bypass) = bypass_spec.as_deref().and_then(NoProxy::from_string) {
                    p = p.no_proxy(Some(bypass));
                }
                builder = builder.proxy(p);
            }
        }
    }

    builder
        .build()
        .map_err(|err| TranslateError::Network(format!("failed to build HTTP client: {err}")))
}

/// Converts Windows wildcard entries (e.g. `*.local`, `127.*`, `192.168.*`, `10.*`)
/// into RFC-standard `NO_PROXY` / CIDR rules accepted cleanly by `reqwest::NoProxy`.
fn sanitize_no_proxy_for_reqwest(raw: &str) -> Option<String> {
    let mut cleaned = Vec::new();
    for entry in raw.split(',') {
        let token = entry.trim();
        if token.is_empty() || token == "*" {
            continue;
        }
        let converted = if let Some(rest) = token.strip_prefix("*.") {
            format!(".{rest}")
        } else if token == "127.*" {
            "127.0.0.0/8".to_string()
        } else if token == "10.*" {
            "10.0.0.0/8".to_string()
        } else if token == "192.168.*" {
            "192.168.0.0/16".to_string()
        } else if let Some(prefix) = token.strip_suffix(".*") {
            let parts: Vec<&str> = prefix.split('.').collect();
            if parts.len() == 2 && parts.iter().all(|p| p.parse::<u8>().is_ok()) {
                format!("{}.{}.0.0/16", parts[0], parts[1])
            } else {
                continue;
            }
        } else if token.contains('*') {
            continue;
        } else {
            token.to_string()
        };
        if !cleaned
            .iter()
            .any(|e: &String| e.eq_ignore_ascii_case(&converted))
        {
            cleaned.push(converted);
        }
    }
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned.join(","))
    }
}

/// Reads `ProxyEnable`, `ProxyServer`, and `ProxyOverride` from Windows Internet Settings.
#[cfg(windows)]
fn read_windows_registry_proxy() -> Option<ResolvedProxy> {
    use windows::core::w;
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};

    const SUBKEY: windows::core::PCWSTR =
        w!("Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings");

    let mut proxy_enable: u32 = 0;
    let mut enable_size: u32 = std::mem::size_of::<u32>() as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            SUBKEY,
            w!("ProxyEnable"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut proxy_enable as *mut u32 as *mut c_void),
            Some(&mut enable_size),
        )
    };
    if status != ERROR_SUCCESS || proxy_enable == 0 {
        return None;
    }

    let proxy_server = read_reg_string(HKEY_CURRENT_USER, SUBKEY, w!("ProxyServer"))?;
    let proxy_override = read_reg_string(HKEY_CURRENT_USER, SUBKEY, w!("ProxyOverride"));

    parse_windows_proxy_server(&proxy_server, proxy_override.as_deref())
}

#[cfg(windows)]
fn read_reg_string(
    root: windows::Win32::System::Registry::HKEY,
    subkey: windows::core::PCWSTR,
    value: windows::core::PCWSTR,
) -> Option<String> {
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::System::Registry::{RegGetValueW, RRF_RT_REG_SZ};

    let mut byte_len: u32 = 0;
    let size_status = unsafe {
        RegGetValueW(
            root,
            subkey,
            value,
            RRF_RT_REG_SZ,
            None,
            None,
            Some(&mut byte_len),
        )
    };
    if size_status != ERROR_SUCCESS || byte_len == 0 {
        return None;
    }

    let mut wide = vec![0u16; (byte_len as usize).div_ceil(2)];
    let mut actual_len = (wide.len() * 2) as u32;
    let read_status = unsafe {
        RegGetValueW(
            root,
            subkey,
            value,
            RRF_RT_REG_SZ,
            None,
            Some(wide.as_mut_ptr() as *mut c_void),
            Some(&mut actual_len),
        )
    };
    if read_status != ERROR_SUCCESS {
        return None;
    }

    let u16_len = (actual_len as usize) / 2;
    let slice = &wide[..u16_len.min(wide.len())];
    let trimmed = slice
        .iter()
        .position(|&ch| ch == 0)
        .map(|nul| &slice[..nul])
        .unwrap_or(slice);
    let text = String::from_utf16_lossy(trimmed).trim().to_string();
    if text.is_empty() {
        None
    } else {
        Some(text)
    }
}

#[cfg(not(windows))]
fn read_windows_registry_proxy() -> Option<ResolvedProxy> {
    None
}

/// Parses a Windows `ProxyServer` registry value (e.g. `"127.0.0.1:7897"` or
/// `"http=127.0.0.1:7897;https=127.0.0.1:7897"`) plus optional `ProxyOverride`.
pub fn parse_windows_proxy_server(
    proxy_server: &str,
    proxy_override: Option<&str>,
) -> Option<ResolvedProxy> {
    let raw = proxy_server.trim();
    if raw.is_empty() {
        return None;
    }

    let no_proxy = parse_windows_proxy_override(proxy_override);

    if !raw.contains('=') {
        let url = normalize_proxy_url(raw)?;
        return Some(ResolvedProxy::All { url, no_proxy });
    }

    let mut http: Option<String> = None;
    let mut https: Option<String> = None;

    for segment in raw.split(';') {
        let segment = segment.trim();
        if segment.is_empty() {
            continue;
        }
        let Some((scheme, target)) = segment.split_once('=') else {
            continue;
        };
        match scheme.trim().to_ascii_lowercase().as_str() {
            "http" => {
                if let Some(url) = normalize_proxy_url(target) {
                    http = Some(url);
                }
            }
            "https" => {
                if let Some(url) = normalize_proxy_url(target) {
                    https = Some(url);
                }
            }
            _ => {
                // Skip non-HTTP schemes like ftp/socks when HTTP/HTTPS entries are used
                // (reqwest in this workspace builds with HTTP/HTTPS proxy support).
            }
        }
    }

    match (http, https) {
        (Some(h), Some(s)) if h == s => Some(ResolvedProxy::All { url: h, no_proxy }),
        (None, None) => None,
        (http, https) => Some(ResolvedProxy::Split {
            http,
            https,
            no_proxy,
        }),
    }
}

/// Converts a Windows `;`-separated `ProxyOverride` list into a `reqwest::NoProxy` string.
pub fn parse_windows_proxy_override(raw: Option<&str>) -> Option<String> {
    let mut entries = Vec::new();
    let mut has_localhost = false;

    if let Some(raw) = raw {
        for part in raw.split(';') {
            let token = part.trim();
            if token.is_empty() {
                continue;
            }
            if token.eq_ignore_ascii_case("<local>") {
                has_localhost = true;
                continue;
            }
            entries.push(token.to_string());
        }
    }

    // Always bypass loopback so local services (like llama-server) are never proxied.
    if has_localhost || !entries.is_empty() {
        for local in ["localhost", "127.0.0.1", "::1"] {
            if !entries.iter().any(|e| e.eq_ignore_ascii_case(local)) {
                entries.push(local.to_string());
            }
        }
    } else {
        return Some("localhost,127.0.0.1,::1".to_string());
    }

    Some(entries.join(","))
}

fn read_env_proxy() -> Option<ResolvedProxy> {
    let all = first_non_empty_env(&["ALL_PROXY", "all_proxy"]);
    let https = first_non_empty_env(&["HTTPS_PROXY", "https_proxy"]);
    let http = first_non_empty_env(&["HTTP_PROXY", "http_proxy"]);
    let no_proxy = first_non_empty_env(&["NO_PROXY", "no_proxy"])
        .or_else(|| Some("localhost,127.0.0.1,::1".to_string()));

    let http_norm = http.as_deref().and_then(normalize_proxy_url);
    let https_norm = https.as_deref().and_then(normalize_proxy_url);

    if http_norm.is_some() || https_norm.is_some() {
        return match (http_norm, https_norm) {
            (Some(h), Some(s)) if h == s => Some(ResolvedProxy::All { url: h, no_proxy }),
            (http, https) => Some(ResolvedProxy::Split {
                http,
                https,
                no_proxy,
            }),
        };
    }

    if let Some(all_url) = all.as_deref().and_then(normalize_proxy_url) {
        return Some(ResolvedProxy::All {
            url: all_url,
            no_proxy,
        });
    }

    None
}

fn first_non_empty_env(names: &[&str]) -> Option<String> {
    for name in names {
        if let Ok(val) = env::var(name) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

/// Normalizes a proxy endpoint string so bare `host:port` values get an `http://` scheme.
pub fn normalize_proxy_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    if let Some((scheme, rest)) = trimmed.split_once("://") {
        let lower = scheme.to_ascii_lowercase();
        if rest.trim().is_empty() {
            return None;
        }
        // Reqwest in this workspace enables HTTP/HTTPS proxies (no socks feature).
        return match lower.as_str() {
            "http" | "https" => Some(format!("{lower}://{}", rest.trim())),
            _ => None,
        };
    }

    Some(format!("http://{trimmed}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_single_and_split_windows_proxy_server_formats() {
        assert_eq!(
            parse_windows_proxy_server("127.0.0.1:7897", Some("localhost;<local>")),
            Some(ResolvedProxy::All {
                url: "http://127.0.0.1:7897".to_string(),
                no_proxy: Some("localhost,127.0.0.1,::1".to_string()),
            })
        );

        assert_eq!(
            parse_windows_proxy_server(
                "http=127.0.0.1:7897;https=127.0.0.1:7897;socks=127.0.0.1:7898",
                None
            ),
            Some(ResolvedProxy::All {
                url: "http://127.0.0.1:7897".to_string(),
                no_proxy: Some("localhost,127.0.0.1,::1".to_string()),
            })
        );

        assert_eq!(
            parse_windows_proxy_server(
                "http=127.0.0.1:8080;https=http://127.0.0.1:8443",
                Some("*.corp.local;<local>")
            ),
            Some(ResolvedProxy::Split {
                http: Some("http://127.0.0.1:8080".to_string()),
                https: Some("http://127.0.0.1:8443".to_string()),
                no_proxy: Some("*.corp.local,localhost,127.0.0.1,::1".to_string()),
            })
        );

        assert_eq!(parse_windows_proxy_server("   ", None), None);
        assert_eq!(
            parse_windows_proxy_server("socks=127.0.0.1:1080", None),
            None
        );
    }

    #[test]
    fn resolves_direct_and_custom_proxy_modes() {
        assert_eq!(
            resolve_proxy_mode(&ProxyMode::Direct).unwrap(),
            ResolvedProxy::Direct
        );
        assert_eq!(
            resolve_proxy_mode(&ProxyMode::Custom("127.0.0.1:7897".to_string())).unwrap(),
            ResolvedProxy::All {
                url: "http://127.0.0.1:7897".to_string(),
                no_proxy: Some("localhost,127.0.0.1,::1".to_string()),
            }
        );
        assert!(
            resolve_proxy_mode(&ProxyMode::Custom("socks5://127.0.0.1:1080".to_string())).is_err()
        );
    }
}
