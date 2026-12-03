//! Safe, tool-free `OpenAI`-compatible fallback for `/side` on harnesses that cannot suppress tools natively.

use anyhow::{Result, anyhow, bail};
use serde_json::{Value, json};
use std::net::IpAddr;
use std::time::Duration;
use tokio::sync::watch;

pub(super) const ENV_URL: &str = "CODYNC_SIDE_FALLBACK_URL";
pub(super) const ENV_MODEL: &str = "CODYNC_SIDE_FALLBACK_MODEL";
pub(super) const ENV_API_KEY: &str = "CODYNC_SIDE_FALLBACK_API_KEY";

const DEFAULT_MODEL: &str = "default";
const SIDE_FALLBACK_TIMEOUT: Duration = Duration::from_secs(12);
const MAX_RESPONSE_BYTES: usize = 2 * 1024 * 1024;
pub(super) const ENV_MAGPIE_URL: &str = "CODYNC_MAGPIE_URL";
pub(super) const ENV_MAGPIE_MODEL: &str = "CODYNC_MAGPIE_MODEL";
pub(super) const ENV_MAGPIE_KEY: &str = "CODYNC_MAGPIE_API_KEY";
pub(super) const MAGPIE_ENDPOINT: &str = "http://127.0.0.1:3425/v1/chat/completions";
const MAGPIE_FAST_MODEL: &str = "group/fast";
const MAGPIE_FLASH_MODEL: &str = "group/flash";

#[derive(Debug)]
pub(super) struct Cancelled;

impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("side fallback cancelled")
    }
}

impl std::error::Error for Cancelled {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SideFallbackConfig {
    pub endpoint: String,
    pub model: String,
    pub api_key: Option<String>,
}

impl SideFallbackConfig {
    /// Reads explicit fallback configuration from process environment variables.
    /// Returns `Ok(None)` when `CODYNC_SIDE_FALLBACK_URL` is unset or blank so nothing leaves the host silently.
    pub(super) fn from_env() -> Result<Option<Self>> {
        let url = std::env::var(ENV_URL).ok();
        let model = std::env::var(ENV_MODEL).ok();
        let api_key = std::env::var(ENV_API_KEY).ok();
        Self::from_vars(url.as_deref(), model.as_deref(), api_key.as_deref())
    }

    pub(super) fn from_vars(url: Option<&str>, model: Option<&str>, api_key: Option<&str>) -> Result<Option<Self>> {
        let Some(raw_url) = url.map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok(None);
        };
        let endpoint = validate_and_normalize_url(raw_url)?;
        let model = model.map(str::trim).filter(|s| !s.is_empty()).unwrap_or(DEFAULT_MODEL).to_owned();
        let api_key = api_key.map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
        Ok(Some(Self { endpoint, model, api_key }))
    }

    /// Configured tool-free endpoint, then the local Magpie gateway. An explicit Magpie URL or model wins over
    /// the defaults; Magpie is loopback-only, so it never sends a chat snapshot off this computer silently.
    pub(super) fn resolve() -> Result<Option<Self>> {
        if let Some(configured) = Self::from_env()? {
            return Ok(Some(configured));
        }
        let url = std::env::var(ENV_MAGPIE_URL).ok().filter(|value| !value.trim().is_empty());
        let model = std::env::var(ENV_MAGPIE_MODEL).ok().filter(|value| !value.trim().is_empty());
        let key = std::env::var(ENV_MAGPIE_KEY).ok().filter(|value| !value.trim().is_empty());
        let endpoint = match url {
            Some(url) => validate_and_normalize_url(&url)?,
            None => MAGPIE_ENDPOINT.to_owned(),
        };
        if !is_loopback(&reqwest::Url::parse(&endpoint)?) {
            bail!("{ENV_MAGPIE_URL} must use HTTPS, or HTTP on a loopback address");
        }
        let model = model.unwrap_or_else(|| MAGPIE_FAST_MODEL.to_owned());
        Ok(Some(Self { endpoint, model, api_key: key }))
    }

    /// Magpie models to try in order when the preferred one is not installed on this machine.
    pub(super) fn alternatives(&self) -> Vec<Self> {
        let mut models = vec![self.model.clone()];
        for model in [MAGPIE_FAST_MODEL, MAGPIE_FLASH_MODEL, DEFAULT_MODEL] {
            if !models.iter().any(|candidate| candidate == model) {
                models.push(model.to_owned());
            }
        }
        models
            .into_iter()
            .map(|model| Self { endpoint: self.endpoint.clone(), model, api_key: self.api_key.clone() })
            .collect()
    }
}

