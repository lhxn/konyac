# `konyac` HTTP / SSE API & Client Contract (`API_SPEC`)

This document is the canonical specification for the `konyac` daemon (`v0.1.1`) HTTP/IPC APIs, SSE streaming semantics, endpoint discovery rules, authentication, caching, and error contracts.

- Canonical owner repository: `konyac`
- Wire DTOs & constants: `src/api.rs`
- Endpoint discovery & config validation: `src/config.rs`
- Reference client: `src/client.rs`
- Server admission, TCP security, SSE queue & sentinel filtering: `src/server.rs`
- Unix socket hardening: `src/server/unix.rs`
- Prompt/request validation: `src/translation.rs`
- Cache: `src/cache.rs`

Scope: `konyac` is a pure UTF-8 text translation and structured-output gateway daemon (Unix-only: Linux / macOS). It does not accept images or multimodal payloads.

---

## 1. Endpoint Discovery & Connection Rules

### 1.1 Resolution Order (`src/config.rs`, `src/client.rs`)
1. **Explicit endpoint override**: `--endpoint <URL>` or `KONYAC_ENDPOINT`:
   - Accepted forms:
     - `unix:/path/to.sock`
     - `http://host[:port]` or `https://host[:port]` (bare `host:port` defaults to `http://`)
   - Rejects userinfo (`user:pass@`), non-root paths (anything other than `""` or `"/"`), query strings, and fragments.
   - When an explicit endpoint is set, **no fallback** is used.
2. **Configuration file `[server]`**:
   - Path: `-c/--config <FILE>` or `KONYAC_CONFIG`, otherwise `$XDG_CONFIG_HOME/konyac/config.toml` or `$HOME/.config/konyac/config.toml`.
   - Clients call `ServerConfig::load_for_client`, which parses only `[server]` (does not require `[[service]]` or API key env vars).
   - Missing default config file falls back to `ServerConfig::default()`; missing explicit `-c`/`KONYAC_CONFIG` file returns an error.
   - Default `[server]` when omitted:
     - **Unix socket (`primary`)**: `$XDG_RUNTIME_DIR/konyac.sock` (when set and non-empty), otherwise `$TMPDIR/konyac-<geteuid>/konyac.sock`.
     - **TCP (`fallback`)**: `127.0.0.1:16742`.
   - At least one of `unix` or `tcp` must be enabled.
3. **Unix → TCP Fallback**:
   - When both `unix` and `tcp` are configured, clients try Unix first and fall back to TCP **only** on connect failure (`ClientError::DaemonUnreachable` / `reqwest::Error::is_connect()`), never on HTTP 4xx/5xx or stream errors.

### 1.2 Reference HTTP Client Rules (`src/client.rs`)
- Lazy `OnceCell` `reqwest::Client` per endpoint (`http1_only()` for UDS using `http://localhost` as virtual base URL).
- Disables proxies (`.no_proxy()`), HTTP redirects (`Policy::none()`), and automatic retries (`retry::never()`).
- Timeouts:
  - Connect & `/health` total timeout: `10s` (`CONNECT_TIMEOUT`)
  - SSE read & inter-event idle timeout: `135s` (`STREAM_TIMEOUT`)
- Client pre-checks serialized `TranslateRequest` JSON byte length `<= 16 MiB` before sending.
- Attaches `Authorization: Bearer <KONYAC_TCP_TOKEN>` to the TCP client whenever TCP is primary or fallback.

---

## 2. Authentication & Transport Security

### 2.1 Unix Domain Socket (`src/server/unix.rs`)
- Served without TCP host/origin middleware; access relies on filesystem permissions:
  - Parent directory created recursively with mode `0700`; rejects untrusted symlinks/owners (must be current euid or `root`) and group/world-writable directories without sticky bit (`mode & 0o022 == 0 || mode & 0o1000 != 0`).
  - Canonical socket path length must be `< 104` bytes (max `103` bytes for macOS `sun_path` portability).
  - Acquires exclusive `flock` (`File::try_lock`) on `<socket>.lock` (`O_NOFOLLOW | O_NONBLOCK`, mode `0600`, regular file owned by current euid).
  - Probes any existing socket owned by current euid with `1s` connect timeout; unlinks stale socket only on `ConnectionRefused` with matching `(dev, ino)`; refuses non-socket files or live sockets.
  - Creates raw socket with `FD_CLOEXEC`, executes `bind` → `chmod 0600` → `listen(128)` (avoids connect-before-chmod race and process-wide `umask` mutation).

