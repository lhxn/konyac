#[cfg(test)]
mod tests;
mod unix;

use crate::api::{
    ErrorCode, HealthResponse, KonyacError, MAX_REQUEST_BODY_BYTES, SSE_DONE, SSE_ERROR,
    SSE_UNTRANSLATABLE, TranslateRequest, UNTRANSLATABLE_SENTINEL, UntranslatablePayload,
};
use crate::cache::{CacheKey, MAX_CACHED_VALUE_BYTES, TranslationCache};
use crate::config::{
    CacheConfig, Config, LimitsConfig, ServerConfig, split_tcp_addr, tcp_authorization,
};
use crate::logging::{log_debug, log_error, log_info, log_warn};
use crate::translation::{TranslationEvent, TranslationService};
use axum::body::to_bytes;
use axum::extract::{DefaultBodyLimit, Request, State};
use axum::http::{HeaderValue, StatusCode, header, uri::Authority};
use axum::middleware::{self, Next};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use bytes::Bytes;
use futures_util::StreamExt;
use reqwest::Url;
use std::borrow::Cow;
use std::collections::VecDeque;
use std::future::IntoFuture;
use std::net::{IpAddr, SocketAddr};
use std::os::unix::net::UnixDatagram;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};
use subtle::ConstantTimeEq;
use tokio::net::{TcpListener, UnixListener};
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore, watch};

const SHUTDOWN_DRAIN_TIMEOUT: Duration = Duration::from_secs(10);
const BODY_READ_TIMEOUT: Duration = Duration::from_secs(30);
const DOWNSTREAM_SEND_TIMEOUT: Duration = Duration::from_secs(30);
const RELOAD_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_SSE_QUEUE_ITEMS: usize = 32;
const MAX_SSE_QUEUE_BYTES: usize = 512 * 1024;
const MAX_UNTRANSLATABLE_BYTES: usize = 2048;

pub struct DaemonState {
    pub translation: TranslationService,
    pub health_json: Bytes,
    pub cache: Option<Arc<TranslationCache>>,
}

impl DaemonState {
    pub fn new(translation: TranslationService, cache_cfg: &CacheConfig) -> Self {
        let health_json = build_health_json(&translation);
        let cache = TranslationCache::from_config(cache_cfg).map(Arc::new);
        Self {
            translation,
            health_json,
            cache,
        }
    }
}

#[derive(Clone)]
pub(crate) struct AppState {
    snapshot: Arc<RwLock<Arc<DaemonState>>>,
    semaphore: Arc<Semaphore>,
}

impl AppState {
    fn new(daemon: DaemonState, max_concurrent: usize) -> Self {
        Self {
            snapshot: Arc::new(RwLock::new(Arc::new(daemon))),
            semaphore: Arc::new(Semaphore::new(max_concurrent)),
        }
    }

    fn current(&self) -> Arc<DaemonState> {
        Arc::clone(&self.snapshot.read().unwrap_or_else(|e| e.into_inner()))
    }

    fn replace(&self, next: DaemonState) {
        let mut guard = self.snapshot.write().unwrap_or_else(|e| e.into_inner());
        *guard = Arc::new(next);
    }
}

#[derive(Clone)]
struct PermitSlot(Arc<Mutex<Option<OwnedSemaphorePermit>>>);

pub struct ReloadConfig {
    pub config_path: Option<PathBuf>,
    pub server: ServerConfig,
    pub limits: LimitsConfig,
}

fn build_health_json(service: &TranslationService) -> Bytes {
    let payload = HealthResponse {
        status: "ok".into(),
        version: env!("CARGO_PKG_VERSION").into(),
        target_lang: service.target_lang().to_owned(),
        services: service.list_services().cloned().collect(),
    };
    Bytes::from(serde_json::to_vec(&payload).unwrap_or_else(|_| b"{}".to_vec()))
}

fn error_response(status: StatusCode, error: KonyacError) -> Response {
    (status, Json(error)).into_response()
}

fn translation_error(route: &'static str, error: KonyacError) -> Response {
    let status = match error.code {
        ErrorCode::InvalidRequest
        | ErrorCode::ServiceNotConfigured
        | ErrorCode::ModelNotConfigured => StatusCode::BAD_REQUEST,
        ErrorCode::RateLimited => StatusCode::TOO_MANY_REQUESTS,
        ErrorCode::UpstreamTimeout => StatusCode::GATEWAY_TIMEOUT,
        _ => StatusCode::BAD_GATEWAY,
    };
    if status.is_server_error() || status == StatusCode::TOO_MANY_REQUESTS {
        log_warn!(
            "route={route} status={} code={:?}",
            status.as_u16(),
            error.code
        );
    }
    error_response(status, error)
}

async fn admission_middleware(
    State(state): State<AppState>,
    mut request: Request,
    next: Next,
) -> Response {
    let Ok(permit) = state.semaphore.clone().try_acquire_owned() else {
        log_warn!("route=POST_/translate status=429 code=rate_limited reason=concurrency_limit");
        return error_response(
            StatusCode::TOO_MANY_REQUESTS,
            KonyacError::new(
                ErrorCode::RateLimited,
                "Too many concurrent translation requests",
            ),
        );
    };
    request
        .extensions_mut()
        .insert(PermitSlot(Arc::new(Mutex::new(Some(permit)))));
    next.run(request).await
}

