use super::*;
use crate::api::HealthResponse;
use crate::config::{PromptConfig, Protocol, ServiceConfig, bearer_authorization};
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use serde_json::{Value, json};
use tower::ServiceExt;

fn test_router() -> Router {
    test_router_with_upstream("http://[")
}

fn test_router_with_upstream(url: &str) -> Router {
    let mut service = ServiceConfig::test("test-service", Protocol::Openai, url);
    service.models = vec!["qwen2.5:7b".into()];
    build_test_router(TranslationService::new(&[service], PromptConfig::default()).unwrap())
}

async fn send(app: &Router, req: Request<Body>) -> (StatusCode, Vec<u8>) {
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = to_bytes(res.into_body(), 4096).await.unwrap();
    (status, bytes.to_vec())
}

fn translate_request(body: Value) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri("/translate")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap()
}

async fn post_translate(app: &Router, body: Value) -> (StatusCode, Vec<u8>) {
    send(app, translate_request(body)).await
}

async fn spawn_mock(app: Router) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    addr
}

fn upstream_delta(delta: &str) -> Result<Event, std::convert::Infallible> {
    Ok(Event::default()
        .json_data(json!({"type":"response.output_text.delta","delta":delta}))
        .unwrap())
}

fn upstream_done() -> Result<Event, std::convert::Infallible> {
    Ok(Event::default().data(r#"{"type":"response.completed"}"#))
}

#[test]
fn translation_prefix_preserves_normal_text() {
    let mut prefix = TranslationPrefix::Buffering(String::new());
    assert_eq!(prefix.receive(" \t[".into()), None);
    assert_eq!(prefix.receive("OK]".into()).as_deref(), Some(" \t[OK]"));
    assert_eq!(
        prefix.receive(UNTRANSLATABLE_SENTINEL.into()).as_deref(),
        Some(UNTRANSLATABLE_SENTINEL)
    );

    let mut prefix = TranslationPrefix::Buffering(String::new());
    let spaces = " ".repeat(MAX_PREFIX_BUFFER_BYTES);
    assert_eq!(prefix.receive(spaces.clone()), Some(spaces));
    assert_eq!(prefix.receive("[[KONYAC_UNTRANSLATABLE]] bad".into()), None);
    assert!(matches!(prefix, TranslationPrefix::Untranslatable { .. }));

    // 4,095 leading spaces followed by the exact sentinel in the next chunk must still hold until separator arrives.
    let mut split_ws = TranslationPrefix::Buffering(String::new());
    assert_eq!(
        split_ws.receive(" ".repeat(MAX_PREFIX_BUFFER_BYTES - 1)),
        None
    );
    assert_eq!(split_ws.receive(UNTRANSLATABLE_SENTINEL.into()), None);
    assert_eq!(split_ws.receive(" bad input".into()), None);
    assert!(matches!(
        split_ws,
        TranslationPrefix::Untranslatable { ref message, .. } if message == "bad input"
    ));

    // A literal path or identifier without whitespace after the sentinel passes through untouched.
    let mut path_prefix = TranslationPrefix::Buffering(String::new());
    assert_eq!(path_prefix.receive(UNTRANSLATABLE_SENTINEL.into()), None);
    assert_eq!(
        path_prefix.receive("/README.md".into()).as_deref(),
        Some("[[KONYAC_UNTRANSLATABLE]]/README.md")
    );
    assert!(matches!(path_prefix, TranslationPrefix::PassThrough));
}

#[test]
fn translation_prefix_caps_the_explanation_at_a_utf8_boundary() {
    let mut prefix = TranslationPrefix::Buffering(String::new());
    assert_eq!(prefix.receive("  [[".into()), None);
    assert_eq!(prefix.receive("KONYAC_UNTRANSLATABLE]]  输入".into()), None);
    assert_eq!(
        prefix.receive("乱码".repeat(MAX_UNTRANSLATABLE_BYTES)),
        None
    );
    // Once truncated, a subsequent ASCII chunk does NOT slip past the boundary.
    assert_eq!(prefix.receive("trailing".into()), None);
    let TranslationPrefix::Untranslatable { message, truncated } = prefix else {
        panic!("expected an untranslatable explanation");
    };
    assert!(truncated);
    assert!(message.starts_with("输入乱码"));
    assert_eq!(message.len(), MAX_UNTRANSLATABLE_BYTES - 2);
}

#[tokio::test]
async fn translate_detects_split_sentinel_and_skips_cache() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let hits = Arc::new(AtomicUsize::new(0));
    let upstream_hits = hits.clone();
    let upstream = Router::new().route(
        "/responses",
        post(move || {
            upstream_hits.fetch_add(1, Ordering::SeqCst);
            async {
                Sse::new(futures_util::stream::iter([
                    upstream_delta("[["),
                    upstream_delta("KONYAC_UNTRANSLATABLE]] "),
                    upstream_delta("输入为无意义乱码"),
                    upstream_done(),
                ]))
            }
        }),
    );
    let addr = spawn_mock(upstream).await;
    let service = ServiceConfig::test("srv", Protocol::Openai, &format!("http://{addr}"));
    let app = build_test_router_with_limits(
        TranslationService::new(&[service], PromptConfig::default()).unwrap(),
        LimitsConfig { max_concurrent: 1 },
        CacheConfig {
            max_entries: 8,
            ttl_secs: 60,
            max_bytes: 8192,
        },
    );

    for expected_hits in 1..=2 {
        let (status, body) = post_translate(&app, json!({"text":"asdkjg"})).await;
        assert_eq!(status, StatusCode::OK);
        let payload = std::str::from_utf8(&body)
            .unwrap()
            .strip_prefix("event: untranslatable\ndata: ")
            .unwrap()
            .strip_suffix("\n\nevent: done\ndata: [DONE]\n\n")
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(payload).unwrap(),
            json!({"type":"untranslatable","message":"输入为无意义乱码"})
        );
        assert_eq!(hits.load(Ordering::SeqCst), expected_hits);
    }

    for payload in [
        json!({"text":"asdkjg","json_schema":{"type":"object","properties":{},"additionalProperties":false}}),
        json!({"text":"asdkjg","history":[{"role":"user","content":"previous turn"}]}),
    ] {
        let (status, body) = post_translate(&app, payload).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            std::str::from_utf8(&body).unwrap(),
            "data: [[\n\ndata: KONYAC_UNTRANSLATABLE]] \n\ndata: 输入为无意义乱码\n\nevent: done\ndata: [DONE]\n\n"
        );
    }
    // Bare sentinel followed by Done must emit untranslatable and must not poison cache.
    let bare_hits = Arc::new(AtomicUsize::new(0));
    let bare_hits_srv = bare_hits.clone();
    let bare_upstream = Router::new().route(
        "/responses",
        post(move || {
            bare_hits_srv.fetch_add(1, Ordering::SeqCst);
            async {
                Sse::new(futures_util::stream::iter([
                    upstream_delta(UNTRANSLATABLE_SENTINEL),
                    upstream_done(),
                ]))
            }
        }),
    );
    let bare_addr = spawn_mock(bare_upstream).await;
    let bare_svc = ServiceConfig::test("srv", Protocol::Openai, &format!("http://{bare_addr}"));
    let bare_app = build_test_router_with_limits(
        TranslationService::new(&[bare_svc], PromptConfig::default()).unwrap(),
        LimitsConfig { max_concurrent: 1 },
        CacheConfig {
            max_entries: 8,
            ttl_secs: 60,
            max_bytes: 8192,
        },
    );
    for expected_hits in 1..=2 {
        let (status, body) = post_translate(&bare_app, json!({"text":"???"})).await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            std::str::from_utf8(&body)
                .unwrap()
                .starts_with("event: untranslatable\n")
        );
        assert_eq!(bare_hits.load(Ordering::SeqCst), expected_hits);
    }
}