### 2.2 TCP Listener Security (`src/server.rs`, `src/config.rs`)
- **With `KONYAC_TCP_TOKEN`**:
  - Must be non-empty ASCII graphic characters (`0x21..=0x7e`, no whitespace).
  - **Mandatory** whenever the TCP bind address resolves to any non-loopback IP (binding fails otherwise).
  - `tcp_access` requires `Authorization: Bearer <token>` (case-insensitive `bearer`, constant-time compare via `subtle::ConstantTimeEq`). Missing/invalid token returns `401 Unauthorized` (`unauthorized`) with `WWW-Authenticate: Bearer`. Host/Origin/Sec-Fetch-Site checks are bypassed when Bearer auth is active.
- **Without `KONYAC_TCP_TOKEN` (loopback-only)**:
  - `tcp_access` rejects with `403 Forbidden` (`forbidden`) on:
    - Duplicate `Host` headers, missing loopback authority, invalid/non-loopback `Host` or URI authority, or conflicting URI authority vs `Host` (loopback = `localhost` or canonical loopback IP after stripping `[...]` and trailing `.`).
    - Duplicate `Origin` headers, or `Origin` not using `http`/`https` or not matching effective loopback host + port (default authority port `80`).
    - Duplicate `Sec-Fetch-Site` headers, or any value other than `same-origin` or `none` (case-insensitive).
  - Never sends `Access-Control-Allow-Origin`.

---

## 3. HTTP Endpoints

### 3.1 `GET /health`
- Bypasses `/translate` `admission_middleware` (only `tcp_access` applies on TCP).
- Returns `200 OK`, `Content-Type: application/json`, pre-serialized `HealthResponse`:
  ```json
  {
    "status": "ok",
    "version": "0.1.1",
    "target_lang": "zh-CN",
    "services": [
      {
        "name": "deepseek",
        "protocol": "openai-chat",
        "models": ["deepseek-flash"],
        "thinking": "low"
      }
    ]
  }
  ```
- `protocol`: `"openai" | "openai-chat" | "anthropic" | "gemini"`.
- `thinking` (optional, omitted when `None`): `"minimal" | "low" | "medium" | "high"`.
- Startup with zero `[[service]]` entries is valid; `/health` reports `"services": []` and `/translate` returns `400 service_not_configured`.

### 3.2 `POST /translate`
- **Admission & Body Limits**:
  - `admission_middleware` runs as a `route_layer` on `/translate` and calls `semaphore.try_acquire_owned()` **before polling the request body** (`[limits].max_concurrent`, default `32`, valid `1..=1024`, shared across TCP and Unix). Exhaustion returns `429 Too Many Requests` (`rate_limited`). Permit is held until cache hit completion or SSE producer task exit.
  - `Content-Type` validation (`is_json_content_type`): accepts `application/json` or `application/<valid-mime-token>+json` (case-insensitive) with valid `key=value` parameters; otherwise `415 Unsupported Media Type` (`invalid_request`).
  - Max JSON body: `16 MiB` (`MAX_REQUEST_BODY_BYTES`) → `413 Payload Too Large` (`invalid_request`).
  - Body read timeout: `30s` (`BODY_READ_TIMEOUT`) → `408 Request Timeout` (`invalid_request`).
  - Invalid UTF-8 or JSON syntax → `400 Bad Request` (`invalid_request`); JSON field type mismatch (`err.is_data()`) → `422 Unprocessable Entity` (`invalid_request`).
  - Note: `TranslateRequest` intentionally omits `#[serde(deny_unknown_fields)]` for forward compatibility.