async fn handle_health(State(state): State<AppState>) -> Response {
    let snapshot = state.current();
    (
        StatusCode::OK,
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        )],
        snapshot.health_json.clone(),
    )
        .into_response()
}

fn is_valid_mime_token(s: &str) -> bool {
    !s.is_empty()
        && s.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b'!' | b'#' | b'$' | b'&' | b'-' | b'^' | b'_' | b'.' | b'+'
                )
        })
}

fn is_valid_quoted_string(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.len() < 2 || bytes[0] != b'"' || bytes[bytes.len() - 1] != b'"' {
        return false;
    }
    let mut escaped = false;
    for &b in &bytes[1..bytes.len() - 1] {
        if escaped {
            if !b.is_ascii() || b < 0x20 && b != b'\t' {
                return false;
            }
            escaped = false;
        } else if b == b'\\' {
            escaped = true;
        } else if b == b'"' || (b < 0x20 && b != b'\t') || b == 0x7f {
            return false;
        }
    }
    !escaped
}

fn is_json_content_type(headers: &axum::http::HeaderMap) -> bool {
    let Some(content_type) = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
    else {
        return false;
    };
    let mut parts = content_type.split(';');
    let media_type = parts.next().unwrap_or("").trim();
    let Some((ty, subtype)) = media_type.split_once('/') else {
        return false;
    };
    if !ty.eq_ignore_ascii_case("application") {
        return false;
    }
    let valid_subtype = if subtype.eq_ignore_ascii_case("json") {
        true
    } else if let Some((prefix, suffix)) = subtype.rsplit_once('+') {
        suffix.eq_ignore_ascii_case("json") && is_valid_mime_token(prefix)
    } else {
        false
    };
    if !valid_subtype {
        return false;
    }
    for param in parts {
        let param = param.trim();
        let Some((key, val)) = param.split_once('=') else {
            return false;
        };
        if !is_valid_mime_token(key.trim()) {
            return false;
        }
        let val = val.trim();
        if !is_valid_mime_token(val) && !is_valid_quoted_string(val) {
            return false;
        }
    }
    true
}

struct BoundedWriter {
    buf: Vec<u8>,
    limit: usize,
}

