mod anthropic;
mod gemini;
mod openai;
mod openai_chat;
#[cfg(test)]
mod tests;

use crate::api::{ErrorCode, KonyacError, ServiceInfo, ThinkingLevel};
use crate::config::{Protocol, ServiceConfig};
use anthropic::AnthropicDriver;
use bytes::Bytes;
use eventsource_stream::{Event, Eventsource};
use futures_util::Stream;
use futures_util::StreamExt;
use futures_util::stream::BoxStream;
use gemini::GeminiDriver;
use openai::OpenaiDriver;
use openai_chat::OpenaiChatDriver;
use reqwest::header::{ACCEPT, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue, RETRY_AFTER};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::{Duration, SystemTime};
use tokio::time::{Instant, timeout, timeout_at};

const UPSTREAM_HEADERS_TIMEOUT: Duration = Duration::from_secs(60);
const UPSTREAM_EVENT_TIMEOUT: Duration = Duration::from_secs(120);
const UPSTREAM_STREAM_MAX_DURATION: Duration = Duration::from_secs(600);
const MAX_UPSTREAM_ERROR_BYTES: usize = 8 * 1024;
const MAX_SSE_EVENT_BYTES: usize = 2 * 1024 * 1024;
const MAX_PRE_STREAM_RETRIES: usize = 1;
const MAX_RETRY_AFTER: Duration = Duration::from_secs(5);
#[cfg(test)]
const RETRY_DELAY: Duration = Duration::from_millis(10);
#[cfg(not(test))]
const RETRY_DELAY: Duration = Duration::from_millis(400);

#[derive(Debug, PartialEq, Eq)]
pub enum TextEvent {
    Text(String),
    Done,
}

pub type TextStream = BoxStream<'static, Result<TextEvent, KonyacError>>;

#[cfg_attr(test, derive(Default))]
pub struct ChatRequest<'a> {
    pub model: Option<&'a str>,
    pub target_lang: &'a str,
    pub system_prompt: &'a str,
    pub extra_prompt: Option<&'a str>,
    pub history: &'a [ChatMessage<'a>],
    pub text: &'a str,
    pub thinking: Option<ThinkingLevel>,
    pub response_schema: Option<&'a Value>,
    pub cache_key: Option<&'a str>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryRole {
    User,
    Assistant,
}

impl HistoryRole {
    fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Assistant => "assistant",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct ChatMessage<'a> {
    pub role: HistoryRole,
    pub content: &'a str,
}

enum SseAction {
    Text(String),
    Finish(Result<(), KonyacError>),
    TextAndFinish(String, Result<(), KonyacError>),
    Ignore,
}

impl SseAction {
    fn error(code: ErrorCode, message: impl Into<String>) -> Self {
        Self::Finish(Err(KonyacError::new(code, message)))
    }
}

#[derive(Default)]
struct StreamParserState {
    saw_stop: bool,
    refusal_buf: String,
}

enum Driver {
    Openai(OpenaiDriver),
    OpenaiChat(OpenaiChatDriver),
    Anthropic(AnthropicDriver),
    Gemini(GeminiDriver),
}

#[derive(Clone, Copy)]
enum StreamFormat {
    Openai,
    OpenaiChat,
    Anthropic,
    Gemini,
}

#[cfg_attr(test, derive(Default))]
struct DriverRequest<'a> {
    model: &'a str,
    target_lang: &'a str,
    system_prompt: &'a str,
    extra_prompt: Option<&'a str>,
    history: &'a [ChatMessage<'a>],
    text: &'a str,
    thinking: Option<ThinkingLevel>,
    response_schema: Option<&'a Value>,
    cache_key: Option<&'a str>,
}

struct PreparedRequest<'a> {
    endpoint_url: &'a str,
    headers: &'a HeaderMap,
    body: Bytes,
    stream_format: StreamFormat,
}

impl Driver {
    fn new(config: &ServiceConfig) -> Result<Self, String> {
        match config.protocol {
            Protocol::Openai => Ok(Self::Openai(OpenaiDriver::new(config)?)),
            Protocol::OpenaiChat => Ok(Self::OpenaiChat(OpenaiChatDriver::new(config)?)),
            Protocol::Anthropic => Ok(Self::Anthropic(AnthropicDriver::new(config)?)),
            Protocol::Gemini => Ok(Self::Gemini(GeminiDriver::new(config)?)),
        }
    }

