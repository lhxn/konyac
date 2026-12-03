use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::IntoResponse;
use axum::response::sse::{Event, Sse};
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use clap::Parser;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use futures_util::stream;
use konyac_tui::app::{
    Action, App, AppEvent, Overlay, SaveState, SaveTarget, TipAttachTarget, TipPreviewState,
};
use konyac_tui::cli::{Cli, InitialCapture};
use konyac_tui::client::konyac::{
    ClientError, Endpoint, HealthResponse, KonyacClient, ServiceInfo, SseDelta, ThinkingLevel,
    TranslateRequest,
};
use konyac_tui::client::vocabd::{
    AttachTipRequest, CreateEntryRequest, EntryDetail, EntrySenseDetail, EntryStatus,
    ListEntriesParams, MatchHit, MatchResponse, PatchEntryRequest, PatchField, PatchSenseOp,
    PatchTipRequest, ReviewPhase, ReviewRating, SavedEntryResponse, SavedTipResponse,
    SubmitReviewRequest, VocabClientError, VocabdClient, VocabdHealth,
};
use konyac_tui::config::TuiConfig;
use konyac_tui::schemas::{
    EntryKind, ExtractTipOutput, SchemaManifest, TipKind, build_new_lemma_card_schema,
    parse_new_lemma_card_response,
};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, UnixListener};
use tokio::sync::{Notify, mpsc};

async fn spawn_uds_router(router: Router) -> (TempDir, std::path::PathBuf) {
    let dir = TempDir::new().unwrap();
    let sock_path = dir.path().join("test.sock");
    let listener = UnixListener::bind(&sock_path).unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    (dir, sock_path)
}

async fn spawn_tcp_router(router: Router) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    format!("http://{addr}")
}

#[tokio::test]
async fn konyac_client_falls_back_to_tcp_only_on_connect_failure() {
    let tcp_router = Router::new().route(
        "/health",
        get(|| async {
            Json(HealthResponse {
                status: "ok".into(),
                version: "0.1.1".into(),
                target_lang: "zh-CN".into(),
                services: vec![ServiceInfo {
                    name: "deepseek".into(),
                    protocol: "openai".into(),
                    models: vec!["deepseek-flash".into()],
                    thinking: Some(ThinkingLevel::Low),
                }],
            })
        }),
    );
    let tcp_url = spawn_tcp_router(tcp_router).await;
    let missing_sock = PathBufPair::missing();

    let client = KonyacClient::new(
        Endpoint::Unix(missing_sock.path),
        Some(Endpoint::parse(&tcp_url).unwrap()),
        None,
    );
    let health = client.health().await.unwrap();
    assert_eq!(health.target_lang, "zh-CN");
    assert_eq!(health.services[0].name, "deepseek");

    let uds_err_router = Router::new().route(
        "/health",
        get(|| async {
            (
                StatusCode::BAD_REQUEST,
                Json(json!({"code": "invalid_request", "error": "bad unix request"})),
            )
        }),
    );
    let (_dir, uds_path) = spawn_uds_router(uds_err_router).await;
    let client_no_fb = KonyacClient::new(
        Endpoint::Unix(uds_path),
        Some(Endpoint::parse(&tcp_url).unwrap()),
        None,
    );
    let err = client_no_fb.health().await.unwrap_err();
    assert!(matches!(
        err,
        ClientError::HttpStatus {
            status: StatusCode::BAD_REQUEST,
            ..
        }
    ));
}