impl std::io::Write for BoundedWriter {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        if self.buf.len().saturating_add(data.len()) > self.limit {
            return Err(std::io::Error::new(
                std::io::ErrorKind::WriteZero,
                "cache key budget exceeded",
            ));
        }
        self.buf.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn try_build_cache_key(
    cache: &TranslationCache,
    prepared: &crate::translation::PreparedTranslation<'_>,
) -> Option<CacheKey> {
    if !prepared.history.is_empty() {
        return None;
    }
    let base_bytes = std::mem::size_of::<CacheKey>()
        + prepared.service.len()
        + prepared.model.len()
        + prepared.target_lang.len()
        + prepared.system_prompt.len()
        + prepared.extra_prompt.as_ref().map_or(0, String::len)
        + prepared.text.len();
    if base_bytes >= cache.max_bytes() {
        return None;
    }
    let json_schema = match prepared.json_schema {
        Some(schema) => {
            let mut writer = BoundedWriter {
                buf: Vec::new(),
                limit: cache.max_bytes().saturating_sub(base_bytes),
            };
            serde_json::to_writer(&mut writer, schema).ok()?;
            Some(String::from_utf8(writer.buf).ok()?)
        }
        None => None,
    };
    Some(CacheKey {
        service: prepared.service.to_owned(),
        model: prepared.model.to_owned(),
        target_lang: prepared.target_lang.to_owned(),
        thinking: prepared.thinking,
        system_prompt: prepared.system_prompt.as_ref().to_owned(),
        extra_prompt: prepared.extra_prompt.clone(),
        json_schema,
        allow_untranslatable_sentinel: prepared.uses_builtin_prompt
            && prepared.json_schema.is_none()
            && prepared.history.is_empty(),
        text: prepared.text.to_owned(),
    })
}

struct SseQueueInner {
    items: VecDeque<(Result<Event, axum::Error>, usize)>,
    queued_bytes: usize,
    finished: bool,
    closed: bool,
}

const MAX_PREFIX_BUFFER_BYTES: usize = 4096;

enum TranslationPrefix {
    PassThrough,
    Buffering(String),
    Untranslatable { message: String, truncated: bool },
}

fn push_bounded_reason(dst: &mut String, truncated: &mut bool, incoming: &str) {
    if *truncated {
        return;
    }
    let slice = if dst.is_empty() {
        incoming.trim_start()
    } else {
        incoming
    };
    for ch in slice.chars() {
        if dst.len().saturating_add(ch.len_utf8()) > MAX_UNTRANSLATABLE_BYTES {
            *truncated = true;
            break;
        }
        dst.push(ch);
    }
}

impl TranslationPrefix {
    fn receive(&mut self, chunk: String) -> Option<String> {
        match self {
            Self::PassThrough => Some(chunk),
            Self::Buffering(buf) => {
                buf.push_str(&chunk);
                let trimmed = buf.trim_start();
                if let Some(rest) = trimmed.strip_prefix(UNTRANSLATABLE_SENTINEL) {
                    if rest.chars().next().is_some_and(char::is_whitespace) {
                        let mut message = String::new();
                        let mut truncated = false;
                        push_bounded_reason(&mut message, &mut truncated, rest);
                        *self = Self::Untranslatable { message, truncated };
                        None
                    } else if rest.is_empty() {
                        None
                    } else {
                        let text = std::mem::take(buf);
                        *self = Self::PassThrough;
                        Some(text)
                    }
                } else if trimmed.is_empty() {
                    if buf.len() >= MAX_PREFIX_BUFFER_BYTES {
                        Some(std::mem::take(buf))
                    } else {
                        None
                    }
                } else if UNTRANSLATABLE_SENTINEL.starts_with(trimmed) {
                    None
                } else {
                    let text = std::mem::take(buf);
                    *self = Self::PassThrough;
                    Some(text)
                }
            }
            Self::Untranslatable { message, truncated } => {
                push_bounded_reason(message, truncated, &chunk);
                None
            }
        }
    }
}

struct SseQueue {
    inner: Mutex<SseQueueInner>,
    item_notify: Notify,
    space_notify: Notify,
    send_timeout: Duration,
}

impl SseQueue {
    fn new(send_timeout: Duration) -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(SseQueueInner {
                items: VecDeque::new(),
                queued_bytes: 0,
                finished: false,
                closed: false,
            }),
            item_notify: Notify::new(),
            space_notify: Notify::new(),
            send_timeout,
        })
    }

    async fn push_message(&self, text: String, service: &str, model: &str) -> bool {
        let encoded_bytes = text.len().saturating_add(8).saturating_add(
            text.bytes()
                .filter(|&b| b == b'\n')
                .count()
                .saturating_mul(6),
        );
        self.push(
            Ok(Event::default().data(text)),
            encoded_bytes,
            service,
            model,
        )
        .await
    }

    async fn push_terminal(
        &self,
        item: Result<Event, axum::Error>,
        event_bytes: usize,
        service: &str,
        model: &str,
    ) {
        if self.push(item, event_bytes, service, model).await {
            self.drain(service, model).await;
        }
    }

    async fn push(
        &self,
        item: Result<Event, axum::Error>,
        event_bytes: usize,
        service: &str,
        model: &str,
    ) -> bool {
        let mut item = Some(item);
        let wait = async {
            loop {
                let notified = self.space_notify.notified();
                {
                    let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                    if inner.closed {
                        return false;
                    }
                    let has_room = inner.items.is_empty()
                        || (inner.items.len() < MAX_SSE_QUEUE_ITEMS
                            && inner.queued_bytes.saturating_add(event_bytes)
                                <= MAX_SSE_QUEUE_BYTES);
                    if has_room {
                        if let Some(ev) = item.take() {
                            inner.queued_bytes = inner.queued_bytes.saturating_add(event_bytes);
                            inner.items.push_back((ev, event_bytes));
                        }
                        self.item_notify.notify_one();
                        return true;
                    }
                }
                notified.await;
            }
        };

        if let Ok(sent) = tokio::time::timeout(self.send_timeout, wait).await {
            sent
        } else {
            {
                let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                inner.closed = true;
                inner.items.clear();
                inner.queued_bytes = 0;
            }
            self.item_notify.notify_one();
            log_warn!(
                "route=POST_/translate service={service} model={model} status=aborted reason=downstream_stalled"
            );
            false
        }
    }

    fn finish(&self) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.finished = true;
        self.item_notify.notify_one();
    }

    async fn drain(&self, service: &str, model: &str) {
        let wait = async {
            loop {
                let notified = self.space_notify.notified();
                {
                    let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                    if inner.closed || inner.items.is_empty() {
                        return;
                    }
                }
                notified.await;
            }
        };
        if tokio::time::timeout(self.send_timeout, wait).await.is_err() {
            {
                let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                inner.closed = true;
                inner.items.clear();
                inner.queued_bytes = 0;
            }
            self.item_notify.notify_one();
            log_warn!(
                "route=POST_/translate service={service} model={model} status=aborted reason=downstream_drain_stalled"
            );
        }
    }

    async fn receiver_closed(&self) {
        loop {
            let notified = self.space_notify.notified();
            if self.inner.lock().unwrap_or_else(|e| e.into_inner()).closed {
                return;
            }
            notified.await;
        }
    }
}

struct SseReceiver {
    queue: Arc<SseQueue>,
}