    fn prepare_request(
        &self,
        request: DriverRequest<'_>,
    ) -> Result<PreparedRequest<'_>, KonyacError> {
        match self {
            Self::Openai(driver) => driver.prepare_request(request),
            Self::OpenaiChat(driver) => driver.prepare_request(request),
            Self::Anthropic(driver) => driver.prepare_request(request),
            Self::Gemini(driver) => driver.prepare_request(request),
        }
    }
}

impl StreamFormat {
    fn parse_sse(self, state: &mut StreamParserState, event: &Event) -> SseAction {
        if event.event == "ping" {
            return SseAction::Ignore;
        }
        match self {
            Self::Openai => openai::parse_sse_event(&event.event, &event.data),
            Self::OpenaiChat => openai_chat::parse_sse_event(state, &event.event, &event.data),
            Self::Anthropic => anthropic::parse_sse_event(&event.event, &event.data),
            Self::Gemini => gemini::parse_sse_event(&event.event, &event.data),
        }
    }

    fn on_eof(self, state: &mut StreamParserState) -> Result<(), KonyacError> {
        match self {
            Self::OpenaiChat if state.saw_stop => {
                if !state.refusal_buf.is_empty() {
                    return Err(KonyacError::new(
                        ErrorCode::ContentBlocked,
                        std::mem::take(&mut state.refusal_buf),
                    ));
                }
                Ok(())
            }
            _ => Err(KonyacError::new(
                ErrorCode::UpstreamInterrupted,
                "Upstream stream ended before a completion event",
            )),
        }
    }
}

fn serialize_body<T: Serialize>(payload: &T) -> Result<Bytes, KonyacError> {
    serde_json::to_vec(payload)
        .map(Bytes::from)
        .map_err(|error| {
            KonyacError::new(
                ErrorCode::InvalidRequest,
                format!("Failed to serialize upstream request: {error}"),
            )
        })
}

fn combine_system_prompt<'a>(
    system_prompt: &'a str,
    extra_prompt: Option<&'a str>,
) -> Cow<'a, str> {
    match extra_prompt {
        Some(extra) if system_prompt.trim().is_empty() => Cow::Borrowed(extra),
        Some(extra) => Cow::Owned(format!("{system_prompt}\n\n{extra}")),
        None => Cow::Borrowed(system_prompt),
    }
}

fn stream_headers() -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(ACCEPT, HeaderValue::from_static("text/event-stream"));
    headers
}

fn sensitive_header(value: &str) -> Result<HeaderValue, String> {
    let mut header =
        HeaderValue::from_str(value).map_err(|e| format!("Invalid API key header: {e}"))?;
    header.set_sensitive(true);
    Ok(header)
}

fn apply_custom_headers(
    headers: &mut HeaderMap,
    custom: &BTreeMap<String, String>,
) -> Result<(), String> {
    for (name, value) in custom {
        let header_name = HeaderName::from_bytes(name.trim().as_bytes())
            .map_err(|e| format!("Invalid custom header name '{name}': {e}"))?;
        headers.insert(header_name, sensitive_header(value.trim())?);
    }
    Ok(())
}

#[cfg(test)]
fn request_json(request: &reqwest::Request) -> Value {
    serde_json::from_slice(request.body().unwrap().as_bytes().unwrap()).unwrap()
}

#[derive(Debug, Deserialize)]
struct ProviderErrorFields<'a> {
    #[serde(default)]
    code: Option<Value>,
    #[serde(default, rename = "type")]
    err_type: Option<Cow<'a, str>>,
    #[serde(default)]
    status: Option<Value>,
    #[serde(default)]
    message: Option<Cow<'a, str>>,
}

#[derive(Debug, Deserialize)]
struct OwnedProviderErrorFields {
    #[serde(default)]
    code: Option<Value>,
    #[serde(default, rename = "type")]
    err_type: Option<String>,
    #[serde(default)]
    status: Option<Value>,
    #[serde(default)]
    message: Option<String>,
}

