use crate::config::{ServerConfig, tcp_authorization};
use bytes::Bytes;
use eventsource_stream::Eventsource;
use futures_util::StreamExt;
use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderValue};
use reqwest::{StatusCode, Url};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::sync::{OnceCell, mpsc};

pub const SSE_DONE: &str = "done";
pub const SSE_DONE_SENTINEL: &str = "[DONE]";
pub const SSE_ERROR: &str = "error";
pub const SSE_UNTRANSLATABLE: &str = "untranslatable";
pub const UNTRANSLATABLE_SENTINEL: &str = "[[KONYAC_UNTRANSLATABLE]]";
pub const MAX_REQUEST_BODY_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_STRUCTURED_RESPONSE_BYTES: usize = 512 * 1024;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const STREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(135);

#[derive(Debug, Default, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    InvalidRequest,
    ServiceNotConfigured,
    ModelNotConfigured,
    Unauthorized,
    Forbidden,
    UpstreamTimeout,
    RateLimited,
    OutputTruncated,
    ContentBlocked,
    UpstreamInterrupted,
    UpstreamError,
    #[default]
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct KonyacError {
    #[serde(default)]
    pub code: ErrorCode,
    #[serde(rename = "error")]
    pub message: String,
}

impl KonyacError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl fmt::Display for KonyacError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.message.fmt(f)
    }
}

impl std::error::Error for KonyacError {}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HealthResponse {
    pub status: Cow<'static, str>,
    pub version: Cow<'static, str>,
    pub target_lang: String,
    pub services: Vec<ServiceInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceInfo {
    pub name: String,
    pub protocol: String,
    pub models: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<ThinkingLevel>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum ThinkingLevel {
    Minimal,
    Low,
    Medium,
    High,
}

impl ThinkingLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Minimal => "minimal",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }

    pub const fn all() -> [Self; 4] {
        [Self::Minimal, Self::Low, Self::Medium, Self::High]
    }
}

impl fmt::Display for ThinkingLevel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for ThinkingLevel {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "minimal" => Ok(Self::Minimal),
            "low" => Ok(Self::Low),
            "medium" => Ok(Self::Medium),
            "high" => Ok(Self::High),
            other => Err(format!(
                "Invalid thinking level '{other}': expected minimal, low, medium, or high"
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryMessage {
    pub role: String,
    pub content: String,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TranslateRequest {
    #[serde(default)]
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_lang: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub system: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extra: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub history: Option<Vec<HistoryMessage>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thinking: Option<ThinkingLevel>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub json_schema: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_key: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_cache: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Endpoint {
    Unix(PathBuf),
    Tcp(Url),
}

impl fmt::Display for Endpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unix(path) => write!(f, "unix:{}", path.display()),
            Self::Tcp(url) => write!(f, "{url}"),
        }
    }
}

impl Endpoint {
    pub fn parse(value: &str) -> Result<Self, String> {
        let value = value.trim();
        if let Some(path) = value.strip_prefix("unix:") {
            if path.is_empty() {
                return Err("Unix socket path cannot be empty".into());
            }
            return Ok(Self::Unix(PathBuf::from(path)));
        }

        let raw = if value.contains("://") {
            value.to_owned()
        } else {
            format!("http://{value}")
        };

        // Pre-normalization check to reject `/a/..`, empty `@`, `?`, `#` before Url::parse normalizes them.
        if let Some((_, after_scheme)) = raw.split_once("://") {
            if after_scheme.contains('@')
                || after_scheme.contains('?')
                || after_scheme.contains('#')
            {
                return Err("Daemon endpoint must not contain userinfo, query, or fragment".into());
            }
            if let Some((_, path_part)) = after_scheme.split_once('/')
                && !path_part.is_empty()
            {
                return Err("Daemon endpoint must not contain a non-root path".into());
            }
        }

        let url = Url::parse(&raw).map_err(|e| format!("Invalid daemon endpoint: {e}"))?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err("Daemon endpoint scheme must be http, https, or unix".into());
        }
        if !url.has_host()
            || !url.username().is_empty()
            || url.password().is_some()
            || !matches!(url.path(), "" | "/")
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err("Daemon endpoint must contain only scheme, host, and optional port".into());
        }
        Ok(Self::Tcp(url))
    }
}