impl SseReceiver {
    async fn recv(&self) -> Option<Result<Event, axum::Error>> {
        loop {
            let notified = self.queue.item_notify.notified();
            {
                let mut inner = self.queue.inner.lock().unwrap_or_else(|e| e.into_inner());
                if let Some((ev, bytes)) = inner.items.pop_front() {
                    inner.queued_bytes = inner.queued_bytes.saturating_sub(bytes);
                    self.queue.space_notify.notify_one();
                    return Some(ev);
                }
                if inner.closed || inner.finished {
                    return None;
                }
            }
            notified.await;
        }
    }
}

impl Drop for SseReceiver {
    fn drop(&mut self) {
        {
            let mut inner = self.queue.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.closed = true;
            inner.items.clear();
            inner.queued_bytes = 0;
        }
        self.queue.space_notify.notify_one();
    }
}

async fn extract_translate_request(
    request: Request,
) -> Result<(TranslateRequest, Option<OwnedSemaphorePermit>), Box<Response>> {
    let (mut parts, body) = request.into_parts();
    let permit = parts
        .extensions
        .remove::<PermitSlot>()
        .and_then(|slot| slot.0.lock().ok().and_then(|mut g| g.take()));

    if !is_json_content_type(&parts.headers) {
        return Err(Box::new(error_response(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            KonyacError::new(
                ErrorCode::InvalidRequest,
                "Expected request with `Content-Type: application/json`",
            ),
        )));
    }

    let bytes =
        match tokio::time::timeout(BODY_READ_TIMEOUT, to_bytes(body, MAX_REQUEST_BODY_BYTES)).await
        {
            Ok(Ok(bytes)) => bytes,
            Ok(Err(err)) => {
                let msg = err.to_string();
                let status = if msg.contains("length limit") {
                    StatusCode::PAYLOAD_TOO_LARGE
                } else {
                    StatusCode::BAD_REQUEST
                };
                return Err(Box::new(error_response(
                    status,
                    KonyacError::new(ErrorCode::InvalidRequest, msg),
                )));
            }
            Err(_) => {
                return Err(Box::new(error_response(
                    StatusCode::REQUEST_TIMEOUT,
                    KonyacError::new(
                        ErrorCode::InvalidRequest,
                        "Timed out reading translation request body",
                    ),
                )));
            }
        };

    let body_str = std::str::from_utf8(&bytes).map_err(|_| {
        Box::new(error_response(
            StatusCode::BAD_REQUEST,
            KonyacError::new(
                ErrorCode::InvalidRequest,
                "Failed to decode the request body as UTF-8",
            ),
        ))
    })?;

    let req: TranslateRequest = serde_json::from_str(body_str).map_err(|err| {
        let status = if err.is_data() {
            StatusCode::UNPROCESSABLE_ENTITY
        } else {
            StatusCode::BAD_REQUEST
        };
        Box::new(error_response(
            status,
            KonyacError::new(
                ErrorCode::InvalidRequest,
                format!("Failed to deserialize the JSON body into the target type: {err}"),
            ),
        ))
    })?;

    Ok((req, permit))
}