/// The read-only side question uses the configured endpoint, or the local Magpie gateway, trying its fast models
/// in order. Every candidate sends no tools, functions or stream. An endpoint that answers a model-not-found
/// error moves on to the next model; connection failures keep the last error so the caller gets a concrete reason.
pub(super) async fn resolve_read_only_with(
    fallback: Option<SideFallbackConfig>,
    cancel: &mut watch::Receiver<bool>,
    system: &str,
    user: &str,
) -> Result<String> {
    let resolved = match fallback {
        Some(config) => Some(config),
        None => SideFallbackConfig::resolve()?,
    };
    let Some(config) = resolved else {
        bail!(
            "This side question needs a tool-free endpoint: set {ENV_URL} (and {ENV_MODEL}) to an OpenAI-compatible URL, or start Magpie on {MAGPIE_ENDPOINT}"
        );
    };
    let alternatives = config.alternatives();
    let mut last_error = None;
    for candidate in alternatives {
        match ask_openai_compatible(&candidate, system, user, cancel).await {
            Ok(answer) if !answer.trim().is_empty() => return Ok(answer),
            Ok(_) => return Ok(String::new()),
            Err(error) => {
                let message = error.to_string();
                if !message.contains("404") && !message.contains("model") && !message.contains("not found") {
                    return Err(error);
                }
                last_error = Some(error);
            }
        }
    }
    let reason = last_error.map_or_else(|| "no model is available".to_owned(), |error| error.to_string());
    bail!(
        "This side question needs a tool-free endpoint: set {ENV_URL} (and {ENV_MODEL}) to an OpenAI-compatible URL, or start Magpie on {MAGPIE_ENDPOINT}. Last attempt: {reason}"
    )
}

fn is_loopback(url: &reqwest::Url) -> bool {
    url.host_str().is_some_and(|host| {
        host.eq_ignore_ascii_case("localhost")
            || host.trim_matches(['[', ']']).parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
    })
}

pub(super) fn validate_and_normalize_url(raw: &str) -> Result<String> {
    let mut url = reqwest::Url::parse(raw.trim()).map_err(|_| anyhow!("Invalid side fallback URL"))?;
    if !(url.scheme() == "https" || (url.scheme() == "http" && is_loopback(&url))) || url.host_str().is_none() {
        bail!("Side fallback URL must use HTTPS, or HTTP on a loopback address");
    }
    if !url.username().is_empty() || url.password().is_some() || url.fragment().is_some() {
        bail!("Side fallback URL cannot contain user information or a fragment");
    }
    let path = url.path().trim_end_matches('/');
    if path.is_empty() {
        url.set_path("/v1/chat/completions");
    } else if path.ends_with("/v1") {
        url.set_path(&format!("{path}/chat/completions"));
    } else if !path.ends_with("/chat/completions") {
        url.set_path(&format!("{path}/v1/chat/completions"));
    }
    Ok(url.into())
}

fn sanitize(text: &str, api_key: Option<&str>) -> String {
    match api_key.filter(|k| !k.is_empty()) {
        Some(key) => text.replace(key, "[REDACTED]"),
        None => text.to_owned(),
    }
}

fn build_client(loopback: bool) -> Result<reqwest::Client> {
    let mut builder =
        reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).timeout(SIDE_FALLBACK_TIMEOUT);
    if loopback {
        builder = builder.no_proxy();
    }
    builder.build().map_err(|err| anyhow!("couldn't build HTTP client: {err}"))
}

fn extract_content(body: &Value) -> String {
    let content = &body["choices"][0]["message"]["content"];
    if let Some(text) = content.as_str() {
        return text.trim().to_owned();
    }
    if let Some(parts) = content.as_array() {
        let joined: String = parts.iter().filter_map(|part| part["text"].as_str()).collect();
        return joined.trim().to_owned();
    }
    String::new()
}

