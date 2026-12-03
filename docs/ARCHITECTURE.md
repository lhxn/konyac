# `konyac` Architecture, Drivers & Operations

Internal architecture, configuration/reload model, LLM protocol drivers, CLI, and invariants for `crates/konyac` (part of the unified Konyac monorepo).

---

## 1. Module Map (`crates/konyac/src/`)

| File | Responsibility |
| :--- | :--- |
| `src/main.rs` | Unix-only compile guard (`#[cfg(not(unix))] compile_error!(...)`), module declarations, delegates to `cli::run()` |
| `src/api.rs` | Wire DTOs (`TranslateRequest`, `HistoryMessage`, `HealthResponse`, `ServiceInfo`, `ThinkingLevel`, `ErrorCode`, `KonyacError`, `UntranslatablePayload`) and size/SSE constants |
| `src/config.rs` | TOML config (`Config`, `ServerConfig`, `LimitsConfig`, `CacheConfig`, `ServiceConfig`, `Protocol`, `PromptConfig`), `#[serde(deny_unknown_fields)]`, safe file read (`O_NONBLOCK`, regular file, `1 MiB` max), secret-redacted errors, `${ENV_VAR}` expansion |
| `src/logging.rs` | Minimal stderr logger (`OnceLock<LogLevel>`): `-v` forces `Debug`; else `KONYAC_LOG` → `RUST_LOG` (supports `konyac=<level>`), default `Warn` |
| `src/cache.rs` | Mutex-protected LRU+TTL `TranslationCache` (`64 KiB` max entry output, lazy TTL expiry + LRU sweep) |
| `src/translation.rs` | `DEFAULT_SYSTEM_PROMPT`, `UNTRANSLATABLE_RULE`, `TranslationService::prepare` / `execute`, request & history normalization |
| `src/llm.rs` | `LlmGateway` HTTP/SSE client (pooling, keepalive, pre-stream retry, `BoundedSseStream`, unified error classifier) |
| `src/llm/{openai,openai_chat,anthropic,gemini}.rs` | Native request builders & SSE event parsers for all 4 LLM protocols (`src/llm/tests.rs` unit tests) |
| `src/server.rs` | Axum HTTP/1 server, `AppState`/`DaemonState`, `admission_middleware`, `tcp_access`, `SseQueue`, `TranslationPrefix`, `SIGHUP` reload, graceful shutdown, systemd `NOTIFY_SOCKET` (`src/server/tests.rs`) |
| `src/server/unix.rs` | Hardened UDS lifecycle (`SocketGuard`, `<socket>.lock` `flock`, `0700`/`0600` perms, stale probe, `< 104` byte path check) |
| `src/client.rs` | `KonyacClient` (lazy `OnceCell` clients, Unix → TCP connect-only fallback, `KONYAC_TCP_TOKEN`, SSE consumer) |
| `src/cli.rs` | `clap` CLI (`konyac`, `konyac serve`, `konyac health`), single-threaded Tokio runtime, `12 MiB` stdin cap |

---

## 2. Runtime, Reload & Lifecycle (`src/cli.rs`, `src/server.rs`)

- **Runtime**: Single-threaded Tokio (`tokio::runtime::Builder::new_current_thread().enable_all()`), `2s` `shutdown_timeout` on CLI exit.
- **Shared State**: `AppState` holds `snapshot: Arc<RwLock<Arc<DaemonState>>>` and `semaphore: Arc<Semaphore>` (shared across TCP + Unix listeners). `DaemonState` owns `TranslationService`, pre-serialized `health_json: Bytes`, and `Option<Arc<TranslationCache>>`.
- **`SIGHUP` Hot-Reload (`handle_reload`)**:
  - Serialized by `Semaphore(1)` (`reload_gate`; overlapping `SIGHUP` signals are skipped with a warning).
  - Runs `Config::load` + `TranslationService::new` + `DaemonState::new` inside `tokio::task::spawn_blocking` bounded by `RELOAD_TIMEOUT = 15s`.
  - **Atomically hot-reloaded**: `[[service]]`, `[prompt]`, cached `/health` JSON, and `[cache]` (creates a fresh empty cache).
  - **Restart-only**: `[server]` (listener addresses), `[limits]` (`max_concurrent`), and `KONYAC_TCP_TOKEN` (logs warning on reload if `[server]` or `[limits]` changed).
  - On load/validation/timeout failure, keeps the previous `DaemonState` snapshot.