#[derive(Debug, Deserialize)]
struct OwnedErrorEnvelope {
    #[serde(default)]
    error: Option<OwnedProviderErrorFields>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum TextOrOther<'a> {
    #[serde(borrow)]
    Str(Cow<'a, str>),
    Other(serde::de::IgnoredAny),
}

fn status_code(status: u64) -> Option<ErrorCode> {
    match status {
        429 | 529 => Some(ErrorCode::RateLimited),
        408 | 504 => Some(ErrorCode::UpstreamTimeout),
        _ => None,
    }
}

fn error_code_from_str(code: &str) -> Option<ErrorCode> {
    match code {
        "rate_limit_exceeded"
        | "rate_limit_error"
        | "RESOURCE_EXHAUSTED"
        | "insufficient_quota"
        | "overloaded_error" => Some(ErrorCode::RateLimited),
        "timeout_error" | "request_timeout" | "DEADLINE_EXCEEDED" | "deadline_exceeded"
        | "gateway_timeout" => Some(ErrorCode::UpstreamTimeout),
        "safety" | "recitation" | "language" | "prohibited_content" | "spii" | "blocklist"
        | "content_blocked" => Some(ErrorCode::ContentBlocked),
        _ => None,
    }
}

fn error_code_from_value(value: &Value) -> Option<ErrorCode> {
    match value {
        Value::String(s) => error_code_from_str(s),
        Value::Number(n) => status_code(n.as_u64()?),
        _ => None,
    }
}

fn provider_error_code_fields(err: &ProviderErrorFields<'_>) -> Option<ErrorCode> {
    err.code
        .as_ref()
        .and_then(error_code_from_value)
        .or_else(|| err.err_type.as_deref().and_then(error_code_from_str))
        .or_else(|| err.status.as_ref().and_then(error_code_from_value))
}

fn provider_error_code_owned(err: &OwnedProviderErrorFields) -> Option<ErrorCode> {
    err.code
        .as_ref()
        .and_then(error_code_from_value)
        .or_else(|| err.err_type.as_deref().and_then(error_code_from_str))
        .or_else(|| err.status.as_ref().and_then(error_code_from_value))
}

fn provider_error_from_fields(provider: &str, err: &ProviderErrorFields<'_>) -> KonyacError {
    let code = provider_error_code_fields(err).unwrap_or(ErrorCode::UpstreamError);
    let message = err.message.as_deref().unwrap_or("Unknown upstream error");
    KonyacError::new(code, format!("{provider} API error: {message}"))
}

#[cfg(test)]
fn provider_error(provider: &str, err: &Value) -> KonyacError {
    let fields = ProviderErrorFields {
        code: err.get("code").cloned(),
        err_type: err.get("type").and_then(Value::as_str).map(Cow::Borrowed),
        status: err.get("status").cloned(),
        message: err
            .get("message")
            .and_then(Value::as_str)
            .map(Cow::Borrowed),
    };
    provider_error_from_fields(provider, &fields)
}

fn extract_error_envelope(body: &str) -> Option<OwnedErrorEnvelope> {
    let trimmed = body.trim_start();
    if trimmed.starts_with('[') {
        let mut arr = serde_json::from_str::<Vec<OwnedErrorEnvelope>>(trimmed).ok()?;
        return arr.drain(..).find(|env| env.error.is_some());
    }
    let env = serde_json::from_str::<OwnedErrorEnvelope>(trimmed).ok()?;
    env.error.is_some().then_some(env)
}

fn upstream_http_error(protocol: Protocol, status: reqwest::StatusCode, body: &str) -> KonyacError {
    let envelope = extract_error_envelope(body);
    let provider_err = envelope.as_ref().and_then(|v| v.error.as_ref());
    let code = status_code(status.as_u16().into())
        .or_else(|| provider_err.and_then(provider_error_code_owned))
        .unwrap_or(ErrorCode::UpstreamError);
    let detail = provider_err
        .and_then(|e| e.message.as_deref())
        .unwrap_or(body)
        .trim();
    let mut message = format!("{protocol} API error ({status})");
    if !detail.is_empty() {
        message.push_str(": ");
        message.push_str(detail);
    }
    KonyacError::new(code, message)
}

async fn upstream_deadline<T>(
    deadline: Instant,
    operation: impl std::future::Future<Output = T>,
    message: &'static str,
) -> Result<T, KonyacError> {
    timeout_at(deadline, operation)
        .await
        .map_err(|_| KonyacError::new(ErrorCode::UpstreamTimeout, message))
}

fn create_http_client() -> Result<reqwest::Client, reqwest::Error> {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .tcp_keepalive(Some(Duration::from_secs(60)))
        .http2_keep_alive_interval(Some(Duration::from_secs(30)))
        .http2_keep_alive_timeout(Duration::from_secs(10))
        .http2_keep_alive_while_idle(false)
        .pool_idle_timeout(Duration::from_secs(60))
        .pool_max_idle_per_host(4)
        .connect_timeout(Duration::from_secs(10))
        .build()
}

fn retry_after_delay(headers: &HeaderMap) -> Option<Duration> {
    let Some(raw) = headers.get(RETRY_AFTER) else {
        return Some(RETRY_DELAY);
    };
    let Ok(raw) = raw.to_str() else {
        return None;
    };
    let trimmed = raw.trim();
    if let Ok(secs) = trimmed.parse::<u64>() {
        let delay = Duration::from_secs(secs);
        return (delay <= MAX_RETRY_AFTER).then_some(delay);
    }
    if let Ok(secs) = trimmed.parse::<f64>()
        && secs.is_finite()
        && secs >= 0.0
        && secs <= MAX_RETRY_AFTER.as_secs_f64()
    {
        return Duration::try_from_secs_f64(secs)
            .ok()
            .filter(|delay| *delay <= MAX_RETRY_AFTER);
    }
    if let Ok(target) = httpdate::parse_http_date(trimmed) {
        let delay = target
            .duration_since(SystemTime::now())
            .unwrap_or(Duration::ZERO);
        return (delay <= MAX_RETRY_AFTER).then_some(delay);
    }
    None
}

fn is_stale_connection_error(err: &reqwest::Error) -> bool {
    let mut current: Option<&(dyn std::error::Error + 'static)> = Some(err);
    while let Some(source) = current {
        if let Some(hyper_err) = source.downcast_ref::<hyper::Error>()
            && (hyper_err.is_incomplete_message()
                || hyper_err.is_closed()
                || hyper_err.is_canceled())
        {
            return true;
        }
        if let Some(io_err) = source.downcast_ref::<std::io::Error>()
            && matches!(
                io_err.kind(),
                std::io::ErrorKind::ConnectionReset
                    | std::io::ErrorKind::ConnectionAborted
                    | std::io::ErrorKind::BrokenPipe
                    | std::io::ErrorKind::UnexpectedEof
            )
        {
            return true;
        }
        current = source.source();
    }
    false
}

async fn read_bounded_error_body(mut response: reqwest::Response) -> String {
    let mut buf = Vec::new();
    let mut truncated = false;
    let _ = timeout(Duration::from_secs(5), async {
        while let Ok(Some(chunk)) = response.chunk().await {
            let remaining = MAX_UPSTREAM_ERROR_BYTES.saturating_sub(buf.len());
            if chunk.len() > remaining {
                buf.extend_from_slice(&chunk[..remaining]);
                truncated = true;
                break;
            }
            buf.extend_from_slice(&chunk);
        }
    })
    .await;

    if truncated {
        let valid_len = match std::str::from_utf8(&buf) {
            Ok(_) => buf.len(),
            Err(err) => err.valid_up_to(),
        };
        buf.truncate(valid_len);
        let mut text = String::from_utf8(buf).unwrap_or_default();
        text.push('…');
        text
    } else {
        String::from_utf8_lossy(&buf).into_owned()
    }
}

struct BoundedSseStream<S> {
    inner: S,
    event_bytes: usize,
    pending_cr: bool,
    line_has_bytes: bool,
}

impl<S> BoundedSseStream<S> {
    fn new(inner: S) -> Self {
        Self {
            inner,
            event_bytes: 0,
            pending_cr: false,
            line_has_bytes: false,
        }
    }

    fn push_and_check(&mut self, chunk: &[u8]) -> Result<(), std::io::Error> {
        for &b in chunk {
            self.event_bytes += 1;
            match b {
                b'\n' => {
                    if self.pending_cr {
                        self.pending_cr = false;
                    } else if !self.line_has_bytes {
                        self.event_bytes = 0;
                    } else {
                        self.line_has_bytes = false;
                    }
                }
                b'\r' => {
                    if !self.line_has_bytes {
                        self.event_bytes = 0;
                    } else {
                        self.line_has_bytes = false;
                    }
                    self.pending_cr = true;
                }
                _ => {
                    self.pending_cr = false;
                    self.line_has_bytes = true;
                }
            }
            if self.event_bytes > MAX_SSE_EVENT_BYTES {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "Upstream SSE event exceeded maximum size limit",
                ));
            }
        }
        Ok(())
    }
}