/// Calls an `OpenAI`-compatible `/v1/chat/completions` endpoint with `stream: false` and zero `tools`/`functions`.
pub(super) async fn ask_openai_compatible(
    cfg: &SideFallbackConfig,
    system: &str,
    user: &str,
    cancel: &mut watch::Receiver<bool>,
) -> Result<String> {
    if *cancel.borrow() {
        return Err(anyhow::Error::new(Cancelled));
    }
    let parsed = reqwest::Url::parse(&cfg.endpoint)?;
    let client = build_client(is_loopback(&parsed))?;
    let payload = json!({
        "model": cfg.model,
        "messages": [
            {"role": "system", "content": system},
            {"role": "user", "content": user},
        ],
        "stream": false,
    });
    let mut req = client.post(&cfg.endpoint).json(&payload);
    if let Some(key) = cfg.api_key.as_deref() {
        req = req.bearer_auth(key);
    }

    let api_key = cfg.api_key.as_deref();
    let request_fut = send_and_read(req, api_key);
    tokio::pin!(request_fut);
    let timeout = tokio::time::sleep(SIDE_FALLBACK_TIMEOUT);
    tokio::pin!(timeout);

    loop {
        tokio::select! {
            res = &mut request_fut => return res,
            () = &mut timeout => bail!("side fallback endpoint timed out"),
            changed = cancel.changed() => {
                if changed.is_err() || *cancel.borrow() {
                    return Err(anyhow::Error::new(Cancelled));
                }
            }
        }
    }
}

async fn send_and_read(req: reqwest::RequestBuilder, api_key: Option<&str>) -> Result<String> {
    let mut resp = req.send().await.map_err(|err| anyhow!("{}", sanitize(&err.to_string(), api_key)))?;
    let status = resp.status();
    let mut bytes = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|err| anyhow!("{}", sanitize(&err.to_string(), api_key)))? {
        if bytes.len().saturating_add(chunk.len()) > MAX_RESPONSE_BYTES {
            bail!("side fallback response exceeded 2 MiB limit");
        }
        bytes.extend_from_slice(&chunk);
    }
    if !status.is_success() {
        let body_text = sanitize(String::from_utf8_lossy(&bytes).trim(), api_key);
        if body_text.is_empty() {
            bail!("side fallback endpoint returned {status}");
        }
        bail!("side fallback endpoint returned {status}: {body_text}");
    }
    let json_body: Value = serde_json::from_slice(&bytes)
        .map_err(|err| anyhow!("invalid JSON from side fallback endpoint: {}", sanitize(&err.to_string(), api_key)))?;
    Ok(extract_content(&json_body))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_validation_accepts_loopback_http_and_https_and_normalizes_path() {
        assert_eq!(
            validate_and_normalize_url("http://127.0.0.1:3425").unwrap(),
            "http://127.0.0.1:3425/v1/chat/completions"
        );
        assert_eq!(
            validate_and_normalize_url("http://localhost:8080/v1/").unwrap(),
            "http://localhost:8080/v1/chat/completions"
        );
        assert_eq!(
            validate_and_normalize_url("http://[::1]:3425/v1/chat/completions").unwrap(),
            "http://[::1]:3425/v1/chat/completions"
        );
        assert_eq!(
            validate_and_normalize_url("https://api.example.com/proxy").unwrap(),
            "https://api.example.com/proxy/v1/chat/completions"
        );
    }

    #[test]
    fn url_validation_rejects_remote_http_file_userinfo_and_fragment() {
        assert!(validate_and_normalize_url("http://example.com/v1").is_err());
        assert!(validate_and_normalize_url("file:///etc/passwd").is_err());
        assert!(validate_and_normalize_url("https://user:pass@example.com/v1").is_err());
        assert!(validate_and_normalize_url("https://example.com/v1#frag").is_err());
    }

    #[test]
    fn config_from_vars_ignores_blank_url_and_defaults_model() {
        assert_eq!(SideFallbackConfig::from_vars(None, None, None).unwrap(), None);
        assert_eq!(SideFallbackConfig::from_vars(Some("   "), Some("m"), Some("k")).unwrap(), None);
        let cfg =
            SideFallbackConfig::from_vars(Some("http://127.0.0.1:3425"), Some(" "), Some(" secret ")).unwrap().unwrap();
        assert_eq!(cfg.endpoint, "http://127.0.0.1:3425/v1/chat/completions");
        assert_eq!(cfg.model, "default");
        assert_eq!(cfg.api_key.as_deref(), Some("secret"));
    }
}