async fn handle_translate(State(state): State<AppState>, request: Request) -> Response {
    let (req, permit) = match extract_translate_request(request).await {
        Ok(parsed) => parsed,
        Err(response) => return *response,
    };

    let started = Instant::now();
    let snapshot = state.current();
    let prepared = match snapshot.translation.prepare(&req) {
        Ok(prepared) => prepared,
        Err(error) => return translation_error("POST /translate", error),
    };

    let service_name = prepared.service.to_owned();
    let model_name = prepared.model.to_owned();

    let cache_key = snapshot
        .cache
        .as_deref()
        .and_then(|cache| try_build_cache_key(cache, &prepared));

    if !req.no_cache
        && let (Some(cache), Some(key)) = (&snapshot.cache, cache_key.as_ref())
        && let Some(hit) = cache.get(key)
    {
        drop(permit);
        let total_ms = started.elapsed().as_millis();
        log_info!(
            "route=POST_/translate service={service_name} model={model_name} status=ok cached=true total_ms={total_ms}"
        );
        let events = futures_util::stream::iter([
            Ok::<_, serde_json::Error>(Event::default().data(hit.as_ref())),
            Ok(Event::default().event(SSE_DONE).data("[DONE]")),
        ]);
        return Sse::new(events)
            .keep_alive(KeepAlive::default())
            .into_response();
    }

    let has_json_schema = prepared.json_schema.is_some();
    let allow_untranslatable_sentinel = prepared.uses_builtin_prompt
        && prepared.json_schema.is_none()
        && prepared.history.is_empty();
    let text_stream = match snapshot.translation.execute(prepared).await {
        Ok(stream) => stream,
        Err(error) => return translation_error("POST /translate", error),
    };

    let queue = SseQueue::new(DOWNSTREAM_SEND_TIMEOUT);
    let producer_queue = queue.clone();
    let cache_ctx = snapshot.cache.clone().zip(cache_key);
    tokio::spawn(async move {
        let mut stream = text_stream;
        let mut accumulated = cache_ctx.as_ref().map(|_| String::new());
        let mut cache_ctx = cache_ctx;
        let mut first_token_ms = None;
        let mut prefix = if allow_untranslatable_sentinel {
            TranslationPrefix::Buffering(String::new())
        } else {
            TranslationPrefix::PassThrough
        };

        loop {
            let next_event = tokio::select! {
                biased;
                _ = producer_queue.receiver_closed() => break,
                item = stream.next() => item,
            };
            let Some(item) = next_event else {
                break;
            };
            match item {
                Ok(TranslationEvent::Text(chunk)) => {
                    if first_token_ms.is_none() {
                        first_token_ms = Some(started.elapsed().as_millis());
                    }
                    if let Some(buf) = accumulated.as_mut() {
                        if buf.len().saturating_add(chunk.len()) <= MAX_CACHED_VALUE_BYTES {
                            buf.push_str(&chunk);
                        } else {
                            accumulated = None;
                            cache_ctx = None;
                        }
                    }
                    let message = prefix.receive(chunk);
                    if matches!(prefix, TranslationPrefix::Untranslatable { .. }) {
                        accumulated = None;
                        cache_ctx = None;
                    }
                    if let Some(message) = message
                        && !producer_queue
                            .push_message(message, &service_name, &model_name)
                            .await
                    {
                        break;
                    }
                }
                Ok(TranslationEvent::Done) => {
                    let status = match prefix {
                        TranslationPrefix::Untranslatable { message, .. } => {
                            let message = match message.trim() {
                                "" => "Input cannot be translated.",
                                message => message,
                            };
                            let event = Event::default().event(SSE_UNTRANSLATABLE).json_data(
                                UntranslatablePayload {
                                    r#type: Cow::Borrowed(SSE_UNTRANSLATABLE),
                                    message: message.to_owned(),
                                },
                            );
                            if !producer_queue
                                .push(event, 128 + 6 * message.len(), &service_name, &model_name)
                                .await
                            {
                                break;
                            }
                            SSE_UNTRANSLATABLE
                        }
                        TranslationPrefix::Buffering(buf)
                            if buf.trim() == UNTRANSLATABLE_SENTINEL =>
                        {
                            let message = "Input cannot be translated.";
                            let event = Event::default().event(SSE_UNTRANSLATABLE).json_data(
                                UntranslatablePayload {
                                    r#type: Cow::Borrowed(SSE_UNTRANSLATABLE),
                                    message: message.to_owned(),
                                },
                            );
                            if !producer_queue
                                .push(event, 128 + 6 * message.len(), &service_name, &model_name)
                                .await
                            {
                                break;
                            }
                            SSE_UNTRANSLATABLE
                        }
                        TranslationPrefix::Buffering(buf) if !buf.is_empty() => {
                            if !producer_queue
                                .push_message(buf, &service_name, &model_name)
                                .await
                            {
                                break;
                            }
                            "ok"
                        }
                        _ => "ok",
                    };
                    let total_ms = started.elapsed().as_millis();
                    let ttft_ms = first_token_ms.unwrap_or(total_ms);
                    log_info!(
                        "route=POST_/translate service={} model={} status={status} cached=false ttft_ms={ttft_ms} total_ms={total_ms}",
                        service_name,
                        model_name
                    );
                    if status == "ok"
                        && let (Some((cache, key)), Some(value)) =
                            (cache_ctx.take(), accumulated.take())
                        && (!has_json_schema
                            || serde_json::from_str::<serde_json::Value>(value.trim()).is_ok())
                    {
                        cache.insert(key, value);
                    }
                    producer_queue
                        .push_terminal(
                            Ok(Event::default().event(SSE_DONE).data("[DONE]")),
                            64,
                            &service_name,
                            &model_name,
                        )
                        .await;
                    break;
                }
                Err(error) => {
                    if let TranslationPrefix::Buffering(buf) = prefix
                        && !buf.is_empty()
                        && !producer_queue
                            .push_message(buf, &service_name, &model_name)
                            .await
                    {
                        break;
                    }
                    let total_ms = started.elapsed().as_millis();
                    log_warn!(
                        "route=POST_/translate service={} model={} status=stream_error code={:?} total_ms={total_ms}",
                        service_name,
                        model_name,
                        error.code
                    );
                    producer_queue
                        .push_terminal(
                            Event::default().event(SSE_ERROR).json_data(error),
                            256,
                            &service_name,
                            &model_name,
                        )
                        .await;
                    break;
                }
            }
        }
        drop(permit);
        producer_queue.finish();
    });

    let receiver = SseReceiver { queue };
    let sse_stream = futures_util::stream::unfold(receiver, |rx| async move {
        rx.recv().await.map(|event| (event, rx))
    });

    Sse::new(sse_stream)
        .keep_alive(KeepAlive::default())
        .into_response()
}

/// Builds the Axum router.
fn build_router(state: AppState) -> Router {
    let translate_route = post(handle_translate)
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            admission_middleware,
        ))
        .layer(DefaultBodyLimit::max(MAX_REQUEST_BODY_BYTES));

    Router::new()
        .route("/health", get(handle_health))
        .route("/translate", translate_route)
        .with_state(state)
}

#[cfg(test)]
fn build_test_router(service: TranslationService) -> Router {
    build_test_router_with_limits(service, LimitsConfig::default(), CacheConfig::default())
}