impl<S, E> Stream for BoundedSseStream<S>
where
    S: Stream<Item = Result<Bytes, E>> + Unpin,
    E: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    type Item = Result<Bytes, Box<dyn std::error::Error + Send + Sync>>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        match Pin::new(&mut self.inner).poll_next(cx) {
            Poll::Ready(Some(Ok(bytes))) => {
                if let Err(err) = self.push_and_check(&bytes) {
                    return Poll::Ready(Some(Err(Box::new(err))));
                }
                Poll::Ready(Some(Ok(bytes)))
            }
            Poll::Ready(Some(Err(err))) => Poll::Ready(Some(Err(err.into()))),
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Pending => Poll::Pending,
        }
    }
}

struct ServiceEntry {
    protocol: Protocol,
    default_thinking: Option<ThinkingLevel>,
    info: ServiceInfo,
    driver: Driver,
}

impl ServiceEntry {
    fn new(config: &ServiceConfig) -> Result<Self, String> {
        Ok(Self {
            protocol: config.protocol,
            default_thinking: config.thinking,
            info: ServiceInfo {
                name: config.name.clone(),
                protocol: config.protocol.to_string(),
                models: config.models.clone(),
                thinking: config.thinking,
            },
            driver: Driver::new(config)?,
        })
    }

    fn resolve_model<'a>(&'a self, model: Option<&'a str>) -> Result<&'a str, KonyacError> {
        let service_name = &self.info.name;
        let models = &self.info.models;
        let Some(model) = model else {
            return models.first().map(String::as_str).ok_or_else(|| {
                KonyacError::new(
                    ErrorCode::ModelNotConfigured,
                    format!("LLM service '{service_name}' has no configured models"),
                )
            });
        };
        if models.iter().any(|m| m == model) {
            Ok(model)
        } else {
            Err(KonyacError::new(
                ErrorCode::ModelNotConfigured,
                format!(
                    "Model '{model}' is not configured for LLM service '{service_name}'. Configured models: {models:?}"
                ),
            ))
        }
    }
}