- **Request Body (`TranslateRequest`, `src/api.rs`)**:
  ```rust
  pub struct TranslateRequest {
      pub text: String,                    // #[serde(default)], required non-blank
      pub target_lang: Option<String>,
      pub system: Option<String>,
      pub extra: Option<String>,
      pub history: Option<Vec<HistoryMessage>>,
      pub service: Option<String>,
      pub model: Option<String>,
      pub thinking: Option<ThinkingLevel>, // "minimal" | "low" | "medium" | "high"
      pub json_schema: Option<serde_json::Value>,
      pub cache_key: Option<String>,
      pub no_cache: bool,                   // #[serde(default)], bypasses daemon cache lookup
  }

  pub struct HistoryMessage {
      pub role: String,    // "user" | "assistant" | "model" (alias for "assistant")
      pub content: String,
  }
  ```

- **Field Validation & Semantics (`src/translation.rs`)**:
  - `text`: required (`text.trim().is_empty()` → `400 invalid_request`). Raw untrimmed `text` is sent to the LLM.
  - `target_lang`, `service`, `model`, `system`, `cache_key`: if `Some`, trimmed value must be non-empty (else `400 invalid_request`).
  - `system`: overrides built-in/configured prompt template; replaces `{target_lang}` if present (**does not require** `{target_lang}`, unlike config `[prompt].system`).
  - `extra`: blank/whitespace is silently ignored (`None`); non-empty trimmed value is prefixed with `"Additional instructions and context (...):\n"` and substitutes `{target_lang}` if present. On `anthropic` with `prompt_cache = true`, sent as a separate uncached system block.
  - `model`: if `Some`, must exist in the selected service's `models` (`400 model_not_configured` otherwise).
  - `history`: `role` trimmed case-insensitively (`"user"` → `User`, `"assistant" | "model"` → `Assistant`; invalid role → `400 invalid_request`). When selected service uses `protocol = "anthropic"`, `history[0].role` must be `"user"` and all `history[i].content` must be non-blank (else `400 invalid_request`).
  - `cache_key`: forwarded only by `openai` (Responses API) as `prompt_cache_key`.

---

## 4. SSE Streaming Protocol, Backpressure & Untranslatable Sentinel

### 4.1 Events (`200 OK`, `text/event-stream`, Axum `KeepAlive::default()`)
- **Text chunk** (default `message` event): `data: <text_chunk>` — append verbatim; never strip leading/trailing whitespace.
- **Normal completion**: `event: done` + `data: [DONE]`.
  - Clients must treat EOF without `event: done` as a truncation error (`Stream ended before a completion event`), not success.
- **In-stream error**: `event: error` + `data: {"code":"<ErrorCode>","error":"<message>"}` (no `done` event follows). Any buffered prefix text in `TranslationPrefix::Buffering` is flushed as a `message` event before emitting `event: error`.
- **Untranslatable input**: `event: untranslatable` + `data: {"type":"untranslatable","message":"<reason>"}`, followed by `event: done` + `data: [DONE]`.

### 4.2 `[[KONYAC_UNTRANSLATABLE]]` Sentinel Rules (`src/translation.rs`, `src/server.rs`)
- Sentinel rule (`UNTRANSLATABLE_RULE`) and prefix filter (`TranslationPrefix`) are active **only when all 4 conditions hold**:
  1. Daemon uses built-in prompt (`[prompt].system` is `None`),
  2. Request `system` is `None`,
  3. Request `json_schema` is `None`,
  4. Request `history` is empty.
- When active, `TranslationPrefix::Buffering` buffers leading whitespace (up to `MAX_PREFIX_BUFFER_BYTES = 4096`) and candidate prefix characters:
  - Triggers `event: untranslatable` on exact `[[KONYAC_UNTRANSLATABLE]]` followed by whitespace (explanation trimmed, UTF-8 capped at `MAX_UNTRANSLATABLE_BYTES = 2048`), or bare sentinel at stream `Done` (defaults message to `"Input cannot be translated."`).
  - Non-whitespace immediately following the sentinel passes through untouched as normal translation text.
- **Never cached**: entering `Untranslatable` clears buffered cache accumulation; only `status == "ok"` streams enter `[cache]`.