#[cfg(test)]
fn build_test_router_with_limits(
    service: TranslationService,
    limits: LimitsConfig,
    cache_cfg: CacheConfig,
) -> Router {
    let state = AppState::new(DaemonState::new(service, &cache_cfg), limits.max_concurrent);
    build_router(state)
}

fn normalized_host(host: &str) -> &str {
    host.trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
}

fn is_loopback_host(host: &str) -> bool {
    let host = normalized_host(host);
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.to_canonical().is_loopback())
}

fn loopback_authority(authority: &Authority) -> bool {
    is_loopback_host(authority.host())
}

fn same_loopback_origin(origin_url: &Url, effective_authority: &Authority) -> bool {
    if !matches!(origin_url.scheme(), "http" | "https") {
        return false;
    }
    let Some(origin_host) = origin_url.host_str() else {
        return false;
    };
    if !is_loopback_host(origin_host) {
        return false;
    }
    if !normalized_host(origin_host)
        .eq_ignore_ascii_case(normalized_host(effective_authority.host()))
    {
        return false;
    }
    let auth_port = effective_authority.port_u16().unwrap_or(80);
    origin_url.port_or_known_default() == Some(auth_port)
}

async fn tcp_access(
    State(authorization): State<Option<HeaderValue>>,
    request: Request,
    next: Next,
) -> Response {
    if let Some(expected) = authorization {
        let authorized = request
            .headers()
            .get(header::AUTHORIZATION)
            .and_then(|header| header.to_str().ok())
            .and_then(|header| header.split_once(' '))
            .is_some_and(|(scheme, token)| {
                scheme.eq_ignore_ascii_case("bearer")
                    && expected
                        .as_bytes()
                        .strip_prefix(b"Bearer ")
                        .is_some_and(|expected| bool::from(token.as_bytes().ct_eq(expected)))
            });
        if !authorized {
            let mut response = error_response(
                StatusCode::UNAUTHORIZED,
                KonyacError::new(ErrorCode::Unauthorized, "Bearer token required"),
            );
            response
                .headers_mut()
                .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
            return response;
        }
    } else {
        let mut host_headers = request.headers().get_all(header::HOST).iter();
        let host_authority = match (host_headers.next(), host_headers.next()) {
            (_, Some(_)) => {
                return error_response(
                    StatusCode::FORBIDDEN,
                    KonyacError::new(ErrorCode::Forbidden, "Duplicate Host header is not allowed"),
                );
            }
            (Some(raw_host), None) => match Authority::try_from(raw_host.as_bytes()) {
                Ok(auth) if loopback_authority(&auth) => Some(auth),
                _ => {
                    return error_response(
                        StatusCode::FORBIDDEN,
                        KonyacError::new(ErrorCode::Forbidden, "A valid loopback Host is required"),
                    );
                }
            },
            (None, None) => None,
        };

        let uri_authority = request.uri().authority();
        if let Some(uri_auth) = uri_authority {
            if !loopback_authority(uri_auth) {
                return error_response(
                    StatusCode::FORBIDDEN,
                    KonyacError::new(ErrorCode::Forbidden, "A loopback Host is required"),
                );
            }
            if let Some(host_auth) = host_authority.as_ref()
                && !uri_auth.as_str().eq_ignore_ascii_case(host_auth.as_str())
            {
                return error_response(
                    StatusCode::FORBIDDEN,
                    KonyacError::new(ErrorCode::Forbidden, "Conflicting URI authority and Host"),
                );
            }
        }

        let Some(effective_authority) = uri_authority.or(host_authority.as_ref()) else {
            return error_response(
                StatusCode::FORBIDDEN,
                KonyacError::new(ErrorCode::Forbidden, "A loopback Host is required"),
            );
        };

        let mut origin_headers = request.headers().get_all(header::ORIGIN).iter();
        match (origin_headers.next(), origin_headers.next()) {
            (_, Some(_)) => {
                return error_response(
                    StatusCode::FORBIDDEN,
                    KonyacError::new(
                        ErrorCode::Forbidden,
                        "Duplicate Origin header is not allowed",
                    ),
                );
            }
            (Some(raw_origin), None) => {
                let valid = raw_origin
                    .to_str()
                    .ok()
                    .and_then(|s| Url::parse(s).ok())
                    .is_some_and(|url| same_loopback_origin(&url, effective_authority));
                if !valid {
                    return error_response(
                        StatusCode::FORBIDDEN,
                        KonyacError::new(ErrorCode::Forbidden, "Cross-origin request rejected"),
                    );
                }
            }
            (None, None) => {}
        }

        let mut fetch_site_headers = request.headers().get_all("sec-fetch-site").iter();
        match (fetch_site_headers.next(), fetch_site_headers.next()) {
            (_, Some(_)) => {
                return error_response(
                    StatusCode::FORBIDDEN,
                    KonyacError::new(
                        ErrorCode::Forbidden,
                        "Duplicate Sec-Fetch-Site header is not allowed",
                    ),
                );
            }
            (Some(raw_site), None) => {
                let allowed = raw_site.to_str().ok().is_some_and(|s| {
                    let s = s.trim();
                    s.eq_ignore_ascii_case("same-origin") || s.eq_ignore_ascii_case("none")
                });
                if !allowed {
                    return error_response(
                        StatusCode::FORBIDDEN,
                        KonyacError::new(ErrorCode::Forbidden, "Cross-site fetch rejected"),
                    );
                }
            }
            (None, None) => {}
        }
    }
    next.run(request).await
}