#[tokio::test]
async fn translate_flushes_normal_text_before_upstream_done() {
    let (finish, wait_for_finish) = tokio::sync::oneshot::channel();
    let wait_for_finish = Arc::new(Mutex::new(Some(wait_for_finish)));
    let upstream = Router::new().route(
        "/responses",
        post(move || {
            let wait_for_finish = wait_for_finish.lock().unwrap().take().unwrap();
            async move {
                Sse::new(
                    futures_util::stream::iter([upstream_delta("Hello world")]).chain(
                        futures_util::stream::once(async move {
                            wait_for_finish.await.unwrap();
                            upstream_done()
                        }),
                    ),
                )
            }
        }),
    );
    let addr = spawn_mock(upstream).await;
    let app = test_router_with_upstream(&format!("http://{addr}"));
    let response = app
        .oneshot(translate_request(json!({"text":"hello"})))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let mut body = response.into_body().into_data_stream();
    let first_chunk = tokio::time::timeout(Duration::from_secs(5), body.next())
        .await
        .expect("normal text should arrive while upstream completion is gated")
        .unwrap()
        .unwrap();
    assert_eq!(first_chunk, "data: Hello world\n\n");
    finish.send(()).unwrap();
    assert_eq!(
        body.next().await.unwrap().unwrap(),
        "event: done\ndata: [DONE]\n\n"
    );
    assert!(body.next().await.is_none());
}