#[derive(Debug)]
pub enum ClientError {
    DaemonUnreachable {
        endpoint: String,
        source: String,
    },
    HttpStatus {
        status: StatusCode,
        error: KonyacError,
    },
    DaemonStream(KonyacError),
    Payload(String),
    Stream(String),
    Request(reqwest::Error),
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DaemonUnreachable { endpoint, source } => {
                write!(f, "konyac offline at {endpoint} ({source})")
            }
            Self::HttpStatus { status, error } => {
                write!(f, "konyac HTTP {status} ({:?}): {error}", error.code)
            }
            Self::DaemonStream(err) => write!(f, "Stream error ({:?}): {err}", err.code),
            Self::Payload(msg) => write!(f, "Invalid request payload: {msg}"),
            Self::Stream(msg) => write!(f, "Stream error: {msg}"),
            Self::Request(err) => write!(f, "HTTP error: {err}"),
        }
    }
}

impl std::error::Error for ClientError {}

#[derive(Debug)]
pub enum SseDelta {
    Chunk(String),
    Untranslatable(String),
    Done,
    Error(ClientError),
}

enum SseCompletion {
    Done,
    Untranslatable(String),
}

#[derive(Deserialize)]
struct UntranslatablePayload {
    message: String,
}

fn decode_daemon_error(payload: String) -> KonyacError {
    serde_json::from_str(&payload).unwrap_or_else(|_| KonyacError::new(ErrorCode::Unknown, payload))
}

fn resolve_endpoints(server: &ServerConfig) -> Result<(Endpoint, Option<Endpoint>), String> {
    let tcp = server.tcp.as_deref().map(Endpoint::parse).transpose()?;
    if let Some(path) = &server.unix {
        return Ok((Endpoint::Unix(path.clone()), tcp));
    }
    tcp.map(|ep| (ep, None))
        .ok_or_else(|| "No supported konyac endpoint is configured".into())
}

fn build_http_client(
    endpoint: &Endpoint,
    authorization: Option<&HeaderValue>,
) -> Result<(reqwest::Client, Url), ClientError> {
    let mut builder = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .connect_timeout(CONNECT_TIMEOUT);

    let url = match endpoint {
        Endpoint::Unix(socket_path) => {
            builder = builder.http1_only().unix_socket(socket_path.clone());
            Url::parse("http://localhost").expect("static localhost URL")
        }
        Endpoint::Tcp(base_url) => {
            if let Some(auth) = authorization {
                let mut headers = HeaderMap::new();
                headers.insert(AUTHORIZATION, auth.clone());
                builder = builder.default_headers(headers);
            }
            base_url.clone()
        }
    };

    let client = builder.build().map_err(ClientError::Request)?;
    Ok((client, url))
}

async fn send_to(
    endpoint: &Endpoint,
    slot: &OnceCell<(reqwest::Client, Url)>,
    authorization: Option<&HeaderValue>,
    path: &str,
    body: Option<Bytes>,
    idle_timeout: Duration,
) -> Result<reqwest::Response, ClientError> {
    let (client, base_url) = slot
        .get_or_try_init(|| async { build_http_client(endpoint, authorization) })
        .await?;
    let mut url = base_url.clone();
    url.set_path(path);

    let fut = match body {
        Some(body) => {
            let req = client
                .post(url)
                .header(ACCEPT, "text/event-stream")
                .header(CONTENT_TYPE, "application/json")
                .body(body);
            tokio::time::timeout(idle_timeout, req.send()).await
        }
        None => {
            let req = client.get(url).timeout(CONNECT_TIMEOUT);
            tokio::time::timeout(CONNECT_TIMEOUT, req.send()).await
        }
    };

    match fut {
        Err(_) => Err(ClientError::Stream(
            "Timed out waiting for daemon response headers".into(),
        )),
        Ok(res) => res.map_err(|e| {
            if e.is_connect() {
                ClientError::DaemonUnreachable {
                    endpoint: endpoint.to_string(),
                    source: e.to_string(),
                }
            } else {
                ClientError::Request(e)
            }
        }),
    }
}

pub struct KonyacClient {
    primary: Endpoint,
    primary_client: OnceCell<(reqwest::Client, Url)>,
    fallback: Option<Endpoint>,
    fallback_client: OnceCell<(reqwest::Client, Url)>,
    authorization: Option<HeaderValue>,
    idle_timeout: Duration,
}

impl KonyacClient {
    pub fn new(
        primary: Endpoint,
        fallback: Option<Endpoint>,
        authorization: Option<HeaderValue>,
    ) -> Self {
        Self {
            primary,
            primary_client: OnceCell::new(),
            fallback,
            fallback_client: OnceCell::new(),
            authorization,
            idle_timeout: STREAM_IDLE_TIMEOUT,
        }
    }

    pub fn with_idle_timeout(mut self, timeout: Duration) -> Self {
        self.idle_timeout = timeout;
        self
    }