- **Systemd `Type=notify`**: Sends `READY=1` after bind & signal registration, `RELOADING=1` → `READY=1` around `SIGHUP`, `STOPPING=1` on `SIGINT`/`SIGTERM`. Supports filesystem paths and Linux abstract `@name` sockets (`#[cfg(target_os = "linux")]`).
- **Shutdown**: `SIGINT`/`SIGTERM` broadcasts shutdown; listeners drain via `axum::serve(...).with_graceful_shutdown(...)` bounded by `SHUTDOWN_DRAIN_TIMEOUT = 10s`. `SocketGuard::drop` unlinks the Unix socket only when `(dev, ino)` still matches.

---

## 3. LLM Protocol Drivers (`src/llm.rs`, `src/llm/*.rs`, `src/config.rs`)

### Common Driver Rules
- **Custom headers (`[[service]].headers`)**: Trimmed keys/values, `${ENV_VAR}` expansion (fails on missing/empty/unclosed), rejects empty values, case-insensitive duplicates, and reserved headers (`accept`, `content-type`, `content-length`, `transfer-encoding`, `host`). Marked `set_sensitive(true)` and inserted after default auth/Accept/version headers.
- **Error classification (`src/llm.rs`)**:
  - HTTP `429`/`529` → `RateLimited`; `408`/`504` → `UpstreamTimeout`.
  - JSON error envelopes (`{"error": ...}` or `[{"error": ...}]`): maps `rate_limit_*`/`RESOURCE_EXHAUSTED`/`insufficient_quota`/`overloaded_error`/`429`/`529` → `RateLimited`; `timeout_error`/`request_timeout`/`DEADLINE_EXCEEDED`/`gateway_timeout`/`408`/`504` → `UpstreamTimeout`; `safety`/`recitation`/`language`/`prohibited_content`/`spii`/`blocklist`/`content_blocked` → `ContentBlocked`; others → `UpstreamError`.

### Protocol Matrix

| Protocol | URL Resolution | Auth / Fixed Headers | `thinking` | `max_tokens` | `prompt_cache` / `cache_key` | `json_schema` | `history` & Stream Notes |
| :--- | :--- | :--- | :--- | :--- | :--- | :--- | :--- |
| **`openai`** (`openai.rs`, Responses) | Empty path + host `api.openai.com` → `/v1/responses`; ends with `/responses` → keep; else `<path>/responses` | `Authorization: Bearer <key>` | `reasoning.effort`: `minimal\|low\|medium\|high` | `max_output_tokens` | `prompt_cache_key`: req `cache_key`, else `"konyac:{service}:{model}:{target_lang}"` when `prompt_cache = true` | `text.format`: `{ type: "json_schema", name: "structured_output", schema }` | `store: false`; emits `response.output_text.delta`; finishes on `response.completed` |
| **`openai-chat`** (`openai_chat.rs`) | Empty path → `/v1/chat/completions`; ends with `/chat/completions` → keep; else `<path>/chat/completions` | `Authorization: Bearer <key>` | `reasoning_effort`: `minimal\|low\|medium\|high` | Host `api.openai.com` → `max_completion_tokens`; other hosts → `max_tokens` | Ignored | `response_format`: `{ type: "json_schema", json_schema: { name: "structured_output", schema } }` | Buffers `delta.refusal` (4096B cap); requires `finish_reason == "stop"` or `[DONE]` |
| **`anthropic`** (`anthropic.rs`) | Empty path + host `api.anthropic.com` → `/v1/messages`; ends with `/messages` → keep; else `<path>/messages` | `anthropic-version: 2026-10-21`; `x-api-key: <key>` | `output_config.effort`: `Minimal\|Low`→`"low"`, `Medium`→`"medium"`, `High`→`"high"` | `max_tokens` (defaults to `8192`) | `prompt_cache = true`: `[base (ephemeral), extra? (uncached)]` + last history `ephemeral`; `cache_key` ignored | `output_config.format`: `{ type: "json_schema", schema }` | Strict: `history[0].role` must be `user` & non-blank content; finishes on `message_stop` |
| **`gemini`** (`gemini.rs`, Interactions) | Ends with `/interactions` → keep; ends with `/v1` or `/v1beta` → `<path>/interactions`; else `<path>/v1/interactions` | `x-goog-api-key: <key>` | `generation_config.thinking_level`: `minimal\|low\|medium\|high` | `generation_config.max_output_tokens` | Ignored | `response_format`: `{ type: "text", mime_type: "application/json", schema }` | Strips `"models/"` prefix; `store: false`; `system_instruction`; finishes on `interaction.completed` (`status == "completed"`) |