pub struct BoundServer {
    app_state: AppState,
    router: Router,
    tcp_listener: Option<TcpListener>,
    tcp_addr: Option<SocketAddr>,
    authorization: Option<HeaderValue>,
    unix_listener: Option<UnixListener>,
    unix_path: Option<PathBuf>,
    _socket_guard: Option<unix::SocketGuard>,
}

impl BoundServer {
    /// Binds TCP / Unix socket listeners and validates access configuration.
    #[cfg(test)]
    pub async fn bind(
        service: TranslationService,
        server_cfg: &ServerConfig,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        Self::bind_with_options(
            service,
            server_cfg,
            &LimitsConfig::default(),
            &CacheConfig::default(),
        )
        .await
    }

    pub async fn bind_with_options(
        service: TranslationService,
        server_cfg: &ServerConfig,
        limits_cfg: &LimitsConfig,
        cache_cfg: &CacheConfig,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let app_state = AppState::new(
            DaemonState::new(service, cache_cfg),
            limits_cfg.max_concurrent,
        );
        let router = build_router(app_state.clone());

        let (tcp_listener, tcp_addr, authorization) = if let Some(tcp) = &server_cfg.tcp {
            let authorization = tcp_authorization()?;
            let (host, port) = split_tcp_addr(tcp)?;
            let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host, port)).await?.collect();
            if addrs.is_empty() {
                return Err(format!("TCP listen address '{tcp}' resolved to no addresses").into());
            }
            if authorization.is_none()
                && addrs
                    .iter()
                    .any(|addr| !addr.ip().to_canonical().is_loopback())
            {
                return Err("KONYAC_TCP_TOKEN is required for a non-loopback TCP listener".into());
            }
            let listener = TcpListener::bind(addrs.as_slice()).await?;
            let addr = listener.local_addr()?;
            (Some(listener), Some(addr), authorization)
        } else {
            (None, None, None)
        };

        let (unix_listener, unix_path, _socket_guard) = if let Some(path) = &server_cfg.unix {
            let (listener, guard) = unix::SocketGuard::bind(path).await?;
            (Some(listener), Some(path.clone()), Some(guard))
        } else {
            (None, None, None)
        };

        if tcp_listener.is_none() && unix_listener.is_none() {
            return Err("No valid server endpoints (TCP or Unix socket) configured to run".into());
        }

        Ok(Self {
            app_state,
            router,
            tcp_listener,
            tcp_addr,
            authorization,
            unix_listener,
            unix_path,
            _socket_guard,
        })
    }

    pub fn tcp_addr(&self) -> Option<SocketAddr> {
        self.tcp_addr
    }

    pub fn tcp_auth_enabled(&self) -> bool {
        self.authorization.is_some()
    }

    pub fn unix_path(&self) -> Option<&Path> {
        self.unix_path.as_deref()
    }

    /// Runs HTTP / IPC servers until a shutdown signal is received, supporting `SIGHUP` reloads.
    pub async fn serve_with_reload(
        self,
        reload_cfg: Option<ReloadConfig>,
        on_signal: impl FnOnce(&'static str) + Send + 'static,
    ) -> std::io::Result<()> {
        let Self {
            app_state,
            router,
            tcp_listener,
            tcp_addr: _,
            authorization,
            unix_listener,
            unix_path: _,
            _socket_guard,
        } = self;

        let (shutdown_tx, shutdown_rx) = watch::channel(());
        let reload_notify = Arc::new(Notify::new());

        let mut sigterm =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
        let mut sighup = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup())?;

        // Notify systemd only after listeners are bound and signal handlers are registered.
        notify_systemd("READY=1");

        let mut reload_shutdown = shutdown_rx.clone();
        let reload_state = app_state.clone();
        let reload_notify_rx = reload_notify.clone();
        let reload_gate = Arc::new(Semaphore::new(1));
        let reload_task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = reload_shutdown.changed() => break,
                    _ = reload_notify_rx.notified() => {
                        let Some(ref cfg_meta) = reload_cfg else {
                            log_warn!("Received SIGHUP, but hot reload is disabled in this mode");
                            continue;
                        };
                        let Ok(reload_permit) = reload_gate.clone().try_acquire_owned() else {
                            log_warn!("Configuration reload already in progress; ignoring SIGHUP");
                            continue;
                        };
                        handle_reload(&reload_state, cfg_meta, reload_permit).await;
                    }
                }
            }
        });

        let signal_tx = shutdown_tx.clone();
        let signal_task = tokio::spawn(async move {
            let ctrl_c = tokio::signal::ctrl_c();
            tokio::pin!(ctrl_c);
            let mut on_signal = Some(on_signal);

            loop {
                tokio::select! {
                    _ = &mut ctrl_c => {
                        notify_systemd("STOPPING=1");
                        if let Some(cb) = on_signal.take() {
                            cb("Ctrl+C (SIGINT)");
                        }
                        let _ = signal_tx.send(());
                        break;
                    }
                    _ = sigterm.recv() => {
                        notify_systemd("STOPPING=1");
                        if let Some(cb) = on_signal.take() {
                            cb("SIGTERM");
                        }
                        let _ = signal_tx.send(());
                        break;
                    }
                    Some(()) = sighup.recv() => {
                        reload_notify.notify_one();
                    }
                }
            }
        });

        let tcp_router = router
            .clone()
            .layer(middleware::from_fn_with_state(authorization, tcp_access));
        let tcp_task = serve_listener(tcp_listener, tcp_router, shutdown_rx.clone(), &shutdown_tx);
        let unix_task = serve_listener(unix_listener, router, shutdown_rx, &shutdown_tx);

        let (tcp_res, unix_res) = tokio::join!(tcp_task, unix_task);
        signal_task.abort();
        reload_task.abort();
        tcp_res?;
        unix_res?;
        Ok(())
    }
}