#[tokio::test]
async fn konyac_sse_distinguishes_done_sentinel_eof_and_midstream_error() {
    let router = Router::new().route(
        "/translate",
        post(|Json(req): Json<TranslateRequest>| async move {
            match req.text.as_str() {
                "ok" => {
                    let s = stream::iter(vec![
                        Ok::<_, Infallible>(Event::default().data("Hel")),
                        Ok(Event::default().data("lo")),
                        Ok(Event::default().event("done").data("[DONE]")),
                    ]);
                    Sse::new(s).into_response()
                }
                "bad_sentinel" => {
                    let s = stream::iter(vec![
                        Ok::<_, Infallible>(Event::default().data("Hi")),
                        Ok(Event::default().event("done").data("NOT_DONE")),
                    ]);
                    Sse::new(s).into_response()
                }
                "truncated" => {
                    let s =
                        stream::iter(vec![Ok::<_, Infallible>(Event::default().data("Partial"))]);
                    Sse::new(s).into_response()
                }
                "wrong_ct" => (StatusCode::OK, "plain text").into_response(),
                _ => {
                    let s = stream::iter(vec![
                        Ok::<_, Infallible>(Event::default().data("Partial")),
                        Ok(Event::default()
                            .event("error")
                            .data(r#"{"code":"content_blocked","error":"blocked mid-stream"}"#)),
                    ]);
                    Sse::new(s).into_response()
                }
            }
        }),
    );

    let (_dir, sock) = spawn_uds_router(router).await;
    let client = KonyacClient::new(Endpoint::Unix(sock), None, None);

    // 1. Normal completion
    let (tx, mut rx) = mpsc::unbounded_channel();
    client
        .stream_translate(
            TranslateRequest {
                text: "ok".into(),
                ..Default::default()
            },
            tx,
        )
        .await;
    let mut got = String::new();
    let mut saw_done = false;
    while let Some(delta) = rx.recv().await {
        match delta {
            SseDelta::Chunk(c) => got.push_str(&c),
            SseDelta::Done => saw_done = true,
            SseDelta::Untranslatable(msg) => panic!("unexpected untranslatable: {msg}"),
            SseDelta::Error(e) => panic!("unexpected err: {e}"),
        }
    }
    assert_eq!(got, "Hello");
    assert!(saw_done);

    // 2. Invalid done sentinel rejected
    let (tx_b, mut rx_b) = mpsc::unbounded_channel();
    client
        .stream_translate(
            TranslateRequest {
                text: "bad_sentinel".into(),
                ..Default::default()
            },
            tx_b,
        )
        .await;
    let mut err_b = None;
    while let Some(delta) = rx_b.recv().await {
        if let SseDelta::Error(e) = delta {
            err_b = Some(e.to_string());
        }
    }
    assert!(err_b.unwrap().contains("sentinel"));

    // 3. Wrong Content-Type rejected
    let (tx_ct, mut rx_ct) = mpsc::unbounded_channel();
    client
        .stream_translate(
            TranslateRequest {
                text: "wrong_ct".into(),
                ..Default::default()
            },
            tx_ct,
        )
        .await;
    let mut err_ct = None;
    while let Some(delta) = rx_ct.recv().await {
        if let SseDelta::Error(e) = delta {
            err_ct = Some(e.to_string());
        }
    }
    assert!(err_ct.unwrap().contains("text/event-stream"));

    // 4. EOF without event: done -> truncation error
    let (tx2, mut rx2) = mpsc::unbounded_channel();
    client
        .stream_translate(
            TranslateRequest {
                text: "truncated".into(),
                ..Default::default()
            },
            tx2,
        )
        .await;
    let mut partial2 = String::new();
    let mut err2 = None;
    while let Some(delta) = rx2.recv().await {
        match delta {
            SseDelta::Chunk(c) => partial2.push_str(&c),
            SseDelta::Done => panic!("should not emit done"),
            SseDelta::Untranslatable(msg) => panic!("unexpected untranslatable: {msg}"),
            SseDelta::Error(e) => err2 = Some(e.to_string()),
        }
    }
    assert_eq!(partial2, "Partial");
    assert!(err2.unwrap().contains("before a completion event"));

    // 5. In-stream error preserves partial output
    let (tx3, mut rx3) = mpsc::unbounded_channel();
    client
        .stream_translate(
            TranslateRequest {
                text: "err".into(),
                ..Default::default()
            },
            tx3,
        )
        .await;
    let mut partial3 = String::new();
    let mut err3 = None;
    while let Some(delta) = rx3.recv().await {
        match delta {
            SseDelta::Chunk(c) => partial3.push_str(&c),
            SseDelta::Done => panic!("should not emit done"),
            SseDelta::Untranslatable(msg) => panic!("unexpected untranslatable: {msg}"),
            SseDelta::Error(e) => err3 = Some(e.to_string()),
        }
    }
    assert_eq!(partial3, "Partial");
    assert!(err3.unwrap().contains("blocked mid-stream"));

    // Case 4: typed `event: untranslatable` emits `SseDelta::Untranslatable` and suppresses `Done`
    let route4 = axum::routing::post(|| async {
        let body = "event: untranslatable\ndata: {\"type\":\"untranslatable\",\"message\":\"输入为随机乱码\"}\n\nevent: done\ndata: [DONE]\n\n";
        (
            axum::http::StatusCode::OK,
            [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
            body,
        )
    });
    let (_dir4, sock4) = spawn_uds_router(axum::Router::new().route("/translate", route4)).await;
    let c4 = KonyacClient::new(Endpoint::Unix(sock4), None, None);
    let (tx4, mut rx4) = mpsc::unbounded_channel();
    c4.stream_translate(
        TranslateRequest {
            text: "asdkjg".into(),
            ..Default::default()
        },
        tx4,
    )
    .await;
    let mut got_untranslatable = None;
    while let Some(delta) = rx4.recv().await {
        match delta {
            SseDelta::Untranslatable(msg) => got_untranslatable = Some(msg),
            SseDelta::Done => panic!("untranslatable stream must not emit Done"),
            other => panic!("unexpected delta: {other:?}"),
        }
    }
    assert_eq!(got_untranslatable.as_deref(), Some("输入为随机乱码"));
}

#[tokio::test]
async fn konyac_production_wrapper_abort_closes_quiet_stream() {
    let dropped_notify = Arc::new(Notify::new());
    let notify_clone = Arc::clone(&dropped_notify);

    struct DropGuard(Arc<Notify>);
    impl Drop for DropGuard {
        fn drop(&mut self) {
            self.0.notify_one();
        }
    }

    let router = Router::new().route(
        "/translate",
        post(move || {
            let notify = Arc::clone(&notify_clone);
            async move {
                let guard = Arc::new(DropGuard(notify));
                // Emit 1 chunk then hang silently forever (testing outer abort drops HTTP response)
                let s = stream::unfold((0u8, guard), |(n, g)| async move {
                    if n == 0 {
                        Some((Ok::<_, Infallible>(Event::default().data("first ")), (1, g)))
                    } else {
                        futures_util::future::pending::<()>().await;
                        None
                    }
                });
                Sse::new(s)
            }
        }),
    );

    let (_dir, sock) = spawn_uds_router(router).await;
    let client = Arc::new(KonyacClient::new(Endpoint::Unix(sock), None, None));
    let (out_tx, mut out_rx) = mpsc::unbounded_channel();

    // Exact same single-task stream_translate_with call used in main.rs StartTranslate!
    let k = Arc::clone(&client);
    let handle = tokio::spawn(async move {
        let req = TranslateRequest {
            text: "stream".into(),
            ..Default::default()
        };
        k.stream_translate_with(req, |d| out_tx.send(d).is_ok())
            .await;
    })
    .abort_handle();

    assert!(matches!(out_rx.recv().await.unwrap(), SseDelta::Chunk(c) if c == "first "));
    handle.abort();

    tokio::time::timeout(std::time::Duration::from_secs(2), dropped_notify.notified())
        .await
        .expect(
            "aborting job handle must drop HTTP response immediately even while stream is quiet",
        );
}

#[derive(Default)]
struct RawMockVocabd {
    commits: usize,
    tip_count: usize,
    requests: Vec<(String, String, CreateEntryRequest)>,
    idem: HashMap<String, (String, SavedEntryResponse)>,
}

fn tip_fallback_preview(online: bool, explicit_target: bool) -> App {
    let cli = Cli::parse_from(["konyac-tui"]);
    let mut app = App::new(&cli, TuiConfig::default(), InitialCapture::default());
    let mut manifest = SchemaManifest::bundled();
    manifest.from_daemon = true;
    app.handle_app_event(AppEvent::VocabdSnapshot {
        meta_gen: 1,
        health: Ok(VocabdHealth {
            status: "ok".into(),
            version: "0.1.0".into(),
            api_version: 1,
            schema_manifest_etag: manifest.manifest_etag.clone(),
            due_count: 0,
            ..Default::default()
        }),
        schema: Some(Ok(manifest.clone())),
    });

    if online {
        app.handle_app_event(AppEvent::KonyacHealth {
            meta_gen: 1,
            result: Ok(HealthResponse {
                status: "ok".into(),
                version: "0.1.0".into(),
                target_lang: "zh-CN".into(),
                services: vec![ServiceInfo {
                    name: "test-service".into(),
                    protocol: "openai".into(),
                    models: vec!["test-model".into()],
                    thinking: None,
                }],
            }),
        });
    }

    let pid = app.alloc_preview_id();
    app.overlay = Some(Overlay::TipPreview(Box::new(TipPreviewState::Ready {
        preview_id: pid,
        tip: ExtractTipOutput {
            target_lemma: "ubiquitous".into(),
            kind: TipKind::Etymology,
            title: "ubique".into(),
            content: "来自拉丁语 ubique（到处）".into(),
        },
        targets: explicit_target
            .then(|| TipAttachTarget::CreateWithFallbackCard {
                lemma: "ubiquitous".into(),
                source_lang: "en".into(),
            })
            .into_iter()
            .collect(),
        selected_target: 0,
        source_text: "AI is ubiquitous.".into(),
        source_lang: "en".into(),
        target_lang: "zh-CN".into(),
        manifest,
        scroll: 0,
        edit_rev: 0,
        editing: None,
        save_state: SaveState::Idle,
    })));

    app
}

async fn mock_tip_fallback_konyac(senses: Value) -> (KonyacClient, Arc<AtomicUsize>) {
    let calls = Arc::new(AtomicUsize::new(0));
    let router = Router::new().route(
        "/translate",
        post({
            let calls = Arc::clone(&calls);
            move |Json(req): Json<TranslateRequest>| async move {
                calls.fetch_add(1, Ordering::Relaxed);
                assert_eq!(req.json_schema, Some(build_new_lemma_card_schema()));
                assert_eq!(req.target_lang.as_deref(), Some("zh-CN"));
                assert_eq!(req.service.as_deref(), Some("test-service"));
                assert_eq!(req.model.as_deref(), Some("test-model"));
                assert_eq!(req.thinking, Some(ThinkingLevel::Minimal));
                let data: Value = serde_json::from_str(&req.text).unwrap();
                assert_eq!(data["target_expression"], "ubiquitous");
                assert_eq!(data["source_lang"], "en");
                assert_eq!(data["tip"]["title"], "ubique");
                assert_eq!(data["tip"]["content"], "来自拉丁语 ubique（到处）");
                assert!(!req.extra.as_deref().unwrap().contains("ubique"));
                let response = json!({
                    "lemma": "ubiquitous", "kind": "word", "phonetic": "juːˈbɪk.wɪ.təs",
                    "forms": ["more ubiquitous"], "senses": senses
                });
                Sse::new(stream::iter([
                    Ok::<_, Infallible>(Event::default().data(response.to_string())),
                    Ok(Event::default().event("done").data("[DONE]")),
                ]))
            }
        }),
    );
    let url = spawn_tcp_router(router).await;
    (
        KonyacClient::new(Endpoint::parse(&url).unwrap(), None, None),
        calls,
    )
}

async fn complete_tip_fallback(actions: Vec<Action>, client: &KonyacClient) -> AppEvent {
    let [Action::GenerateTipFallback { job_id, req }] = actions.as_slice() else {
        panic!("expected fallback generation, got {actions:?}");
    };
    let result = client
        .complete_structured(req)
        .await
        .map_err(|err| err.to_string())
        .and_then(|raw| parse_new_lemma_card_response(&raw));
    AppEvent::TipFallbackGenerated {
        job_id: *job_id,
        result,
    }
}

#[test]
fn invalid_tip_fallback_card_fails_without_dispatching_a_write() {
    let mut app = tip_fallback_preview(true, false);
    let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
    let generation = app.handle_key(enter);
    let [Action::GenerateTipFallback { job_id, req }] = generation.as_slice() else {
        panic!("expected fallback generation, got {generation:?}");
    };
    assert_eq!(req.json_schema, Some(build_new_lemma_card_schema()));
    let result = parse_new_lemma_card_response(
        r#"{"lemma":"ubiquitous","kind":"word","phonetic":"","forms":[],"senses":[]}"#,
    );
    let completion = AppEvent::TipFallbackGenerated {
        job_id: *job_id,
        result,
    };
    assert!(app.handle_app_event(completion).is_empty());
    assert!(app.pending_save.is_none());
    assert!(matches!(&app.overlay, Some(Overlay::TipPreview(preview))
        if matches!(preview.as_ref(), TipPreviewState::Ready {
            save_state: SaveState::Failed { target: SaveTarget::TipFallback(_), error, .. },
            ..
        } if error.contains("requires a lemma and one to four senses"))));
    assert!(matches!(
        app.handle_key(enter).as_slice(),
        [Action::GenerateTipFallback { .. }]
    ));
}

#[test]
fn tip_fallback_write_replays_the_frozen_request_offline() {
    let mut app = tip_fallback_preview(true, true);
    let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
    let actions = app.handle_key(enter);
    let [Action::GenerateTipFallback { job_id, req }] = actions.as_slice() else {
        panic!("expected fallback generation, got {actions:?}");
    };
    assert_eq!(req.thinking, Some(ThinkingLevel::Minimal));
    let input: Value = serde_json::from_str(&req.text).unwrap();
    assert_eq!(input["tip"]["content"], "来自拉丁语 ubique（到处）");
    assert!(!req.extra.as_deref().unwrap().contains("ubique"));
    let result = parse_new_lemma_card_response(
        &json!({
            "lemma": "ubiquitous", "kind": "word", "phonetic": "", "forms": [],
            "senses": [
                {"pos": "adj.", "gloss": "无处不在", "definition": "到处可见",
                 "usage_note": "", "collocations": [], "examples": []},
                {"pos": "adj.", "gloss": "普遍", "definition": "普遍存在",
                 "usage_note": "", "collocations": [], "examples": []}
            ]
        })
        .to_string(),
    );
    let write = app.handle_app_event(AppEvent::TipFallbackGenerated {
        job_id: *job_id,
        result,
    });
    let [
        Action::SaveEntry {
            job_id,
            req,
            idempotency_key,
        },
    ] = write.as_slice()
    else {
        panic!("expected atomic entry write, got {write:?}");
    };
    assert_eq!(
        uuid::Uuid::parse_str(idempotency_key)
            .unwrap()
            .get_version_num(),
        7
    );
    assert_eq!(req.sense.as_ref().unwrap().gloss, "无处不在");
    assert_eq!(req.extra_senses[0].gloss, "普遍");
    assert_eq!(req.tips[0].content, input["tip"]["content"]);

    app.handle_app_event(AppEvent::EntrySaved {
        job_id: *job_id,
        result: Err(VocabClientError::AmbiguousWrite(
            "connection dropped".into(),
        )),
    });
    app.konyac_online = false;
    let replay = app.handle_key(enter);
    assert!(matches!(replay.as_slice(), [Action::SaveEntry {
        job_id: retry_id,
        req: retry_req,
        idempotency_key: retry_key,
    }] if retry_id != job_id && retry_req == req && retry_key == idempotency_key));
}

#[test]
fn offline_tip_fallback_reports_failure_and_can_retry_or_cancel() {
    let mut app = tip_fallback_preview(false, true);
    let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
    assert!(app.handle_key(enter).is_empty());
    assert!(app.pending_save.is_none());
    assert!(matches!(&app.overlay, Some(Overlay::TipPreview(preview))
        if matches!(preview.as_ref(), TipPreviewState::Ready {
            save_state: SaveState::Failed { target: SaveTarget::TipFallback(_), error, .. },
            ..
        } if error.contains("konyac is offline"))));

    let online = tip_fallback_preview(true, true);
    app.konyac_online = true;
    app.services = online.services;
    let actions = app.handle_key(enter);
    let [Action::GenerateTipFallback { job_id, .. }] = actions.as_slice() else {
        panic!("expected fallback generation, got {actions:?}");
    };
    let cancelled = app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(matches!(cancelled.as_slice(), [Action::CancelJob(id)] if id == job_id));
    assert!(app.overlay.is_none());
    assert!(app.pending_save.is_none());
    let late_result = AppEvent::TipFallbackGenerated {
        job_id: *job_id,
        result: Err("late result".into()),
    };
    assert!(app.handle_app_event(late_result).is_empty());
}

#[tokio::test]
async fn lost_response_tip_fallback_save_retries_exact_uuid_route_and_body_without_duplicating_tip()
{
    let dir = TempDir::new().unwrap();
    let sock_path = dir.path().join("vocabd.sock");
    let listener = UnixListener::bind(&sock_path).unwrap();

    let state = Arc::new(Mutex::new(RawMockVocabd::default()));
    let st_srv = Arc::clone(&state);

    // Raw HTTP/1.1 UDS server that commits the first POST /v1/entries and drops the connection
    // BEFORE sending a response, then replays the saved response on the retried UUID!
    tokio::spawn(async move {
        let mut conn_no = 0usize;
        while let Ok((mut stream, _)) = listener.accept().await {
            conn_no += 1;
            let st = Arc::clone(&st_srv);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 65536];
                let mut total = 0usize;
                loop {
                    let n = stream.read(&mut buf[total..]).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    total += n;
                    let text = String::from_utf8_lossy(&buf[..total]);
                    if let Some((hdrs, body)) = text.split_once("\r\n\r\n") {
                        let cl: usize = hdrs
                            .lines()
                            .find_map(|l| {
                                let (k, v) = l.split_once(':')?;
                                k.eq_ignore_ascii_case("content-length")
                                    .then(|| v.trim().parse().ok())?
                            })
                            .unwrap_or(0);
                        if body.len() >= cl {
                            let req_line = hdrs.lines().next().unwrap_or("");
                            let idem_key = hdrs
                                .lines()
                                .find_map(|l| {
                                    let (k, v) = l.split_once(':')?;
                                    k.eq_ignore_ascii_case("idempotency-key")
                                        .then(|| v.trim().to_string())
                                })
                                .unwrap_or_default();
                            let body_slice = &body[..cl];
                            let parsed: CreateEntryRequest =
                                serde_json::from_str(body_slice).unwrap();

                            let resp = {
                                let mut g = st.lock().unwrap();
                                g.requests.push((
                                    req_line.to_string(),
                                    idem_key.clone(),
                                    parsed.clone(),
                                ));
                                if let Some((prev_body, prev_resp)) = g.idem.get(&idem_key).cloned()
                                {
                                    assert_eq!(prev_body, body_slice);
                                    prev_resp
                                } else {
                                    g.commits += 1;
                                    g.tip_count += parsed.tips.len();
                                    let resp = SavedEntryResponse {
                                        id: format!("entry-{}", g.commits),
                                        revision: 1,
                                        lemma: parsed.lemma.clone(),
                                        status: parsed.status.clone(),
                                        merged: false,
                                    };
                                    g.idem
                                        .insert(idem_key, (body_slice.to_string(), resp.clone()));
                                    resp
                                }
                            };

                            if conn_no == 1 {
                                // Simulate lost response AFTER commit!
                                drop(stream);
                                return;
                            }
                            let json_resp = serde_json::to_string(&resp).unwrap();
                            let http_resp = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                json_resp.len(),
                                json_resp
                            );
                            let _ = stream.write_all(http_resp.as_bytes()).await;
                            let _ = stream.shutdown().await;
                            return;
                        }
                    }
                }
            });
        }
    });

    let client = VocabdClient::new(sock_path);
    let mut app = tip_fallback_preview(true, true);
    let (konyac, calls) = mock_tip_fallback_konyac(json!([
        {"pos": "adj.", "gloss": "无处不在", "definition": "到处可见",
         "usage_note": "", "collocations": [], "examples": []},
        {"pos": "adj.", "gloss": "普遍", "definition": "普遍存在",
         "usage_note": "用于描述现象", "collocations": [], "examples": []}
    ]))
    .await;
    let generation = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    let key_before_generation = app.pending_save.as_ref().unwrap().idempotency_key.clone();
    let completion = complete_tip_fallback(generation, &konyac).await;
    let actions1 = app.handle_app_event(completion);
    let (job1, key1, req1) = match actions1.as_slice() {
        [
            Action::SaveEntry {
                job_id,
                idempotency_key,
                req,
            },
        ] => (*job_id, idempotency_key.clone(), req.clone()),
        other => panic!("unexpected: {other:?}"),
    };
    assert_eq!(uuid::Uuid::parse_str(&key1).unwrap().get_version_num(), 7);
    assert_eq!(key_before_generation, key1);
    assert_eq!(req1.source_lang, "en");
    assert_eq!(req1.target_lang, "zh-CN");
    assert_eq!(req1.status, "learning");
    assert_eq!(req1.phonetic.as_deref(), Some("juːˈbɪk.wɪ.təs"));
    assert_eq!(req1.forms, ["more ubiquitous"]);
    assert_eq!(req1.sense.as_ref().unwrap().gloss, "无处不在");
    assert_eq!(req1.extra_senses.len(), 1);
    assert_eq!(req1.extra_senses[0].gloss, "普遍");
    assert_eq!(req1.tips.len(), 1);
    assert_eq!(req1.tips[0].kind, "etymology");
    assert_eq!(req1.tips[0].content, "来自拉丁语 ubique（到处）");

    let res1 = client.create_or_merge_entry(&key1, &req1).await;
    assert!(matches!(res1, Err(VocabClientError::AmbiguousWrite(_))));
    app.handle_app_event(AppEvent::EntrySaved {
        job_id: job1,
        result: res1,
    });

    // A frozen write can be retried even when the generator is offline.
    app.konyac_online = false;
    let actions2 = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    let (job2, key2, req2) = match actions2.as_slice() {
        [
            Action::SaveEntry {
                job_id,
                idempotency_key,
                req,
            },
        ] => (*job_id, idempotency_key.clone(), req.clone()),
        other => panic!("unexpected: {other:?}"),
    };
    assert_eq!(key1, key2);
    assert_eq!(req1, req2);

    let res2 = client.create_or_merge_entry(&key2, &req2).await;
    assert!(res2.is_ok());
    app.handle_app_event(AppEvent::EntrySaved {
        job_id: job2,
        result: res2,
    });
    assert!(app.overlay.is_none());

    let g = state.lock().unwrap();
    assert_eq!(g.commits, 1);
    assert_eq!(g.tip_count, 1);
    assert_eq!(g.requests.len(), 2);
    assert_eq!(g.requests[0], g.requests[1]);
    assert_eq!(g.requests[0].0, "POST /v1/entries HTTP/1.1");
    assert_eq!(calls.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn vocabd_wordbook_and_review_requests_follow_the_v1_contract() {
    let key = uuid::Uuid::now_v7().to_string();
    let detail = json!({
        "id": "entry-1", "revision": 7, "source_lang": "en", "target_lang": "zh-cn",
        "lemma": "look up", "kind": "phrasal_verb", "status": "learning", "tags": ["reading"],
        "created_at": 10, "updated_at": 20, "lookup_count": 2,
        "senses": [{"id": "sense-1", "pos": "v.", "gloss": "查阅", "created_at": 11}],
        "tips": [{
            "id": "tip-1", "entry_id": "entry-1", "kind": "usage", "content": "Tip content",
            "source": "follow_up", "created_at": 12
        }],
        "review": {
            "algorithm": "fsrs5-v1", "state": "new", "due_at": 25,
            "stability": 0.0, "difficulty": 0.0, "reps": 0, "lapses": 0
        }
    });
    let review = detail["review"].clone();
    let router = Router::new()
        .route("/v1/entries", get(|uri: Uri| async move {
            assert_eq!(uri.query().unwrap(),
                "q=look+up+%26+%E8%AF%8D&status=learning&kind=phrasal_verb&source_lang=en&limit=12&cursor=a%2B%2Fb%3D&include_total=false");
            Json(json!({
                "total_count": 0, "next_cursor": "next",
                "items": [{
                    "id": "entry-1", "revision": 7, "lemma": "look up", "kind": "phrasal_verb",
                    "source_lang": "en", "target_lang": "zh-cn", "status": "learning",
                    "lookup_count": 2, "sense_count": 1, "tip_count": 1,
                    "primary_gloss": "查阅", "review_state": "new", "due_at": 25, "updated_at": 20
                }]
            }))
        }))
        .route("/v1/entries/entry-1", patch(|Json(req): Json<Value>| async move {
            assert_eq!(req, json!({
                "expected_revision": 7, "phonetic": null,
                "senses": [{"op": "update", "sense_id": "sense-1", "usage_note": "Pattern"}]
            }));
            (StatusCode::CONFLICT, Json(json!({"code": "conflict", "error": "stale revision"})))
        }).delete(|uri: Uri| async move {
            assert_eq!(uri.query(), Some("expected_revision=7"));
            StatusCode::NO_CONTENT
        }))
        .route("/v1/entries/entry-1/tips/tip-1", patch({
            let detail = detail.clone();
            move |Json(req): Json<Value>| async move {
                assert_eq!(req, json!({"expected_revision": 6, "title": null, "sense_id": "sense-1"}));
                Json(detail)
            }
        }).delete({
            let detail = detail.clone();
            move |uri: Uri| async move {
                assert_eq!(uri.query(), Some("expected_revision=7"));
                Json(detail)
            }
        }))
        .route("/v1/reviews/due", get(move |uri: Uri| async move {
            assert_eq!(uri.query(), Some("limit=50&source_lang=en&target_lang=zh-cn"));
            let previews: serde_json::Map<String, Value> = ["again", "hard", "good", "easy"]
                .into_iter().map(|rating| (rating.into(), json!({
                    "rating": rating, "next_state": "learning", "next_due_at": 30, "interval_days": 0
                }))).collect();
            Json(json!({
                "as_of": 25, "scheduler_policy_version": "fsrs5-v1", "total_due": 1,
                "items": [{"entry": detail, "previews": previews}]
            }))
        }))
        .route("/v1/reviews", post({
            let key = key.clone();
            move |headers: HeaderMap, Json(req): Json<Value>| async move {
                assert_eq!(headers["Idempotency-Key"], key);
                assert_eq!(req, json!({
                    "entry_id": "entry-1", "expected_revision": 7, "rating": "good", "as_of": 25
                }));
                Json(json!({
                    "entry_id": "entry-1", "entry_revision": 8, "review_log_id": "log-1",
                    "review": review, "interval_days": 2
                }))
            }
        }));
    let (_dir, socket) = spawn_uds_router(router).await;
    let client = VocabdClient::new(socket);
    let listed = client
        .list_entries(&ListEntriesParams {
            q: Some("look up & 词".into()),
            status: Some(EntryStatus::Learning),
            kind: Some(EntryKind::PhrasalVerb),
            source_lang: Some("en".into()),
            limit: Some(12),
            cursor: Some("a+/b=".into()),
            include_total: Some(false),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(listed.next_cursor.as_deref(), Some("next"));
    assert_eq!(listed.items[0].review_state, ReviewPhase::New);

    let err = client
        .patch_entry(
            "entry-1",
            &PatchEntryRequest {
                expected_revision: 7,
                kind: None,
                status: None,
                phonetic: PatchField::Null,
                forms: None,
                tags: None,
                senses: vec![PatchSenseOp::Update {
                    sense_id: "sense-1".into(),
                    pos: None,
                    gloss: None,
                    definition: None,
                    usage_note: PatchField::Value("Pattern".into()),
                    collocations: None,
                    examples: None,
                }],
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(err, VocabClientError::Conflict(message) if message == "stale revision"));

    let patched = client
        .patch_tip(
            "entry-1",
            "tip-1",
            &PatchTipRequest {
                expected_revision: 6,
                kind: None,
                title: PatchField::Null,
                content: None,
                sense_id: PatchField::Value("sense-1".into()),
            },
        )
        .await
        .unwrap();
    assert_eq!(patched.revision, 7);
    assert_eq!(patched.target_lang, "zh-cn");
    assert_eq!(patched.tags, ["reading"]);
    assert_eq!(patched.lookup_count, 2);
    assert_eq!((patched.created_at, patched.updated_at), (10, 20));
    assert_eq!(patched.senses[0].created_at, 11);
    assert_eq!(patched.tips[0].kind, TipKind::Usage);
    assert_eq!(patched.review.due_at, Some(25));

    let due = client
        .get_due_reviews(50, Some("en"), Some("zh-cn"))
        .await
        .unwrap();
    assert_eq!(due.items[0].entry, patched);
    assert_eq!(due.items[0].previews.good.next_due_at, 30);
    let reviewed = client
        .submit_review(
            &key,
            &SubmitReviewRequest {
                entry_id: "entry-1".into(),
                expected_revision: 7,
                rating: ReviewRating::Good,
                as_of: Some(due.as_of),
            },
        )
        .await
        .unwrap();
    assert_eq!(reviewed.entry_revision, 8);
    assert_eq!(reviewed.interval_days, 2);

    assert_eq!(
        client.delete_tip("entry-1", "tip-1", 7).await.unwrap(),
        patched
    );
    client.delete_entry("entry-1", Some(7)).await.unwrap();
}

#[tokio::test]
async fn vocabd_rejects_a_socket_replaced_by_a_symlink_after_connecting() {
    let router = Router::new().route(
        "/health",
        get(|| async {
            Json(json!({
                "status": "ok", "version": "0.1.0", "api_version": 1,
                "schema_manifest_etag": "etag", "due_count": 2
            }))
        }),
    );
    let (dir, socket) = spawn_uds_router(router).await;
    let client = VocabdClient::new(socket.clone());
    let health = client.health().await.unwrap();
    assert_eq!(health.due_count, 2);
    assert_eq!(health.total_entries, 0);
    assert!(health.language_pairs.is_empty());

    let actual_socket = dir.path().join("actual.sock");
    std::fs::rename(&socket, &actual_socket).unwrap();
    std::os::unix::fs::symlink(actual_socket, socket).unwrap();
    assert!(
        matches!(client.health().await, Err(VocabClientError::Protocol(message))
        if message.contains("symlink"))
    );
}

#[tokio::test]
async fn vocabd_schema_etag_mismatch_blocks_writes() {
    let router = Router::new()
        .route(
            "/health",
            get(|| async {
                Json(VocabdHealth {
                    status: "ok".into(),
                    version: "0.1.0".into(),
                    api_version: 1,
                    schema_manifest_etag: "etag-A".into(),
                    due_count: 1,
                    ..Default::default()
                })
            }),
        )
        .route(
            "/v1/schema",
            get(|| async {
                let mut m = SchemaManifest::bundled();
                m.manifest_etag = "etag-B".into();
                Json(m)
            }),
        );
    let (_dir, sock) = spawn_uds_router(router).await;
    let client = VocabdClient::new(sock);
    let h = client.health().await.unwrap();
    let s = client.fetch_schema_manifest().await.unwrap();

    let cli = Cli::parse_from(["konyac-tui"]);
    let mut app = App::new(&cli, TuiConfig::default(), InitialCapture::default());
    app.handle_app_event(AppEvent::VocabdSnapshot {
        meta_gen: 1,
        health: Ok(h),
        schema: Some(Ok(s)),
    });
    assert!(!app.vocabd_writable);
    assert!(app.vocab_writes_blocked_reason.is_some());
}

#[test]
fn app_dispatches_initial_translation_without_overriding_daemon_default_lang() {
    let cli = Cli::parse_from(["konyac-tui", "hello", "world"]);
    let capture = InitialCapture {
        text: "hello world".into(),
        auto_translate: true,
        popup_mode: true,
        warnings: vec![],
    };
    let mut app = App::new(&cli, TuiConfig::default(), capture);
    let actions = app.start_initial_translation_if_needed();
    match actions.as_slice() {
        [Action::StartTranslate { req, .. }] => {
            assert_eq!(req.target_lang, None);
            assert_eq!(req.service, None);
            assert_eq!(req.model, None);
        }
        other => panic!("unexpected actions: {other:?}"),
    }
    let raw: Value = serde_json::to_value(SchemaManifest::bundled()).unwrap();
    assert!(SchemaManifest::validate_from_raw(&raw).is_ok());
}

#[tokio::test]
async fn pty_unified_wordbook_reviews_with_offline_translation() {
    let manifest = SchemaManifest::bundled();
    let etag = manifest.manifest_etag.clone();
    let entry = json!({
        "id": "pty-entry", "revision": 7, "lemma": "pty-lemma", "kind": "word",
        "source_lang": "en", "target_lang": "zh-cn", "status": "learning",
        "lookup_count": 2, "sense_count": 1, "tip_count": 0, "primary_gloss": "pty-answer",
        "review_state": "new", "updated_at": 20,
        "senses": [{"id": "pty-sense", "pos": "noun", "gloss": "pty-answer", "definition": "A test card"}]
    });
    let previews: serde_json::Map<String, Value> = ["again", "hard", "good", "easy"]
        .into_iter()
        .enumerate()
        .map(|(index, rating)| (rating.into(), json!({
            "rating": rating, "next_state": "learning", "next_due_at": 30, "interval_days": index
        })))
        .collect();
    let ratings = Arc::new(Mutex::new(Vec::new()));
    let router = Router::new()
        .route("/health", get(move || async move {
            Json(json!({
                "status": "ok", "version": "0.1.0", "api_version": 1,
                "schema_manifest_etag": etag, "due_count": 1, "total_entries": 1,
                "language_pairs": [{"source_lang": "en", "target_lang": "zh-cn",
                    "total_entries": 1, "due_count": 1, "last_updated_at": 20}]
            }))
        }))
        .route("/v1/schema", get(move || async move { Json(manifest) }))
        .route("/v1/entries", get({
            let entry = entry.clone();
            move |uri: Uri| async move {
                assert_eq!(uri.query(), Some("source_lang=en&target_lang=zh-cn&limit=30&include_total=true"));
                Json(json!({"items": [entry], "total_count": 1}))
            }
        }))
        .route("/v1/entries/pty-entry", get({
            let entry = entry.clone();
            move || async move { Json(entry) }
        }))
        .route("/v1/reviews/due", get({
            let ratings = Arc::clone(&ratings);
            move |uri: Uri| async move {
                assert_eq!(uri.query(), Some("limit=50&source_lang=en&target_lang=zh-cn"));
                let items = if ratings.lock().unwrap().len() < 2 {
                    vec![json!({"entry": entry, "previews": previews})]
                } else {
                    Vec::new()
                };
                Json(json!({"as_of": 25, "scheduler_policy_version": "fsrs5-v1", "total_due": items.len(), "items": items}))
            }
        }))
        .route("/v1/reviews", post({
            let ratings = Arc::clone(&ratings);
            move |headers: HeaderMap, Json(rating): Json<Value>| async move {
                let key = headers["Idempotency-Key"].to_str().unwrap().to_owned();
                let mut ratings = ratings.lock().unwrap();
                ratings.push((key, rating));
                if ratings.len() == 1 {
                    return (StatusCode::SERVICE_UNAVAILABLE, Json(json!({"code": "unavailable", "error": "Retry test"})));
                }
                (StatusCode::OK, Json(json!({
                    "entry_id": "pty-entry", "entry_revision": 8, "review_log_id": "log-1",
                    "review": {"algorithm": "fsrs5-v1", "state": "learning", "due_at": 30,
                        "stability": 1.0, "difficulty": 1.0, "reps": 1, "lapses": 0},
                    "interval_days": 2
                })))
            }
        }));
    let (dir, socket) = spawn_uds_router(router).await;
    let config = dir.path().join("tui.toml");
    std::fs::write(&config, format!(
        "history_max_entries = 0\nicons = \"ascii\"\nvocab_bin = \"unused\"\nvocabd_socket = {:?}\n[keybindings.translate_normal]\nlaunch_vocab = \"o\"\n",
        socket
    )).unwrap();
    let other_config = dir.path().join("other-tui.toml");
    std::fs::write(
        &other_config,
        "history_max_entries = 0\nvocabd_socket = \"/tmp/konyac-pty-unused.sock\"\n",
    )
    .unwrap();
    let script = r#"
import fcntl, os, pty, select, struct, subprocess, sys, tempfile, termios, time

binary, socket, missing_konyac, config, other_config = sys.argv[1:]

def run_case(flag=None):
    master, slave = pty.openpty()
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 28, 116, 0, 0))
    original = termios.tcgetattr(slave)
    pipe_r, pipe_w = os.pipe()
    os.write(pipe_w, b"hello piped world" if flag is None else b"\xffignored")
    if flag is None:
        os.close(pipe_w)
        pipe_w = None

    def setup_terminal():
        os.setsid()
        fcntl.ioctl(slave, termios.TIOCSCTTY, 0)

    args = [binary, "--endpoint", f"unix:{missing_konyac}", "--tui-config", config]
    env = dict(os.environ, KONYAC_VOCABD_SOCKET="/tmp/konyac-pty-unused.sock")
    if flag == "--vocab":
        args[-1] = other_config
        args += [flag, "--vocabd-socket", socket]
    elif flag == "--review":
        args += [flag, "--vocabd-socket", ""]
        env["KONYAC_VOCABD_SOCKET"] = ""
    with tempfile.TemporaryFile() as stdout:
        proc = subprocess.Popen(args, stdin=pipe_r, stdout=stdout, stderr=slave,
                                env=env, preexec_fn=setup_terminal)
        os.close(pipe_r)
        seen = bytearray()
        offset = 0
        columns = 116

        def expect(marker):
            nonlocal offset, columns
            start = time.monotonic()
            repainted = False
            while time.monotonic() < start + 5:
                found = seen.find(marker, offset)
                if found >= 0:
                    offset = found + len(marker)
                    return
                if proc.poll() is not None:
                    break
                if not repainted and time.monotonic() > start + 0.5:
                    # Ratatui can split changed text around cells shared with the old frame.
                    columns = 118 if columns == 116 else 116
                    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 28, columns, 0, 0))
                    repainted = True
                if select.select([master], [], [], 0.05)[0]:
                    seen.extend(os.read(master, 65536))
            raise AssertionError(f"missing {marker!r}, exit={proc.poll()}: {seen[-5000:]!r}")

        def wait_exit(timeout=4):
            deadline = time.monotonic() + timeout
            while time.monotonic() < deadline:
                if select.select([master], [], [], 0.05)[0]:
                    try:
                        chunk = os.read(master, 65536)
                        if chunk:
                            seen.extend(chunk)
                    except OSError:
                        pass
                rc = proc.poll()
                if rc is not None:
                    while select.select([master], [], [], 0)[0]:
                        try:
                            chunk = os.read(master, 65536)
                            if not chunk:
                                break
                            seen.extend(chunk)
                        except OSError:
                            break
                    return rc
            raise subprocess.TimeoutExpired(proc.args, timeout)

        try:
            if flag is None:
                for word in (b"hello", b"piped", b"world"):
                    expect(word)
                os.write(master, b"\t")
                expect(b"Detail")
                expect(b"pty-lemma")
                assert not (termios.tcgetattr(slave)[3] & termios.ICANON)

                # Confirm Kitty enhancement before splitting the paste opener across reads.
                os.write(master, b"\x1b[?31u\x1b")
                time.sleep(0.04)
                os.write(master, b"[200")
                time.sleep(0.30)
                os.write(master, b"~q\x1b[20")
                time.sleep(0.04)
                os.write(master, b"1~\x1b[0;;113u")
                os.write(master, b"\t")
                expect(b"FSRS Review")
                expect(b"Reveal")
                os.write(master, b" ")
                expect(b"[3]")
                expect(b"Good")
                expect(b"(2d)")
                os.write(master, b"3")
                expect(b"[Enter/R]")
                os.write(master, b"\r")
                expect(b"reviews")
                # Esc never switches primary tabs out of Review; Tab cycles Review -> Translate.
                os.write(master, b"\x1b[27u\t")
                expect(b"Source")
            elif flag == "--vocab":
                expect(b"Entries")
                expect(b"pty-lemma")
            else:
                expect(b"FSRS Review")
                expect(b"reviews")

            os.write(master, b"q")
            assert wait_exit(4) == 0
            for seq in (b"\x1b[?1049h", b"\x1b[?1049l", b"\x1b[?2004l", b"\x1b[<u"):
                assert seq in seen, f"missing terminal sequence {seq!r}"
            assert seen.count(b"\x1b[?1049h") == seen.count(b"\x1b[?1049l") == 1
            try:
                assert termios.tcgetattr(slave) == original, "termios attributes leaked"
            except termios.error as err:
                if sys.platform != "darwin" or not err.args or err.args[0] != 25:
                    raise
            assert stdout.tell() == 0, "TUI wrote to redirected stdout"
        finally:
            if proc.poll() is None:
                if master is not None:
                    os.close(master)
                    master = None
                proc.kill()
                proc.wait(timeout=3)
            for fd in (master, slave, pipe_w):
                if fd is not None:
                    os.close(fd)

for flag in (None, "--vocab", "--review"):
    run_case(flag)
"#;
    let output = tokio::process::Command::new("python3")
        .arg("-c")
        .arg(script)
        .arg(env!("CARGO_BIN_EXE_konyac-tui"))
        .arg(socket)
        .arg(dir.path().join("offline-konyac.sock"))
        .arg(config)
        .arg(other_config)
        .output()
        .await
        .expect("failed to execute python3 PTY test");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let ratings = ratings.lock().unwrap();
    assert_eq!(ratings.len(), 2);
    assert_eq!(ratings[0], ratings[1]);
    assert_eq!(
        uuid::Uuid::parse_str(&ratings[0].0)
            .unwrap()
            .get_version_num(),
        7
    );
    assert_eq!(
        ratings[0].1,
        json!({"entry_id": "pty-entry", "expected_revision": 7, "rating": "good"})
    );
}