### 4.3 Backpressure, Drop-to-Cancel & Upstream Retries (`src/server.rs`, `src/llm.rs`)
- **Downstream `SseQueue`**: bounded to `MAX_SSE_QUEUE_ITEMS = 32` items and `MAX_SSE_QUEUE_BYTES = 512 KiB` estimated wire size (an empty queue always admits the first item). Push/drain stall exceeding `DOWNSTREAM_SEND_TIMEOUT = 30s` aborts the producer.
- **Drop-to-cancel**: dropping the HTTP response closes `SseQueue`, wakes `producer_queue.receiver_closed()`, and `tokio::select!` (`biased`) immediately drops the upstream LLM stream and releases the admission semaphore permit.
- **Upstream timeouts & pre-stream retry**:
  - Connect timeout: `10s`; headers deadline: `60s` total across up to `MAX_PRE_STREAM_RETRIES = 1` retry (2 attempts max).
  - Pre-stream retry triggers on HTTP `429 | 502 | 503 | 504 | 529` honoring `Retry-After <= 5s` (integer/float secs or HTTP-date; default `400ms` in prod, `10ms` in `#[cfg(test)]`; skips retry if `Retry-After > 5s` or unparseable) and on non-timeout connect / stale-socket disconnect errors.
  - Upstream error body read: `5s` timeout, max `8 KiB`.
  - Upstream stream: `120s` inter-event idle timeout, `600s` max total duration, `2 MiB` max single SSE event (`BoundedSseStream`).

---

## 5. Error Codes & Caching

### 5.1 `ErrorCode` & HTTP Status Mapping (`src/api.rs`, `src/server.rs`)
All non-2xx HTTP JSON bodies and SSE `event: error` payloads share `KonyacError { code: ErrorCode, error: String }`:

| HTTP Status | `ErrorCode` (`snake_case`) | Meaning |
| :--- | :--- | :--- |
| `400` | `invalid_request` | Blank `text` / overrides, bad `history` role or Anthropic rule, malformed UTF-8 / JSON syntax |
| `400` | `service_not_configured` | No configured services or unknown `service` |
| `400` | `model_not_configured` | Requested `model` not configured under selected `service` |
| `401` | `unauthorized` | Missing or invalid `KONYAC_TCP_TOKEN` Bearer header on TCP |
| `403` | `forbidden` | Non-loopback/duplicate/invalid `Host` or authority, cross-origin `Origin` / `Sec-Fetch-Site` on unauthenticated TCP |
| `408` | `invalid_request` | Request body read exceeded `30s` |
| `413` | `invalid_request` | Request body exceeded `16 MiB` |
| `415` | `invalid_request` | Missing or non-JSON `Content-Type` |
| `422` | `invalid_request` | JSON field type mismatch (`err.is_data()`) |
| `429` | `rate_limited` | `[limits].max_concurrent` exhausted, or upstream `429`/`529`/quota/overload |
| `504` | `upstream_timeout` | Upstream connect/headers (`60s`), inter-event (`120s`), or total stream (`600s`) timed out |
| `502` | `output_truncated` / `content_blocked` / `upstream_interrupted` / `upstream_error` | Upstream protocol/stream failures (mid-stream errors arrive as HTTP `200` + `event: error`) |
| (client fallback) | `unknown` | `#[serde(other)]` forward-compatible fallback for unrecognized future codes |

### 5.2 In-Memory `[cache]` (`src/cache.rs`, `src/config.rs`, `src/server.rs`)
- Disabled by default (`max_entries = 0`, `ttl_secs = 300`, `max_bytes = 4 MiB`). When enabled: `1 <= ttl_secs <= 31_536_000`, `max_bytes >= 4096`.
- Eligibility: `history.is_empty()`, non-empty `status == "ok"` output `<= MAX_CACHED_VALUE_BYTES (64 KiB)`, valid JSON when `json_schema` is set, and `key.byte_len() + value.len() <= max_bytes`.
- `CacheKey`: `(service, model, target_lang, thinking, system_prompt, extra_prompt, json_schema, allow_untranslatable_sentinel, text)`. Request `cache_key` is **not** part of the daemon cache key. Setting `no_cache = true` bypasses reading from `[cache]` and refreshes the cached value on completion.
- Cache hit streams the full cached output as a single `message` event followed immediately by `event: done`.
- `SIGHUP` builds a fresh `TranslationCache` instance, clearing prior cached entries.