/// Gateway aggregating multiple LLM backends and streaming responses.
pub struct LlmGateway {
    client: reqwest::Client,
    services: Vec<ServiceEntry>,
}

impl LlmGateway {
    pub fn new(services: &[ServiceConfig]) -> Result<Self, Box<dyn std::error::Error>> {
        let client = create_http_client()?;
        let services = services
            .iter()
            .map(ServiceEntry::new)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self { client, services })
    }

    pub fn list_services(&self) -> impl ExactSizeIterator<Item = &ServiceInfo> {
        self.services.iter().map(|entry| &entry.info)
    }

    pub fn resolve_target<'a>(
        &'a self,
        service: &str,
        model: Option<&'a str>,
        thinking: Option<ThinkingLevel>,
    ) -> Result<(&'a str, &'a str, Option<ThinkingLevel>), KonyacError> {
        let entry = self.resolve_service(service)?;
        let model = entry.resolve_model(model)?;
        Ok((
            entry.info.name.as_str(),
            model,
            thinking.or(entry.default_thinking),
        ))
    }

    pub async fn chat_stream(
        &self,
        service: &str,
        request: ChatRequest<'_>,
    ) -> Result<TextStream, KonyacError> {
        let entry = self.resolve_service(service)?;
        let model = entry.resolve_model(request.model)?;
        let thinking = request.thinking.or(entry.default_thinking);
        let protocol = entry.protocol;

        let prepared = entry.driver.prepare_request(DriverRequest {
            model,
            target_lang: request.target_lang,
            system_prompt: request.system_prompt,
            extra_prompt: request.extra_prompt,
            history: request.history,
            text: request.text,
            thinking,
            response_schema: request.response_schema,
            cache_key: request.cache_key,
        })?;
        let headers_deadline = Instant::now() + UPSTREAM_HEADERS_TIMEOUT;

        let (response, stream_format) = {
            let mut attempt = 0;
            loop {
                let req_builder = self
                    .client
                    .post(prepared.endpoint_url)
                    .headers(prepared.headers.clone())
                    .header(CONTENT_TYPE, "application/json")
                    .body(prepared.body.clone());

                let send_result = upstream_deadline(
                    headers_deadline,
                    req_builder.send(),
                    "Timed out waiting for upstream response headers",
                )
                .await?;

                match send_result {
                    Ok(response) if response.status().is_success() => {
                        break (response, prepared.stream_format);
                    }
                    Ok(response) => {
                        let status = response.status();
                        let retry_delay = (attempt < MAX_PRE_STREAM_RETRIES
                            && matches!(status.as_u16(), 429 | 502 | 503 | 504 | 529))
                        .then(|| retry_after_delay(response.headers()))
                        .flatten()
                        .filter(|delay| {
                            headers_deadline
                                .checked_duration_since(Instant::now())
                                .is_some_and(|remaining| *delay < remaining)
                        });
                        if let Some(delay) = retry_delay {
                            attempt += 1;
                            drop(response);
                            if !delay.is_zero() {
                                tokio::time::sleep(delay).await;
                            }
                            continue;
                        }
                        let err_body = read_bounded_error_body(response).await;
                        return Err(upstream_http_error(protocol, status, &err_body));
                    }
                    Err(e) => {
                        let can_retry = attempt < MAX_PRE_STREAM_RETRIES
                            && !e.is_timeout()
                            && (e.is_connect() || is_stale_connection_error(&e))
                            && headers_deadline
                                .checked_duration_since(Instant::now())
                                .is_some_and(|remaining| RETRY_DELAY < remaining);
                        if can_retry {
                            attempt += 1;
                            tokio::time::sleep(RETRY_DELAY).await;
                            continue;
                        }
                        let code = if e.is_timeout() {
                            ErrorCode::UpstreamTimeout
                        } else {
                            ErrorCode::UpstreamError
                        };
                        return Err(KonyacError::new(code, format!("HTTP request failed: {e}")));
                    }
                }
            }
        };

        let event_stream = BoundedSseStream::new(response.bytes_stream()).eventsource();
        let stream_deadline = Instant::now() + UPSTREAM_STREAM_MAX_DURATION;

        struct StreamState<S> {
            upstream: Option<S>,
            parser: StreamParserState,
            pending_finish: Option<Result<(), KonyacError>>,
        }

        let initial_state = StreamState {
            upstream: Some(event_stream),
            parser: StreamParserState::default(),
            pending_finish: None,
        };

        let text_stream =
            futures_util::stream::try_unfold(initial_state, move |mut state| async move {
                if let Some(finish_res) = state.pending_finish.take() {
                    finish_res?;
                    return Ok(Some((TextEvent::Done, state)));
                }
                let Some(mut upstream) = state.upstream.take() else {
                    return Ok(None);
                };

                let now = Instant::now();
                let Some(remaining_total) = stream_deadline.checked_duration_since(now) else {
                    return Err(KonyacError::new(
                        ErrorCode::UpstreamTimeout,
                        "Upstream translation stream exceeded maximum duration",
                    ));
                };
                let step_deadline = now + UPSTREAM_EVENT_TIMEOUT.min(remaining_total);

                upstream_deadline(
                    step_deadline,
                    async {
                        while let Some(event) = upstream.next().await {
                            let event = event.map_err(|e| {
                                KonyacError::new(
                                    ErrorCode::UpstreamInterrupted,
                                    format!("SSE stream read error: {e}"),
                                )
                            })?;
                            match stream_format.parse_sse(&mut state.parser, &event) {
                                SseAction::Ignore => continue,
                                SseAction::Text(text) => {
                                    state.upstream = Some(upstream);
                                    return Ok(Some((TextEvent::Text(text), state)));
                                }
                                SseAction::Finish(result) => {
                                    result?;
                                    return Ok(Some((TextEvent::Done, state)));
                                }
                                SseAction::TextAndFinish(text, result) => {
                                    state.pending_finish = Some(result);
                                    return Ok(Some((TextEvent::Text(text), state)));
                                }
                            }
                        }
                        stream_format.on_eof(&mut state.parser)?;
                        Ok(Some((TextEvent::Done, state)))
                    },
                    "Timed out waiting for upstream translation data",
                )
                .await?
            });

        Ok(text_stream.boxed())
    }

    fn resolve_service(&self, service: &str) -> Result<&ServiceEntry, KonyacError> {
        self.services
            .iter()
            .find(|entry| entry.info.name == service)
            .ok_or_else(|| {
                let available: Vec<_> = self.list_services().map(|info| &info.name).collect();
                KonyacError::new(
                    ErrorCode::ServiceNotConfigured,
                    format!("LLM service '{service}' not found. Available services: {available:?}"),
                )
            })
    }
}