#[tokio::test]
async fn konyac_client_times_out_on_header_stall_and_error_body_stall() {
    use std::time::Duration;

    // 1. Peer accepts TCP connection and stalls before sending HTTP headers
    let hdr_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let hdr_addr = hdr_listener.local_addr().unwrap();
    tokio::spawn(async move {
        if let Ok((_stream, _)) = hdr_listener.accept().await {
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    });
    let client_hdr = KonyacClient::new(
        Endpoint::parse(&format!("http://{hdr_addr}")).unwrap(),
        None,
        None,
    )
    .with_idle_timeout(Duration::from_millis(120));
    let err = client_hdr
        .complete_structured(&TranslateRequest {
            text: "hi".into(),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert!(
        err.to_string()
            .contains("Timed out waiting for daemon response headers"),
        "unexpected error: {err}"
    );

    // 2. Peer returns 500 headers and stalls mid-error-body
    let body_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let body_addr = body_listener.local_addr().unwrap();
    tokio::spawn(async move {
        if let Ok((mut stream, _)) = body_listener.accept().await {
            let mut buf = [0u8; 1024];
            let _ = stream.read(&mut buf).await;
            let _ = stream
                .write_all(
                    b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 100\r\n\r\n{\"code\":",
                )
                .await;
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    });
    let client_body = KonyacClient::new(
        Endpoint::parse(&format!("http://{body_addr}")).unwrap(),
        None,
        None,
    )
    .with_idle_timeout(Duration::from_millis(120));
    let err2 = client_body
        .complete_structured(&TranslateRequest {
            text: "hi".into(),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert!(
        err2.to_string()
            .contains("Timed out reading daemon error response body"),
        "unexpected error: {err2}"
    );
}

#[tokio::test]
async fn tip_preview_supports_entry_level_and_sense_level_attachment() {
    let attached_reqs: Arc<Mutex<Vec<AttachTipRequest>>> = Arc::new(Mutex::new(Vec::new()));
    let attached_ref = Arc::clone(&attached_reqs);

    let router = Router::new()
        .route(
            "/v1/match",
            post(|| async {
                Json(MatchResponse {
                    matches: vec![MatchHit {
                        entry_id: "entry-1".into(),
                        lemma: "charge".into(),
                        status: "learning".into(),
                        glosses: vec!["充电".into(), "指控".into()],
                    }],
                })
            }),
        )
        .route(
            "/v1/entries/entry-1",
            get(|| async {
                Json(EntryDetail {
                    id: "entry-1".into(),
                    source_lang: "en".into(),
                    lemma: "charge".into(),
                    status: "learning".into(),
                    senses: vec![
                        EntrySenseDetail {
                            id: "sense-1".into(),
                            pos: "v.".into(),
                            gloss: "充电".into(),
                            ..Default::default()
                        },
                        EntrySenseDetail {
                            id: "sense-2".into(),
                            pos: "v.".into(),
                            gloss: "指控".into(),
                            ..Default::default()
                        },
                    ],
                    ..Default::default()
                })
            }),
        )
        .route(
            "/v1/entries/entry-1/tips",
            post(move |Json(req): Json<AttachTipRequest>| {
                let captured = Arc::clone(&attached_ref);
                async move {
                    captured.lock().unwrap().push(req);
                    Json(SavedTipResponse {
                        id: "tip-1".into(),
                        entry_id: "entry-1".into(),
                        entry_revision: 2,
                    })
                }
            }),
        );

    let (_dir, sock_path) = spawn_uds_router(router).await;
    let client = VocabdClient::new(sock_path);
    let matches = client.match_text("auto", "charge", 5).await.unwrap();
    let detail = client.get_entry(&matches[0].entry_id).await.unwrap();

    let mut targets = vec![TipAttachTarget::ExistingEntry {
        entry_id: detail.id.clone(),
        lemma: detail.lemma.clone(),
        status: detail.status.clone(),
        source_lang: detail.source_lang.clone(),
        glosses: matches[0].glosses.clone(),
    }];
    for s in detail.senses {
        targets.push(TipAttachTarget::ExistingSense {
            entry_id: detail.id.clone(),
            lemma: detail.lemma.clone(),
            sense_id: s.id,
            pos: s.pos,
            gloss: s.gloss,
        });
    }
    targets.push(TipAttachTarget::CreateWithFallbackCard {
        lemma: "charge".into(),
        source_lang: "en".into(),
    });

    let cli = Cli::parse_from(["konyac-tui"]);
    let mut app = App::new(&cli, TuiConfig::default(), InitialCapture::default());
    let mut manifest = SchemaManifest::bundled();
    manifest.from_daemon = true;
    app.handle_app_event(AppEvent::VocabdSnapshot {
        meta_gen: 1,
        health: Ok(VocabdHealth {
            status: "ok".into(),
            version: "0.1.0".into(),
            api_version: 1,
            schema_manifest_etag: manifest.manifest_etag.clone(),
            due_count: 0,
            ..Default::default()
        }),
        schema: Some(Ok(manifest.clone())),
    });

    let pid = app.alloc_preview_id();
    app.overlay = Some(Overlay::TipPreview(Box::new(TipPreviewState::Ready {
        preview_id: pid,
        tip: ExtractTipOutput {
            target_lemma: "charge".into(),
            kind: TipKind::Contrast,
            title: "charge vs accuse".into(),
            content: "Long tip body...\nline2\nline3".into(),
        },
        targets,
        selected_target: 0,
        source_text: "charge".into(),
        source_lang: "en".into(),
        target_lang: "zh-CN".into(),
        manifest,
        scroll: 0,
        edit_rev: 0,
        editing: None,
        save_state: SaveState::Idle,
    })));

    // Scroll tip body via PageDown, then move target down twice to select sense-2!
    app.handle_key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE));
    if let Some(Overlay::TipPreview(s)) = &app.overlay
        && let TipPreviewState::Ready { scroll, .. } = s.as_ref()
    {
        assert_eq!(*scroll, 4);
    } else {
        panic!("expected TipPreview::Ready");
    }

    app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE));
    let actions = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    let (job_id, key, entry_id, req) = match actions.as_slice() {
        [
            Action::SaveTipAttach {
                job_id,
                idempotency_key,
                entry_id,
                req,
            },
        ] => (
            *job_id,
            idempotency_key.clone(),
            entry_id.clone(),
            req.clone(),
        ),
        other => panic!("unexpected actions: {other:?}"),
    };
    assert_eq!(entry_id, "entry-1");
    assert_eq!(req.sense_id.as_deref(), Some("sense-2"));

    let saved = client.attach_tip(&entry_id, &key, &req).await;
    assert!(saved.is_ok());
    app.handle_app_event(AppEvent::TipSaved {
        job_id,
        result: saved,
    });
    assert!(app.overlay.is_none());
    assert_eq!(
        attached_reqs.lock().unwrap()[0].sense_id.as_deref(),
        Some("sense-2")
    );
}

struct PathBufPair {
    _dir: TempDir,
    path: std::path::PathBuf,
}

impl PathBufPair {
    fn missing() -> Self {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("missing.sock");
        Self { _dir: dir, path }
    }
}

#[tokio::test]
async fn workbench_prefetch_and_manual_preview_run_in_parallel() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;
    use tokio::sync::Barrier;

    let workbench_pair = Arc::new(Barrier::new(2));
    let card_requests = Arc::new(AtomicUsize::new(0));
    let active_cards = Arc::new(AtomicUsize::new(0));
    let peak_cards = Arc::new(AtomicUsize::new(0));
    let (entered_tx, mut entered_rx) = mpsc::unbounded_channel();
    let release_first = Arc::new(tokio::sync::Semaphore::new(0));
    let release_remaining = Arc::new(tokio::sync::Semaphore::new(0));
    let translate = {
        let card_requests = Arc::clone(&card_requests);
        let peak_cards = Arc::clone(&peak_cards);
        let release_first = Arc::clone(&release_first);
        let release_remaining = Arc::clone(&release_remaining);
        move |Json(req): Json<TranslateRequest>| {
            let workbench_pair = Arc::clone(&workbench_pair);
            let card_requests = Arc::clone(&card_requests);
            let active_cards = Arc::clone(&active_cards);
            let peak_cards = Arc::clone(&peak_cards);
            let release_first = Arc::clone(&release_first);
            let release_remaining = Arc::clone(&release_remaining);
            let entered = entered_tx.clone();
            async move {
                let response = if let Some(schema) = &req.json_schema {
                    let input: Value = serde_json::from_str(&req.text).unwrap();
                    if schema["properties"].get("items").is_some() {
                        assert_eq!(input["target_count"], 4);
                        assert_eq!(input["user_cefr"], "B2");
                        assert_eq!(req.thinking, Some(ThinkingLevel::Minimal));
                        assert!(input.get("known_vocab").is_none());
                        json!({
                            "source_lang": "en", "has_more": false,
                            "items": (["ephemeral", "ubiquitous", "serendipity", "resilient"].map(|lemma| json!({
                                "lemma": lemma, "gloss": format!("{lemma} meaning"),
                                "kind": "word", "cefr": "C1"
                            }))),
                        })
                    } else {
                        let lemma = input["target_expression"].as_str().unwrap();
                        let is_workbench = input.get("preview_gloss").is_some();
                        let definition = if is_workbench {
                            let num = card_requests.fetch_add(1, Ordering::SeqCst);
                            let active = active_cards.fetch_add(1, Ordering::SeqCst) + 1;
                            peak_cards.fetch_max(active, Ordering::SeqCst);
                            entered.send("workbench").unwrap();
                            if num < 2 {
                                workbench_pair.wait().await;
                            }
                            let release = if lemma == "ephemeral" {
                                release_first
                            } else {
                                release_remaining
                            };
                            release.acquire().await.unwrap().forget();
                            active_cards.fetch_sub(1, Ordering::SeqCst);
                            "workbenchcardready"
                        } else {
                            assert_eq!(lemma, "ubiquitous");
                            entered.send("manual").unwrap();
                            "previewcardready"
                        };
                        let card = json!({
                            "lemma": lemma, "kind": "word", "phonetic": "", "pos": "adj.",
                            "gloss": "test gloss", "definition": definition, "usage_note": "",
                            "collocations": [], "examples": [], "forms": []
                        });
                        if lemma == "ubiquitous" {
                            assert_eq!(input["existing_senses"][0]["gloss"], "everywhere");
                            assert_eq!(
                                schema["properties"]["matched_sense_id"]["type"],
                                json!(["string", "null"])
                            );
                            assert_eq!(
                                schema["properties"]["card"]["properties"],
                                SchemaManifest::bundled().schemas.vocab_card_v1["properties"]
                            );
                            json!({"matched_sense_id": null, "card": card})
                        } else {
                            assert_ne!(lemma, "resilient", "covered rows must use the stored card");
                            assert_eq!(schema["properties"]["senses"]["minItems"], 1);
                            assert_eq!(schema["properties"]["senses"]["maxItems"], 4);
                            json!({
                                "lemma": lemma, "kind": "word", "phonetic": "", "forms": [],
                                "senses": [{
                                    "pos": "adj.", "gloss": "test gloss", "definition": definition,
                                    "usage_note": "", "collocations": [], "examples": []
                                }]
                            })
                        }
                    }.to_string()
                } else {
                    "translationready".to_string()
                };
                Sse::new(stream::iter([
                    Ok::<_, Infallible>(Event::default().data(response)),
                    Ok(Event::default().event("done").data("[DONE]")),
                ]))
            }
        }
    };
    let endpoint = spawn_tcp_router(Router::new().route("/translate", post(translate))).await;
    let (_socket_dir, socket) = spawn_uds_router(
        Router::new()
            .route(
                "/v1/match",
                post(|| async {
                    Json(MatchResponse {
                        matches: vec![
                            MatchHit {
                                entry_id: "entry-known".into(),
                                lemma: "ubiquitous".into(),
                                status: "learning".into(),
                                glosses: vec!["everywhere".into()],
                            },
                            MatchHit {
                                entry_id: "entry-covered".into(),
                                lemma: "resilient".into(),
                                status: "mastered".into(),
                                glosses: vec!["resilient meaning".into()],
                            },
                        ],
                    })
                }),
            )
            .route(
                "/v1/entries/entry-known",
                get(|| async {
                    Json(EntryDetail {
                        id: "entry-known".into(),
                        source_lang: "en".into(),
                        lemma: "ubiquitous".into(),
                        status: "learning".into(),
                        senses: vec![EntrySenseDetail {
                            id: "sense-known".into(),
                            pos: "adj.".into(),
                            gloss: "everywhere".into(),
                            ..Default::default()
                        }],
                        ..Default::default()
                    })
                }),
            )
            .route(
                "/v1/entries/entry-covered",
                get(|| async {
                    Json(EntryDetail {
                        id: "entry-covered".into(),
                        source_lang: "en".into(),
                        lemma: "resilient".into(),
                        status: "mastered".into(),
                        phonetic: Some("storedipa".into()),
                        senses: vec![EntrySenseDetail {
                            id: "sense-covered".into(),
                            pos: "adj.".into(),
                            gloss: "resilient meaning".into(),
                            definition: "storedcardready".into(),
                            ..Default::default()
                        }],
                        ..Default::default()
                    })
                }),
            ),
    )
    .await;
    let config_dir = TempDir::new().unwrap();
    let tui_config = config_dir.path().join("tui.toml");
    let daemon_config = config_dir.path().join("daemon.toml");
    std::fs::write(
        &tui_config,
        format!("vocab_card_concurrency = 2\nvocabd_socket = {:?}\n", socket),
    )
    .unwrap();
    std::fs::write(&daemon_config, "[server]\n").unwrap();

    let pty_script = r#"
import fcntl, os, pty, select, struct, subprocess, sys, termios, time
binary, endpoint, tui_cfg, daemon_cfg = sys.argv[1:]
master, slave = pty.openpty()
fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 35, 120, 0, 0))

def setup_terminal():
    os.setsid()
    fcntl.ioctl(slave, termios.TIOCSCTTY, 0)

proc = subprocess.Popen([binary, "--endpoint", endpoint, "--tui-config", tui_cfg,
                         "--config", daemon_cfg, "ephemeral ubiquitous serendipity resilient"],
                        stdin=subprocess.DEVNULL, stdout=slave, stderr=slave,
                        preexec_fn=setup_terminal)
os.close(slave)

def expect(marker):
    output = b""
    deadline = time.monotonic() + 8
    while time.monotonic() < deadline:
        if select.select([master], [], [], 0.1)[0]:
            output += os.read(master, 65536)
            if marker in output:
                return
    raise AssertionError(f"missing {marker!r}: {output[-5000:]!r}")

def drain_for(seconds):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        remaining = max(0.0, deadline - time.monotonic())
        if select.select([master], [], [], min(0.05, remaining))[0]:
            try:
                os.read(master, 65536)
            except OSError:
                break

def wait_exit(timeout=4):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if select.select([master], [], [], 0.05)[0]:
            try:
                os.read(master, 65536)
            except OSError:
                pass
        rc = proc.poll()
        if rc is not None:
            return rc
    raise subprocess.TimeoutExpired(proc.args, timeout)

try:
    expect(b"translationready")
    os.write(master, b"v")
    expect(b"workbenchcardready")
    os.write(master, b"aubiquitous\r")
    expect(b"previewcardready")
    os.write(master, b"\x1b")
    drain_for(0.1)
    os.write(master, b"vG")
    expect(b"storedcardready")
    os.write(master, b"aresilient\r")
    expect(b"storedipa")
    os.write(master, b"\x1b")
    drain_for(0.1)
    os.write(master, b"q")
    assert wait_exit(4) == 0
finally:
    if proc.poll() is None:
        if master is not None:
            os.close(master)
            master = None
        proc.kill()
        proc.wait(timeout=2)
    if master is not None:
        os.close(master)
"#;
    let child = tokio::process::Command::new("python3")
        .arg("-c")
        .arg(pty_script)
        .arg(env!("CARGO_BIN_EXE_konyac-tui"))
        .arg(endpoint)
        .arg(tui_config)
        .arg(daemon_config)
        .env(
            "KONYAC_HISTORY_PATH",
            config_dir.path().join("history.json"),
        )
        .kill_on_drop(true)
        .output();
    let verify_window = async {
        for _ in 0..2 {
            assert_eq!(
                tokio::time::timeout(Duration::from_secs(5), entered_rx.recv())
                    .await
                    .unwrap(),
                Some("workbench")
            );
        }
        assert!(
            tokio::time::timeout(Duration::from_millis(150), entered_rx.recv())
                .await
                .is_err()
        );
        release_first.add_permits(1);
        let mut started = [
            tokio::time::timeout(Duration::from_secs(5), entered_rx.recv())
                .await
                .unwrap()
                .unwrap(),
            tokio::time::timeout(Duration::from_secs(5), entered_rx.recv())
                .await
                .unwrap()
                .unwrap(),
        ];
        started.sort_unstable();
        assert_eq!(started, ["manual", "workbench"]);
        release_remaining.add_permits(2);
    };
    let (output, ()) = tokio::join!(child, verify_window);
    let output = output.unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(card_requests.load(Ordering::SeqCst), 3);
    assert_eq!(peak_cards.load(Ordering::SeqCst), 2);
}