    pub fn from_options(
        config_path: Option<&Path>,
        cli_endpoint: Option<&str>,
    ) -> Result<Self, String> {
        let (primary, fallback) = match cli_endpoint {
            Some(endpoint) => (Endpoint::parse(endpoint)?, None),
            None => resolve_endpoints(&ServerConfig::load_for_client(config_path)?)?,
        };
        let authorization = if matches!(primary, Endpoint::Tcp(_)) || fallback.is_some() {
            tcp_authorization()?
        } else {
            None
        };
        Ok(Self::new(primary, fallback, authorization))
    }

    async fn request(
        &self,
        path: &str,
        payload: Option<&TranslateRequest>,
    ) -> Result<reqwest::Response, ClientError> {
        let body = match payload {
            Some(req) => {
                let encoded =
                    serde_json::to_vec(req).map_err(|e| ClientError::Payload(e.to_string()))?;
                if encoded.len() > MAX_REQUEST_BODY_BYTES {
                    return Err(ClientError::Payload(format!(
                        "Serialized JSON payload ({} bytes) exceeds {} MiB daemon limit",
                        encoded.len(),
                        MAX_REQUEST_BODY_BYTES / (1024 * 1024)
                    )));
                }
                Some(Bytes::from(encoded))
            }
            None => None,
        };

        let auth = self.authorization.as_ref();
        let response = match send_to(
            &self.primary,
            &self.primary_client,
            auth,
            path,
            body.clone(),
            self.idle_timeout,
        )
        .await
        {
            Err(ClientError::DaemonUnreachable { .. }) if let Some(fallback) = &self.fallback => {
                send_to(
                    fallback,
                    &self.fallback_client,
                    auth,
                    path,
                    body,
                    self.idle_timeout,
                )
                .await?
            }
            result => result?,
        };

        let status = response.status();
        if status.is_success() {
            return Ok(response);
        }
        let err_body = tokio::time::timeout(self.idle_timeout, response.text())
            .await
            .map_err(|_| {
                ClientError::Stream("Timed out reading daemon error response body".into())
            })?
            .map_err(ClientError::Request)?;
        Err(ClientError::HttpStatus {
            status,
            error: decode_daemon_error(err_body),
        })
    }

    pub async fn health(&self) -> Result<HealthResponse, ClientError> {
        self.request("/health", None)
            .await?
            .json()
            .await
            .map_err(ClientError::Request)
    }

    async fn consume_sse(
        &self,
        req: &TranslateRequest,
        on_chunk: impl FnMut(String) -> Result<(), ClientError>,
    ) -> Result<SseCompletion, ClientError> {
        let response = self.request("/translate", Some(req)).await?;
        if response.status() != StatusCode::OK {
            return Err(ClientError::Stream(format!(
                "Expected HTTP 200 OK for /translate SSE stream, got {}",
                response.status()
            )));
        }
        let ct = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if !ct
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .eq_ignore_ascii_case("text/event-stream")
        {
            return Err(ClientError::Stream(format!(
                "Expected text/event-stream response, got '{ct}'"
            )));
        }

        // Enforce idle timeout at the raw byte-read layer so SSE keep-alive comments reset the deadline.
        let bytes = stream_with_idle_timeout(response.bytes_stream(), self.idle_timeout);
        consume_sse_events(bytes, on_chunk).await
    }

    /// Streams raw SSE deltas directly to `on_delta` (returning `false` if receiver closed).
    /// Dropping/aborting the calling task directly drops `response`, triggering daemon drop-to-cancel.
    pub async fn stream_translate_with(
        &self,
        req: TranslateRequest,
        mut on_delta: impl FnMut(SseDelta) -> bool,
    ) {
        let res = self
            .consume_sse(&req, |chunk| {
                if on_delta(SseDelta::Chunk(chunk)) {
                    Ok(())
                } else {
                    Err(ClientError::Stream("UI receiver closed".into()))
                }
            })
            .await;

        match res {
            Ok(SseCompletion::Done) => {
                let _ = on_delta(SseDelta::Done);
            }
            Ok(SseCompletion::Untranslatable(message)) => {
                let _ = on_delta(SseDelta::Untranslatable(message));
            }
            Err(err) => {
                let _ = on_delta(SseDelta::Error(err));
            }
        }
    }

    /// Convenience wrapper streaming deltas over an unbounded channel.
    pub async fn stream_translate(
        &self,
        req: TranslateRequest,
        tx: mpsc::UnboundedSender<SseDelta>,
    ) {
        self.stream_translate_with(req, |delta| tx.send(delta).is_ok())
            .await;
    }