#[tokio::test]
async fn translate_flushes_short_bracket_outputs() {
    let upstream = Router::new().route(
        "/responses",
        post(|Json(payload): Json<Value>| async move {
            let text = payload["input"].as_array().unwrap().last().unwrap()["content"]
                .as_str()
                .unwrap();
            let mut events = vec![upstream_delta("[")];
            if text == "brackets" {
                events.push(upstream_delta("OK]"));
            }
            events.push(upstream_done());
            Sse::new(futures_util::stream::iter(events))
        }),
    );
    let addr = spawn_mock(upstream).await;
    let app = test_router_with_upstream(&format!("http://{addr}"));
    for (input, output) in [("brackets", "[OK]"), ("prefix", "[")] {
        let (status, body) = post_translate(&app, json!({"text":input})).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            std::str::from_utf8(&body).unwrap(),
            format!("data: {output}\n\nevent: done\ndata: [DONE]\n\n")
        );
    }
}

#[tokio::test]
async fn bound_server_supports_tcp_only_unix_only_and_both_modes() {
    let empty_service = || TranslationService::new(&[], PromptConfig::default()).unwrap();

    // 1. TCP-only mode
    let tcp_only = BoundServer::bind(
        empty_service(),
        &ServerConfig {
            tcp: Some("127.0.0.1:0".into()),
            unix: None,
        },
    )
    .await
    .unwrap();
    assert!(tcp_only.tcp_addr().is_some());
    assert!(tcp_only.unix_path().is_none());

    // Non-loopback without token is rejected before binding.
    assert!(
        BoundServer::bind(
            empty_service(),
            &ServerConfig {
                tcp: Some("0.0.0.0:0".into()),
                unix: None,
            },
        )
        .await
        .is_err()
    );

    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("konyac_bind_{}_{unique:x}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();

    // 2. Unix-only mode
    let unix_only_path = dir.join("only.sock");
    let unix_only = BoundServer::bind(
        empty_service(),
        &ServerConfig {
            tcp: None,
            unix: Some(unix_only_path.clone()),
        },
    )
    .await
    .unwrap();
    assert!(unix_only.tcp_addr().is_none());
    assert_eq!(unix_only.unix_path(), Some(unix_only_path.as_path()));
    drop(unix_only);

    // 3. Both mode
    let both_path = dir.join("both.sock");
    let both = BoundServer::bind(
        empty_service(),
        &ServerConfig {
            tcp: Some("127.0.0.1:0".into()),
            unix: Some(both_path.clone()),
        },
    )
    .await
    .unwrap();
    assert!(both.tcp_addr().is_some());
    assert_eq!(both.unix_path(), Some(both_path.as_path()));
    drop(both);

    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn test_server_routes_and_validation() {
    let app = test_router();

    let (status, bytes) = send(
        &app,
        Request::builder()
            .uri("/health")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let health: HealthResponse = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(health.status, "ok");
    assert_eq!(health.target_lang, "zh-CN");
    assert_eq!(health.services.len(), 1);
    assert_eq!(health.services[0].name, "test-service");
    assert_eq!(health.services[0].models, ["qwen2.5:7b"]);

    for payload in [json!({}), json!({"text": ""}), json!({"text": " \n\t"})] {
        let (status, bytes) = post_translate(&app, payload).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(
            serde_json::from_slice::<KonyacError>(&bytes).unwrap(),
            KonyacError::new(ErrorCode::InvalidRequest, "Field 'text' cannot be empty"),
        );
    }

    let (status, bytes) = post_translate(
        &app,
        json!({"text": "hello", "history": [{"role": "user", "content": "earlier"}, {"role": "system", "content": "invalid role"}]}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let error: KonyacError = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(error.code, ErrorCode::InvalidRequest);
    assert!(error.message.contains("history[1].role"));

    let (status, _) = post_translate(&app, json!({ "text": "hello" })).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);

    // Reject non-application JSON media types and malformed parameters/subtypes with 415.
    for bad_ct in [
        "text/example+json",
        "bogus+json",
        "application/+json",
        "application/json; charset",
        "application/json;",
    ] {
        let (status, _) = send(
            &app,
            Request::builder()
                .method("POST")
                .uri("/translate")
                .header(header::CONTENT_TYPE, bad_ct)
                .body(Body::from(r#"{"text":"hello"}"#))
                .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::UNSUPPORTED_MEDIA_TYPE, "{bad_ct}");
    }
    let (status, _) = send(
        &app,
        Request::builder()
            .method("POST")
            .uri("/translate")
            .header(
                header::CONTENT_TYPE,
                "application/problem+json; charset=utf-8",
            )
            .body(Body::from(r#"{"text":""}"#))
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn sse_queue_enforces_byte_budget_and_discards_on_stall() {
    let queue = SseQueue::new(Duration::from_millis(25));
    let receiver = SseReceiver {
        queue: queue.clone(),
    };

    // Push first chunk under byte limit, then saturate byte budget and trigger stall timeout.
    let big_chunk = "x".repeat(MAX_SSE_QUEUE_BYTES - 64);
    assert!(
        queue
            .push(
                Ok(Event::default().data(big_chunk.clone())),
                MAX_SSE_QUEUE_BYTES,
                "s",
                "m"
            )
            .await
    );
    // Second chunk exceeds MAX_SSE_QUEUE_BYTES while receiver isn't reading -> times out & clears queue.
    assert!(
        !queue
            .push(Ok(Event::default().data("second")), 64, "s", "m")
            .await
    );
    assert!(receiver.recv().await.is_none());

    // Drain clears queued terminal frames when receiver stops reading.
    let q2 = SseQueue::new(Duration::from_millis(25));
    let r2 = SseReceiver { queue: q2.clone() };
    assert!(
        q2.push(
            Ok(Event::default().event(SSE_DONE).data("[DONE]")),
            64,
            "s",
            "m"
        )
        .await
    );
    q2.drain("s", "m").await;
    q2.finish();
    assert!(r2.recv().await.is_none());
}

#[tokio::test]
async fn translation_errors_share_the_same_http_and_sse_payload() {
    use axum::Json;
    use axum::response::IntoResponse;
    use axum::response::sse::{Event, Sse};
    use std::convert::Infallible;

    let upstream = Router::new().route(
        "/responses",
        post(|Json(payload): Json<Value>| async move {
            let text = payload["input"].as_array().unwrap().last().unwrap()["content"]
                .as_str()
                .unwrap();
            match text {
                "limit" => (
                    StatusCode::TOO_MANY_REQUESTS,
                    Json(json!({"error":{"message":"Request limit reached"}})),
                )
                    .into_response(),
                "timeout" => StatusCode::GATEWAY_TIMEOUT.into_response(),
                "truncated" => Sse::new(futures_util::stream::iter([
                    Ok::<_, Infallible>(
                        Event::default()
                            .data(r#"{"type":"response.output_text.delta","delta":"partial"}"#),
                    ),
                    Ok(Event::default().data(
                        r#"{"type":"response.incomplete","response":{"incomplete_details":{"reason":"max_output_tokens"}}}"#,
                    )),
                ]))
                .into_response(),
                _ => unreachable!(),
            }
        }),
    );
    let addr = spawn_mock(upstream).await;
    let app = test_router_with_upstream(&format!("http://{addr}"));

    for (payload, expected_status, code) in [
        (
            json!({"text":"limit"}),
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
        ),
        (
            json!({"text":"timeout"}),
            StatusCode::GATEWAY_TIMEOUT,
            "upstream_timeout",
        ),
        (
            json!({"text":"limit","model":"unknown"}),
            StatusCode::BAD_REQUEST,
            "model_not_configured",
        ),
        (json!({}), StatusCode::BAD_REQUEST, "invalid_request"),
        (
            json!({"text": 123}),
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_request",
        ),
    ] {
        let (status, body) = post_translate(&app, payload).await;
        assert_eq!(status, expected_status);
        let error: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(error["code"], code);
        assert!(!error["error"].as_str().unwrap().is_empty());
    }

    let (status, body) = post_translate(&app, json!({"text":"truncated"})).await;
    assert_eq!(status, StatusCode::OK);
    let error_data = std::str::from_utf8(&body)
        .unwrap()
        .strip_prefix("data: partial\n\nevent: error\ndata: ")
        .unwrap();
    let error: Value = serde_json::from_str(error_data.trim_end()).unwrap();
    assert_eq!(error["code"], "output_truncated");
    assert!(
        error["error"]
            .as_str()
            .unwrap()
            .contains("max_output_tokens")
    );
}

#[tokio::test]
async fn translate_uses_daemon_defaults_and_explicit_overrides() {
    use axum::Json;
    use axum::extract::Path;
    use axum::response::sse::{Event, Sse};
    use std::convert::Infallible;

    let upstream = Router::new().route(
        "/{service}/responses",
        post(
            |Path(service): Path<String>, Json(payload): Json<Value>| async move {
                let model = payload["model"].as_str().unwrap();
                let system = payload["input"][0]["content"].as_str().unwrap();
                let content = &payload["input"][1]["content"];
                assert_eq!(content, "  Hello\n");
                let summary = format!("{service}/{model}/{system}");
                let delta = json!({"type":"response.output_text.delta","delta":summary});
                Sse::new(futures_util::stream::iter([
                    Ok::<_, Infallible>(Event::default().json_data(delta).unwrap()),
                    Ok(Event::default().data(r#"{"type":"response.completed"}"#)),
                ]))
            },
        ),
    );
    let addr = spawn_mock(upstream).await;

    let services = ["z-first", "a-other"].map(|name| {
        let mut cfg = ServiceConfig::test(name, Protocol::Openai, &format!("http://{addr}/{name}"));
        cfg.models = vec![format!("{name}-first"), format!("{name}-second")];
        cfg
    });
    let prompt = PromptConfig {
        system: Some("Target: {target_lang}".into()),
        target_lang: "fr".into(),
    };
    let app = build_test_router(TranslationService::new(&services, prompt).unwrap());

    let (status, health_body) = send(
        &app,
        Request::builder()
            .uri("/health")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let health: HealthResponse = serde_json::from_slice(&health_body).unwrap();
    assert_eq!(health.target_lang, "fr");
    let names: Vec<_> = health.services.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["z-first", "a-other"]);

    for (overrides, expected) in [
        (json!({}), "z-first/z-first-first/Target: fr"),
        (
            json!({"target_lang":" ja "}),
            "z-first/z-first-first/Target: ja",
        ),
        (
            json!({"model":"z-first-second"}),
            "z-first/z-first-second/Target: fr",
        ),
        (
            json!({"service":"a-other"}),
            "a-other/a-other-first/Target: fr",
        ),
        (
            json!({"service":"a-other","model":"a-other-second","target_lang":"de"}),
            "a-other/a-other-second/Target: de",
        ),
        (
            json!({"system":"Return strict JSON"}),
            "z-first/z-first-first/Return strict JSON",
        ),
        (
            json!({"system":"Sys {target_lang}","extra":"Keep terms"}),
            "z-first/z-first-first/Sys fr\n\nAdditional instructions and context (prioritize these terminology, domain, and style preferences over defaults while keeping output boundaries intact):\nKeep terms",
        ),
    ] {
        let mut payload = overrides;
        payload["text"] = json!("  Hello\n");
        let (status, body) = post_translate(&app, payload).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            body,
            format!(
                "data: {}\n\nevent: done\ndata: [DONE]\n\n",
                expected.replace('\n', "\ndata: ")
            )
            .into_bytes()
        );
    }

    for (overrides, error) in [
        (
            json!({"service":"z-first","model":"a-other-first"}),
            "is not configured for",
        ),
        (json!({"service":"missing"}), "not found"),
        (json!({"service":" "}), "Field 'service' cannot be empty"),
        (json!({"model":""}), "Field 'model' cannot be empty"),
        (
            json!({"target_lang":" "}),
            "Field 'target_lang' cannot be empty",
        ),
        (json!({"system":"   "}), "Field 'system' cannot be empty"),
    ] {
        let mut payload = overrides;
        payload["text"] = json!("  Hello\n");
        let (status, body) = post_translate(&app, payload).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(String::from_utf8_lossy(&body).contains(error));
    }
}

#[tokio::test]
async fn enforces_concurrency_admission_before_body_and_serves_cache_hits() {
    use axum::Json;
    use axum::response::sse::{Event, Sse};
    use std::convert::Infallible;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    let upstream_hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = upstream_hits.clone();
    let (gate_tx, gate_rx) = tokio::sync::mpsc::channel::<()>(1);
    let gate_rx = Arc::new(tokio::sync::Mutex::new(gate_rx));
    let (ready_tx, ready_rx) = tokio::sync::oneshot::channel::<()>();
    let ready_tx = Arc::new(Mutex::new(Some(ready_tx)));

    let upstream = Router::new().route(
        "/responses",
        post(move |Json(payload): Json<Value>| {
            let hits = hits_clone.clone();
            let rx = gate_rx.clone();
            let ready_tx = ready_tx.clone();
            async move {
                let n = hits.fetch_add(1, Ordering::SeqCst);
                let text = payload["input"].as_array().unwrap().last().unwrap()["content"]
                    .as_str()
                    .unwrap()
                    .to_owned();
                if text == "slow" {
                    if let Some(tx) = ready_tx.lock().unwrap().take() {
                        let _ = tx.send(());
                    }
                    let _ = rx.lock().await.recv().await;
                }
                let delta =
                    json!({"type":"response.output_text.delta","delta":format!("ok:{text}:{n}")});
                Sse::new(futures_util::stream::iter([
                    Ok::<_, Infallible>(Event::default().json_data(delta).unwrap()),
                    Ok(Event::default().data(r#"{"type":"response.completed"}"#)),
                ]))
            }
        }),
    );
    let addr = spawn_mock(upstream).await;

    let service = ServiceConfig::test("srv", Protocol::Openai, &format!("http://{addr}"));
    let app = build_test_router_with_limits(
        TranslationService::new(&[service], PromptConfig::default()).unwrap(),
        LimitsConfig { max_concurrent: 1 },
        CacheConfig {
            max_entries: 8,
            ttl_secs: 60,
            max_bytes: 8192,
        },
    );

    // 1. Cache miss -> upstream called once; second identical request -> cache hit.
    let (status, body1) = post_translate(&app, json!({"text":"hello"})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body1, b"data: ok:hello:0\n\nevent: done\ndata: [DONE]\n\n");
    let (status, body2) = post_translate(&app, json!({"text":"hello"})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body2, b"data: ok:hello:0\n\nevent: done\ndata: [DONE]\n\n");
    assert_eq!(upstream_hits.load(Ordering::SeqCst), 1);

    // 2. Concurrent request beyond max_concurrent=1 is rejected immediately with 429 before body polling.
    let slow_body_fut = app.clone().oneshot(
        Request::builder()
            .method("POST")
            .uri("/translate")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(r#"{"text":"slow"}"#))
            .unwrap(),
    );
    let slow_task = tokio::spawn(async move {
        let resp = slow_body_fut.await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        to_bytes(resp.into_body(), 4096).await.unwrap()
    });

    tokio::time::timeout(Duration::from_secs(5), ready_rx)
        .await
        .expect("timed out waiting for slow request to reach upstream")
        .unwrap();

    let body_polled = Arc::new(AtomicBool::new(false));
    let polled_flag = body_polled.clone();
    let unpolled_body = Body::from_stream(futures_util::stream::poll_fn(move |_cx| {
        polled_flag.store(true, Ordering::SeqCst);
        std::task::Poll::Ready(Some(Ok::<_, Infallible>(Bytes::from_static(
            br#"{"text":"fast"}"#,
        ))))
    }));
    let rejected = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/translate")
                .header(header::CONTENT_TYPE, "application/json")
                .body(unpolled_body)
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(rejected.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(!body_polled.load(Ordering::SeqCst));

    // Health endpoint stays unaffected by translation concurrency limit.
    let (health_status, _) = send(
        &app,
        Request::builder()
            .uri("/health")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(health_status, StatusCode::OK);

    // Release slow stream; permit is freed once stream completes.
    gate_tx.send(()).await.unwrap();
    let _ = slow_task.await.unwrap();

    let (after_status, _) = post_translate(&app, json!({"text":"hello"})).await;
    assert_eq!(after_status, StatusCode::OK);
}

#[tokio::test]
async fn reload_swaps_state_atomically_and_keeps_old_on_invalid_config() {
    struct TempDirGuard(PathBuf);
    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("konyac_reload_{}_{unique:x}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let _guard = TempDirGuard(dir.clone());
    let cfg_path = dir.join("config.toml");

    std::fs::write(
        &cfg_path,
        r#"
        [prompt]
        target_lang = "ja"

        [[service]]
        name = "srv-two"
        protocol = "openai"
        base_url = "https://api.openai.com/v1"
        models = ["gpt-5"]
        "#,
    )
    .unwrap();

    let app_state = AppState::new(
        DaemonState::new(
            TranslationService::new(&[], PromptConfig::default()).unwrap(),
            &CacheConfig::default(),
        ),
        LimitsConfig::default().max_concurrent,
    );
    let router = build_router(app_state.clone());

    let reload_cfg = ReloadConfig {
        config_path: Some(cfg_path.clone()),
        server: ServerConfig::default(),
        limits: LimitsConfig::default(),
    };

    let reload_gate = Arc::new(Semaphore::new(1));
    handle_reload(
        &app_state,
        &reload_cfg,
        reload_gate.clone().try_acquire_owned().unwrap(),
    )
    .await;
    let (status, body) = send(
        &router,
        Request::builder()
            .uri("/health")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let health: HealthResponse = serde_json::from_slice(&body).unwrap();
    assert_eq!(health.target_lang, "ja");
    assert_eq!(health.services[0].name, "srv-two");

    // Broken config file retains previous working snapshot.
    std::fs::write(&cfg_path, "not valid = [toml").unwrap();
    handle_reload(
        &app_state,
        &reload_cfg,
        reload_gate.clone().try_acquire_owned().unwrap(),
    )
    .await;
    let (_, body_after_bad) = send(
        &router,
        Request::builder()
            .uri("/health")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    let health_after_bad: HealthResponse = serde_json::from_slice(&body_after_bad).unwrap();
    assert_eq!(health_after_bad.target_lang, "ja");
    assert_eq!(health_after_bad.services[0].name, "srv-two");
}

#[tokio::test]
async fn test_tcp_access() {
    let app = test_router().layer(middleware::from_fn_with_state(None, tcp_access));
    for (host, origin, fetch_site, expected) in [
        ("localhost:16742", None, None, StatusCode::OK),
        ("[::1]:16742", None, None, StatusCode::OK),
        (
            "localhost:16742",
            Some("http://localhost:16742"),
            Some("same-origin"),
            StatusCode::OK,
        ),
        (
            "localhost:16742",
            Some("http://localhost:3000"),
            None,
            StatusCode::FORBIDDEN,
        ),
        ("localhost:16742", Some("null"), None, StatusCode::FORBIDDEN),
        (
            "localhost:16742",
            None,
            Some("cross-site"),
            StatusCode::FORBIDDEN,
        ),
        (
            "localhost:16742",
            None,
            Some("same-site"),
            StatusCode::FORBIDDEN,
        ),
        ("non-local.example", None, None, StatusCode::FORBIDDEN),
        ("bad host header", None, None, StatusCode::FORBIDDEN),
    ] {
        let mut builder = Request::builder().uri("/health").header(header::HOST, host);
        if let Some(origin) = origin {
            builder = builder.header(header::ORIGIN, origin);
        }
        if let Some(site) = fetch_site {
            builder = builder.header("sec-fetch-site", site);
        }
        let response = app
            .clone()
            .oneshot(builder.body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(
            response.status(),
            expected,
            "host={host} origin={origin:?} site={fetch_site:?}"
        );
        assert!(
            !response
                .headers()
                .contains_key(header::ACCESS_CONTROL_ALLOW_ORIGIN)
        );
    }

    // Duplicate Host header rejected even if both are localhost.
    let dup_host = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/health")
                .header(header::HOST, "localhost:16742")
                .header(header::HOST, "localhost:16742")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(dup_host.status(), StatusCode::FORBIDDEN);

    let authorization = bearer_authorization("example-token").unwrap();
    assert!(authorization.is_sensitive());
    let app = test_router().layer(middleware::from_fn_with_state(
        Some(authorization),
        tcp_access,
    ));
    for (auth, expected) in [
        (None, StatusCode::UNAUTHORIZED),
        (Some("Bearer invalid-token"), StatusCode::UNAUTHORIZED),
        (Some("bearer example-token"), StatusCode::OK),
    ] {
        let mut req = Request::builder().uri("/health");
        if let Some(auth) = auth {
            req = req.header(header::AUTHORIZATION, auth);
        }
        assert_eq!(
            send(&app, req.body(Body::empty()).unwrap()).await.0,
            expected
        );
    }
}

#[tokio::test]
async fn rejects_malformed_utf8_body_and_flushes_buffered_prefix_before_stream_error() {
    use axum::response::sse::{Event, Sse};
    use std::convert::Infallible;

    let upstream = Router::new().route(
        "/responses",
        post(|| async move {
            Sse::new(futures_util::stream::iter([
                Ok::<_, Infallible>(
                    Event::default().data(r#"{"type":"response.output_text.delta","delta":"["}"#),
                ),
                Ok(Event::default().data(
                    r#"{"type":"response.incomplete","response":{"incomplete_details":{"reason":"max_output_tokens"}}}"#,
                )),
            ]))
            .into_response()
        }),
    );
    let addr = spawn_mock(upstream).await;
    let app = test_router_with_upstream(&format!("http://{addr}"));

    let bad_utf8 = Request::builder()
        .method("POST")
        .uri("/translate")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            b"{\"text\":\"hello\",\"images\":\"\xff\"}".to_vec(),
        ))
        .unwrap();
    let (bad_status, bad_body) = send(&app, bad_utf8).await;
    assert_eq!(bad_status, StatusCode::BAD_REQUEST);
    let bad_json: Value = serde_json::from_slice(&bad_body).unwrap();
    assert_eq!(bad_json["code"], "invalid_request");
    assert!(bad_json["error"].as_str().unwrap().contains("UTF-8"));

    let (status, body) = post_translate(&app, json!({"text":"hello"})).await;
    assert_eq!(status, StatusCode::OK);
    let text = std::str::from_utf8(&body).unwrap();
    assert!(
        text.starts_with("data: [\n\nevent: error\ndata: "),
        "unexpected SSE output: {text:?}"
    );
}

#[tokio::test]
async fn no_cache_bypasses_and_refreshes_cache_and_invalid_json_schema_is_not_cached() {
    use axum::response::sse::{Event, Sse};
    use std::convert::Infallible;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let hits = Arc::new(AtomicUsize::new(0));
    let upstream_hits = hits.clone();
    let upstream = Router::new().route(
        "/responses",
        post(move |axum::Json(payload): axum::Json<Value>| {
            let hits = upstream_hits.clone();
            async move {
                let n = hits.fetch_add(1, Ordering::SeqCst);
                let text = payload["input"].as_array().unwrap().last().unwrap()["content"]
                    .as_str()
                    .unwrap()
                    .to_owned();
                let chunk = if text == "bad-json" {
                    "not valid json {".to_string()
                } else {
                    format!("resp:{text}:{n}")
                };
                let delta = json!({"type":"response.output_text.delta","delta":chunk});
                Sse::new(futures_util::stream::iter([
                    Ok::<_, Infallible>(Event::default().json_data(delta).unwrap()),
                    Ok(Event::default().data(r#"{"type":"response.completed"}"#)),
                ]))
            }
        }),
    );
    let addr = spawn_mock(upstream).await;
    let service = ServiceConfig::test("srv", Protocol::Openai, &format!("http://{addr}"));
    let app = build_test_router_with_limits(
        TranslationService::new(&[service], PromptConfig::default()).unwrap(),
        LimitsConfig { max_concurrent: 4 },
        CacheConfig {
            max_entries: 8,
            ttl_secs: 60,
            max_bytes: 8192,
        },
    );

    // 1. Plain request caches hit #0; no_cache=true hits upstream (#1) and updates the cache.
    let (s1, b1) = post_translate(&app, json!({"text":"retry-me"})).await;
    assert_eq!(s1, StatusCode::OK);
    assert_eq!(
        b1,
        b"data: resp:retry-me:0\n\nevent: done\ndata: [DONE]\n\n"
    );

    let (s2, b2) = post_translate(&app, json!({"text":"retry-me","no_cache":true})).await;
    assert_eq!(s2, StatusCode::OK);
    assert_eq!(
        b2,
        b"data: resp:retry-me:1\n\nevent: done\ndata: [DONE]\n\n"
    );

    let (s3, b3) = post_translate(&app, json!({"text":"retry-me"})).await;
    assert_eq!(s3, StatusCode::OK);
    assert_eq!(
        b3,
        b"data: resp:retry-me:1\n\nevent: done\ndata: [DONE]\n\n"
    );
    assert_eq!(hits.load(Ordering::SeqCst), 2);

    // 2. json_schema response that is not valid JSON must not be inserted into cache.
    let schema =
        json!({"type":"object","properties":{"x":{"type":"string"}},"additionalProperties":false});
    let (s4, _) = post_translate(&app, json!({"text":"bad-json","json_schema":schema})).await;
    let (s5, _) = post_translate(&app, json!({"text":"bad-json","json_schema":schema})).await;
    assert_eq!(s4, StatusCode::OK);
    assert_eq!(s5, StatusCode::OK);
    assert_eq!(hits.load(Ordering::SeqCst), 4);
}