async fn handle_reload(
    app_state: &AppState,
    cfg_meta: &ReloadConfig,
    reload_permit: OwnedSemaphorePermit,
) {
    notify_systemd("RELOADING=1");
    let config_path = cfg_meta.config_path.clone();
    let result = tokio::time::timeout(
        RELOAD_TIMEOUT,
        tokio::task::spawn_blocking(move || -> Result<(Config, DaemonState), String> {
            let _permit = reload_permit;
            let (cfg, _) = Config::load(config_path.as_deref()).map_err(|e| e.to_string())?;
            let translation = TranslationService::new(&cfg.service, cfg.prompt.clone())
                .map_err(|e| e.to_string())?;
            let next_state = DaemonState::new(translation, &cfg.cache);
            Ok((cfg, next_state))
        }),
    )
    .await;

    match result {
        Ok(Ok(Ok((cfg, next_state)))) => {
            if cfg.server != cfg_meta.server || cfg.limits != cfg_meta.limits {
                log_warn!(
                    "Reloaded configuration, but changes to [server] or [limits] require restarting the daemon"
                );
            }
            app_state.replace(next_state);
            log_info!("Configuration reloaded successfully via SIGHUP");
        }
        Ok(Ok(Err(err))) => {
            log_error!("Configuration reload failed (retaining previous configuration): {err}");
        }
        Ok(Err(err)) => {
            log_error!(
                "Configuration reload task failed (retaining previous configuration): {err}"
            );
        }
        Err(_) => {
            log_error!(
                "Configuration reload timed out after {}s (retaining previous configuration)",
                RELOAD_TIMEOUT.as_secs()
            );
        }
    }
    notify_systemd("READY=1");
}

async fn serve_listener<L: axum::serve::Listener>(
    listener: Option<L>,
    router: Router,
    mut shutdown: watch::Receiver<()>,
    shutdown_tx: &watch::Sender<()>,
) -> std::io::Result<()>
where
    L::Addr: std::fmt::Debug,
{
    let Some(listener) = listener else {
        return Ok(());
    };
    let mut drain_signal = shutdown.clone();
    let server = axum::serve(listener, router)
        .with_graceful_shutdown(async move {
            let _ = drain_signal.changed().await;
        })
        .into_future();
    tokio::pin!(server);
    tokio::select! {
        result = &mut server => {
            if result.is_err() {
                let _ = shutdown_tx.send(());
            }
            result
        }
        _ = shutdown.changed() => {
            if let Ok(result) = tokio::time::timeout(SHUTDOWN_DRAIN_TIMEOUT, &mut server).await {
                result
            } else {
                log_warn!(
                    "Shutdown drain timed out after {}s; closing remaining connections",
                    SHUTDOWN_DRAIN_TIMEOUT.as_secs()
                );
                Ok(())
            }
        }
    }
}

fn notify_systemd(state: &str) {
    let Some(raw_socket) = std::env::var_os("NOTIFY_SOCKET").filter(|v| !v.is_empty()) else {
        return;
    };
    let Ok(sock) = UnixDatagram::unbound() else {
        return;
    };
    let raw_bytes = raw_socket.as_encoded_bytes();
    if let Some(abstract_name) = raw_bytes.strip_prefix(b"@") {
        #[cfg(target_os = "linux")]
        {
            use std::os::linux::net::SocketAddrExt;
            if let Ok(addr) = std::os::unix::net::SocketAddr::from_abstract_name(abstract_name) {
                let _ = sock.send_to_addr(state.as_bytes(), &addr);
            }
        }
        #[cfg(not(target_os = "linux"))]
        let _ = abstract_name;
    } else {
        let path = Path::new(&raw_socket);
        if let Err(err) = sock.send_to(state.as_bytes(), path) {
            log_debug!("Failed to notify systemd socket: {err}");
        }
    }
}