    /// Accumulates a bounded structured-output response and returns complete text only after `event: done`.
    pub async fn complete_structured(&self, req: &TranslateRequest) -> Result<String, ClientError> {
        let mut out = String::new();
        let completion = self
            .consume_sse(req, |chunk| {
                if out.len().saturating_add(chunk.len()) > MAX_STRUCTURED_RESPONSE_BYTES {
                    return Err(ClientError::Stream(
                        "Structured response exceeded 512 KiB client limit".into(),
                    ));
                }
                out.push_str(&chunk);
                Ok(())
            })
            .await?;
        match completion {
            SseCompletion::Done => Ok(out),
            SseCompletion::Untranslatable(message) => Err(ClientError::Stream(message)),
        }
    }
}

async fn consume_sse_events(
    bytes: impl futures_util::Stream<Item = Result<Bytes, std::io::Error>>,
    mut on_chunk: impl FnMut(String) -> Result<(), ClientError>,
) -> Result<SseCompletion, ClientError> {
    let mut events = Box::pin(bytes).eventsource();

    while let Some(ev) = events.next().await {
        let event = ev.map_err(|e| ClientError::Stream(e.to_string()))?;
        match event.event.as_str() {
            SSE_DONE => {
                if event.data != SSE_DONE_SENTINEL {
                    return Err(ClientError::Stream(format!(
                        "Invalid completion sentinel '{}'",
                        event.data
                    )));
                }
                return Ok(SseCompletion::Done);
            }
            SSE_UNTRANSLATABLE => {
                let message = serde_json::from_str::<UntranslatablePayload>(&event.data)
                    .map_or_else(|_| event.data.trim().to_string(), |payload| payload.message);
                return Ok(SseCompletion::Untranslatable(message));
            }
            SSE_ERROR => {
                return Err(ClientError::DaemonStream(decode_daemon_error(event.data)));
            }
            "message" => on_chunk(event.data)?,
            _ => {}
        }
    }

    Err(ClientError::Stream(
        "Stream ended before a completion event".into(),
    ))
}

fn stream_with_idle_timeout<S>(
    inner: S,
    idle_timeout: Duration,
) -> impl futures_util::Stream<Item = Result<Bytes, std::io::Error>>
where
    S: futures_util::Stream<Item = Result<Bytes, reqwest::Error>> + Unpin,
{
    futures_util::stream::unfold(inner, move |mut s| async move {
        match tokio::time::timeout(idle_timeout, s.next()).await {
            Err(_) => Some((
                Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "Timed out waiting for daemon SSE bytes",
                )),
                s,
            )),
            Ok(None) => None,
            Ok(Some(Ok(b))) => Some((Ok(b), s)),
            Ok(Some(Err(e))) => Some((Err(std::io::Error::other(e)), s)),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn untranslatable_sse_terminates_before_later_events() {
        for payload in [
            r#"{"type":"untranslatable","message":"Cannot translate"}"#,
            "  Cannot translate  ",
        ] {
            let bytes = Bytes::from(format!(
                "data: partial\n\nevent: untranslatable\ndata: {payload}\n\n\
                 data: ignored\n\nevent: done\ndata: [DONE]\n\n"
            ));
            let stream = futures_util::stream::iter([Ok(bytes)]);
            let mut chunks = Vec::new();
            let result = consume_sse_events(stream, |chunk| {
                chunks.push(chunk);
                Ok(())
            })
            .await;
            assert_eq!(chunks, ["partial"]);
            assert!(matches!(
                result,
                Ok(SseCompletion::Untranslatable(message)) if message == "Cannot translate"
            ));
        }
    }

    #[test]
    fn endpoint_parse_enforces_spec_rules_pre_normalization() {
        assert_eq!(
            Endpoint::parse("unix:/tmp/k.sock").unwrap().to_string(),
            "unix:/tmp/k.sock"
        );
        assert_eq!(
            Endpoint::parse("127.0.0.1:16742").unwrap().to_string(),
            "http://127.0.0.1:16742/"
        );
        assert_eq!(
            Endpoint::parse("http://127.0.0.1:16742/")
                .unwrap()
                .to_string(),
            "http://127.0.0.1:16742/"
        );
        for bad in [
            "unix:",
            "ftp://localhost:1234",
            "http://user:pass@127.0.0.1:16742",
            "http://@127.0.0.1:16742",
            "http://127.0.0.1:16742/a/..",
            "http://127.0.0.1:16742/subpath",
            "http://127.0.0.1:16742/?q=1",
            "http://127.0.0.1:16742/#frag",
        ] {
            assert!(Endpoint::parse(bad).is_err(), "{bad} should fail");
        }
    }
}