---

## 4. CLI & Packaging (`src/cli.rs`, `packaging/`)

- **Commands**:
  - `konyac [-t/--target] [-s/--service] [-m/--model] [--thinking] [-e/--extra] [-c/--config] [--endpoint] [TEXT]...` (reads UTF-8 stdin up to `12 MiB` when `[TEXT]` omitted & `!is_terminal()`; use `konyac -- health` for words matching subcommands; prints trailing `\n` on TTY output).
  - `konyac serve [--tcp <ADDR>] [-u/--unix <PATH>] [-v/--verbose]` (`--tcp`/`-u` override only the specified endpoint via `ServerConfig::apply_overrides`, keeping any other configured listener active).
  - `konyac health`
- **Packaging**: `packaging/systemd/konyac.service` (`Type=notify`, `ExecReload=/bin/kill -HUP $MAINPID`, `RUST_LOG=info`) and `packaging/aur/PKGBUILD` (`konyac-bin`).

---

## 5. Key Invariants & Pitfalls

1. **Unix-only crate**: Does not compile on Windows (`compile_error!` in `src/main.rs`). Linux abstract `NOTIFY_SOCKET` support is `#[cfg(target_os = "linux")]`.
2. **Strict config vs forward-compatible wire DTOs**: Config structs use `#[serde(deny_unknown_fields)]`, while `TranslateRequest` omits it and `ErrorCode` uses `#[serde(other)] Unknown`.
3. **Secret redaction in config errors**: `format_toml_error` and `redact_url_for_error` (`src/config.rs`) never echo TOML excerpts or URL credentials/paths/queries so inline API keys cannot leak into logs or stderr.
4. **Single-threaded runtime blocking guard**: Blocking disk I/O during runtime (such as `SIGHUP` config reload) must run inside `tokio::task::spawn_blocking`.
5. **URL path auto-prefix asymmetry**: `openai` and `anthropic` prepend `/v1` only when path is empty *and* host is `api.openai.com` / `api.anthropic.com`; `openai-chat` prepends `/v1/chat/completions` for *any* empty path; `gemini` appends `/v1/interactions` unless path already ends with `/v1`, `/v1beta`, or `/interactions`.
6. **Test helpers & env vars**: `RETRY_DELAY` is `10ms` under `#[cfg(test)]` vs `400ms` in production (`src/llm.rs`). Tests modifying env vars in Rust 2024 use `unsafe { std::env::set_var/remove_var }` with unique test-only variable names.
7. **`README.md` vs canonical code**: `src/` and `docs/API_SPEC.md` are authoritative (`README.md` omits `event: untranslatable` and mixes `openai` / `openai-chat` in its DeepSeek `/health` example).
