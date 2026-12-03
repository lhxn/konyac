#![cfg(unix)]

use konyac_vocabd::db::{
    ApiError,
    migrations::run_migrations,
    now_ms,
    repo::{ListEntriesQuery, get_due_reviews, get_entry, list_entries, save_entry},
};
use konyac_vocabd::{DataDirLock, DbPool, SocketGuard, router, validate_persistent_db_path};
use reqwest::{Client, Method, RequestBuilder, Response, StatusCode, header};
use rusqlite::Connection;
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    fs,
    io::ErrorKind,
    os::unix::{fs::PermissionsExt, net::UnixListener as StdUnixListener},
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};
use tempfile::{TempDir, tempdir_in};
use tokio::{net::UnixListener, sync::oneshot, task::JoinHandle};
use uuid::Uuid;
use vocab_core::{
    ApiErrorBody,
    ApiErrorCode::{self, Conflict, InvalidRequest, NotFound, UnprocessableEntity},
    DueReviewsResponse, EntryDetail, EntryListResponse, ExportSnapshot, MatchResponse, ReviewPhase,
    ReviewRating, SavedEntryResponse, SavedTipResponse, SchemaManifest, SubmitReviewRequest,
    SubmitReviewResponse, VocabdHealth, authoritative_schema_manifest,
};

const ENTRIES: &str = "/v1/entries";
const REVIEWS: &str = "/v1/reviews";
const DUE: &str = "/v1/reviews/due";
const JSON_EXPORT: &str = "/v1/export?format=json";
const TSV_EXPORT: &str = "/v1/export?format=anki_tsv";

struct Server {
    client: Client,
    stop: Option<oneshot::Sender<()>>,
    task: JoinHandle<()>,
}

impl Server {
    fn start(db_path: &Path, socket_path: &Path) -> Self {
        let app = router(DbPool::open(db_path).expect("open test database"));
        let listener = UnixListener::bind(socket_path).expect("bind test Unix socket");
        let (stop, shutdown) = oneshot::channel();
        let task = tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(async { drop(shutdown.await) })
                .await
                .expect("serve daemon router");
        });
        let client = Client::builder()
            .unix_socket(socket_path)
            .no_proxy()
            .http1_only()
            .timeout(Duration::from_secs(15))
            .build()
            .expect("build UDS client");
        Self {
            client,
            stop: Some(stop),
            task,
        }
    }

    async fn shutdown(mut self) {
        self.stop.take().unwrap().send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(10), &mut self.task)
            .await
            .expect("server shutdown timed out")
            .expect("server task panicked");
    }

    fn request(&self, method: Method, path: &str) -> RequestBuilder {
        self.client
            .request(method, format!("http://localhost{path}"))
    }

    async fn get<T: DeserializeOwned>(&self, path: &str) -> T {
        success(self.request(Method::GET, path)).await
    }

    async fn create(&self, body: &Value) -> SavedEntryResponse {
        success(self.post_keyed(ENTRIES, &key(), body)).await
    }

    fn post_keyed(&self, path: &str, key: &str, body: &impl Serialize) -> RequestBuilder {
        self.request(Method::POST, path)
            .header("Idempotency-Key", key)
            .json(body)
    }

    async fn detail(&self, id: &str) -> EntryDetail {
        self.get(&entry_path(id)).await
    }

    async fn patch(&self, path: &str, body: Value) -> EntryDetail {
        success(self.request(Method::PATCH, path).json(&body)).await
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn test_dir() -> TempDir {
    // Keep the socket pathname short even in a deeply nested worktree or TMPDIR.
    tempdir_in("/tmp").expect("create test directory")
}

fn start() -> (TempDir, Server) {
    let dir = test_dir();
    let server = Server::start(&dir.path().join("db"), &dir.path().join("http.sock"));
    (dir, server)
}

fn key() -> String {
    Uuid::now_v7().to_string()
}

fn entry_path(id: &str) -> String {
    format!("{ENTRIES}/{id}")
}

fn tip_path(entry: &str, tip: &str) -> String {
    format!("{ENTRIES}/{entry}/tips/{tip}")
}

async fn send(request: RequestBuilder) -> Response {
    request.send().await.expect("send HTTP request over UDS")
}

async fn body_with_status(request: RequestBuilder, expected: StatusCode) -> String {
    let response = send(request.try_clone().expect("clone test request")).await;
    let status = response.status();
    let body = response.text().await.expect("read response body");
    assert_eq!(status, expected, "{request:?} returned {body}");
    body
}

async fn success<T: DeserializeOwned>(request: RequestBuilder) -> T {
    let body = body_with_status(request, StatusCode::OK).await;
    serde_json::from_str(&body).unwrap_or_else(|err| panic!("decode response {body}: {err}"))
}

async fn error(request: RequestBuilder, code: ApiErrorCode) -> String {
    let body = body_with_status(
        request,
        StatusCode::from_u16(code.http_status_u16()).unwrap(),
    )
    .await;
    let error: ApiErrorBody = serde_json::from_str(&body)
        .unwrap_or_else(|err| panic!("decode error envelope {body}: {err}"));
    assert_eq!(error.code, code.as_str(), "{body}");
    assert!(!error.error.trim().is_empty(), "{body}");
    error.error
}

fn entry(lemma: &str) -> Value {
    json!({
        "source_lang": "en",
        "target_lang": "fr",
        "lemma": lemma,
        "kind": "word",
        "status": "learning",
        "sense": {"pos": "noun", "gloss": "meaning", "definition": "A sample definition."}
    })
}

fn note(content: &str) -> Value {
    json!({"kind": "note", "content": content, "source": "manual"})
}

fn mode(path: &Path) -> u32 {
    fs::symlink_metadata(path).unwrap().permissions().mode() & 0o777
}

#[test]
fn persistent_db_path_rejects_runtime_locations() {
    const TEST: &str = "persistent_db_path_rejects_runtime_locations";
    const RUNTIME: &str = "/run/user/vocabd-adversarial";
    if std::env::var_os("XDG_RUNTIME_DIR").as_deref() != Some(Path::new(RUNTIME).as_os_str()) {
        // Change the environment only in a child process, independent of parallel tests.
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", TEST])
            .env("XDG_RUNTIME_DIR", RUNTIME)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }

    for path in [
        PathBuf::from("/tmp/konyac/vocab.db"),
        PathBuf::from("/dev/shm/konyac/vocab.db"),
        Path::new(RUNTIME).join("konyac/vocab.db"),
    ] {
        assert!(validate_persistent_db_path(&path).is_err(), "{path:?}");
    }
    for path in [
        "/home/vocab-user/.local/share/konyac-vocab/vocab.db",
        "/var/lib/konyac-vocab/vocab.db",
    ] {
        assert!(
            validate_persistent_db_path(Path::new(path)).is_ok(),
            "{path}"
        );
    }
}

#[test]
fn database_lock_repairs_permissions_and_excludes_second_writer() {
    let dir = test_dir();
    let data = dir.path().join("data");
    fs::create_dir(&data).unwrap();
    fs::set_permissions(&data, fs::Permissions::from_mode(0o755)).unwrap();
    let db = data.join("vocab.db");
    fs::write(&db, b"existing data").unwrap();
    fs::set_permissions(&db, fs::Permissions::from_mode(0o644)).unwrap();

    let lock = DataDirLock::acquire_and_prepare(&db).unwrap();
    assert_eq!(lock.db_path, db.canonicalize().unwrap());
    assert_eq!(mode(&data), 0o700);
    assert_eq!(mode(&db), 0o600);
    assert_eq!(mode(&data.join("vocab.db.lock")), 0o600);
    assert_eq!(fs::read(&db).unwrap(), b"existing data");
    assert_eq!(
        DataDirLock::acquire_and_prepare(&data.join("./vocab.db"))
            .err()
            .expect("second live database lock succeeded")
            .kind(),
        ErrorKind::WouldBlock
    );
    drop(lock);
    assert!(DataDirLock::acquire_and_prepare(&db).is_ok());
}

#[tokio::test]
async fn socket_guard_preserves_live_and_foreign_paths_then_replaces_dead_socket() {
    let dir = test_dir();
    let runtime = dir.path().join("runtime");
    fs::create_dir(&runtime).unwrap();
    fs::set_permissions(&runtime, fs::Permissions::from_mode(0o755)).unwrap();
    let path = runtime.join("daemon.sock");

    fs::write(&path, b"keep me").unwrap();
    assert_eq!(
        SocketGuard::bind(&path).await.err().unwrap().kind(),
        ErrorKind::AlreadyExists
    );
    assert_eq!(fs::read(&path).unwrap(), b"keep me");
    fs::remove_file(&path).unwrap();

    let live = StdUnixListener::bind(&path).unwrap();
    assert_eq!(
        SocketGuard::bind(&path).await.err().unwrap().kind(),
        ErrorKind::AddrInUse
    );
    drop(live);
    assert!(path.exists());
    let (listener, guard) = SocketGuard::bind(&path).await.unwrap();
    assert_eq!(mode(&runtime), 0o700);
    assert_eq!(mode(&path), 0o600);
    assert_eq!(
        SocketGuard::bind(&path).await.err().unwrap().kind(),
        ErrorKind::WouldBlock
    );
    let _client = tokio::net::UnixStream::connect(&path).await.unwrap();
    tokio::time::timeout(Duration::from_secs(2), listener.accept())
        .await
        .unwrap()
        .unwrap();
    drop((listener, guard));
    assert!(!path.exists());
    assert!(SocketGuard::bind(&path).await.is_ok());
}

#[tokio::test]
async fn schema_and_health_publish_the_authoritative_manifest() {
    let (_dir, server) = start();
    let schema: SchemaManifest = server.get("/v1/schema").await;
    let health: VocabdHealth = server.get("/health").await;
    let authoritative = authoritative_schema_manifest();
    assert_eq!(schema.api_version, 1);
    assert_eq!(health.api_version, 1);
    assert_eq!(schema.manifest_etag, authoritative.manifest_etag);
    assert_eq!(health.schema_manifest_etag, authoritative.manifest_etag);
    assert_eq!(
        serde_json::to_value(schema).unwrap(),
        serde_json::to_value(authoritative).unwrap()
    );
}

#[tokio::test]
async fn missing_or_malformed_keys_and_json_use_invalid_request_envelope() {
    let (_dir, server) = start();
    let saved = server.create(&entry("anchor")).await;
    for (path, body) in [
        (ENTRIES.into(), entry("invalid-key")),
        (format!("{ENTRIES}/{}/tips", saved.id), note("a note")),
        (
            REVIEWS.into(),
            json!({
                "entry_id": saved.id, "expected_revision": saved.revision, "rating": "good"
            }),
        ),
    ] {
        error(
            server.request(Method::POST, &path).json(&body),
            InvalidRequest,
        )
        .await;
        error(
            server.post_keyed(&path, "not-a-uuid", &body),
            InvalidRequest,
        )
        .await;
    }
    error(
        server
            .request(Method::POST, ENTRIES)
            .header("Idempotency-Key", key())
            .header(header::CONTENT_TYPE, "application/json")
            .body(r#"{"lemma": }"#),
        InvalidRequest,
    )
    .await;
    let health: VocabdHealth = server.get("/health").await;
    assert_eq!(health.total_entries, 1);
    let detail = server.detail(&saved.id).await;
    assert!(detail.tips.is_empty());
    assert_eq!(detail.revision, saved.revision);
}

#[tokio::test]
async fn missing_entry_tip_and_route_use_not_found_envelope() {
    let (_dir, server) = start();
    let missing = key();
    for path in [entry_path(&missing), "/v1/no-such-route".into()] {
        error(server.request(Method::GET, &path), NotFound).await;
    }
    let saved = server.create(&entry("anchor")).await;
    let path = tip_path(&saved.id, &missing);
    error(
        server.request(Method::PATCH, &path).json(&json!({
            "expected_revision": saved.revision, "content": "replacement"
        })),
        NotFound,
    )
    .await;
    error(
        server.request(
            Method::DELETE,
            &format!("{path}?expected_revision={}", saved.revision),
        ),
        NotFound,
    )
    .await;
}

async fn rejected_entry(body: Value, expected_status: StatusCode, expected_code: ApiErrorCode) {
    let (_dir, server) = start();
    let response = send(server.post_keyed(ENTRIES, &key(), &body)).await;
    let status = response.status();
    let text = response.text().await.unwrap();
    let health: VocabdHealth = server.get("/health").await;
    assert_eq!(
        (status, health.total_entries),
        (expected_status, 0),
        "invalid entry response: {text}"
    );
    let envelope: ApiErrorBody = serde_json::from_str(&text).unwrap();
    assert_eq!(envelope.code, expected_code.as_str());
    assert!(!envelope.error.trim().is_empty());
}

#[tokio::test]
async fn unknown_entry_field_is_unprocessable() {
    let mut body = entry("anchor");
    body["unexpected"] = json!(true);
    rejected_entry(body, StatusCode::UNPROCESSABLE_ENTITY, UnprocessableEntity).await;
}

#[tokio::test]
async fn unknown_nested_sense_field_is_unprocessable() {
    let mut body = entry("anchor");
    body["sense"]["unexpected"] = json!(true);
    rejected_entry(body, StatusCode::UNPROCESSABLE_ENTITY, UnprocessableEntity).await;
}

#[tokio::test]
async fn invalid_entry_enum_returns_invalid_request() {
    let mut body = entry("anchor");
    body["kind"] = json!("unknown_kind");
    rejected_entry(body, StatusCode::BAD_REQUEST, InvalidRequest).await;
}

#[tokio::test]
async fn invalid_bcp47_returns_invalid_request() {
    let mut body = entry("anchor");
    body["source_lang"] = json!("en_US");
    rejected_entry(body, StatusCode::BAD_REQUEST, InvalidRequest).await;
}

#[tokio::test]
async fn new_entry_requires_a_sense_even_with_tips() {
    let (dir, server) = start();
    let mut body = entry("anchor");
    body["sense"] = Value::Null;
    body["extra_senses"] = json!([]);
    for tips in [json!([]), json!([note("a provisional note")])] {
        body["tips"] = tips;
        let message = error(server.post_keyed(ENTRIES, &key(), &body), InvalidRequest).await;
        assert_eq!(message, "New entry must include at least one sense");
    }

    let conn = Connection::open(dir.path().join("db")).unwrap();
    for table in [
        "entries",
        "senses",
        "tips",
        "review_states",
        "entry_aliases",
        "entries_fts",
        "idempotency_keys",
    ] {
        let count: u32 = conn
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 0, "{table}");
    }
}

async fn matches(server: &Server, lang: &str, text: &str, limit: usize) -> MatchResponse {
    success(server.request(Method::POST, "/v1/match").json(&json!({
        "source_lang": lang, "text": text, "limit": limit
    })))
    .await
}

#[tokio::test]
async fn match_auto_and_und_find_lemmas_and_inflected_forms_without_writes() {
    let (_dir, server) = start();
    let mut body = entry("go");
    body["source_lang"] = json!("und");
    body["forms"] = json!(["went", "gone"]);
    let go = server.create(&body).await;
    let mut body = entry("mouse");
    body["forms"] = json!(["mice"]);
    let mouse = server.create(&body).await;
    let before = server.detail(&go.id).await;

    for text in ["They GO with mice.", "They WENT with a mouse."] {
        let auto = matches(&server, "auto", text, 10).await;
        assert_eq!(
            auto.matches
                .iter()
                .map(|hit| hit.entry_id.as_str())
                .collect::<Vec<_>>(),
            [&go.id, &mouse.id],
            "{text}"
        );
        let und = matches(&server, "und", text, 10).await;
        assert_eq!(und.matches, auto.matches[..1], "{text}");
        assert_eq!(und.matches[0].lemma, "go");
        assert_eq!(und.matches[0].glosses, ["meaning"]);
    }
    assert_eq!(server.detail(&go.id).await, before);
}

#[tokio::test]
async fn match_cjk_respects_run_boundaries_and_prioritizes_phrases_before_truncating() {
    let (_dir, server) = start();
    for lemma in ["北京", "大学", "北京大学", "京大", "北京 大学"] {
        let mut body = entry(lemma);
        body["source_lang"] = json!("zh");
        server.create(&body).await;
    }

    for (text, limit, expected) in [
        ("我在北京大学学习", 20, vec![]),
        ("你好，北京大学。再见", 20, vec!["北京大学"]),
        ("我在 北京 大学 学习", 20, vec!["北京", "北京 大学", "大学"]),
        ("我在 北京 大学 学习", 2, vec!["北京", "北京 大学"]),
        ("我在 北京 大学 学习", 1, vec!["北京 大学"]),
    ] {
        let result = matches(&server, "auto", text, limit).await;
        let lemmas: Vec<_> = result
            .matches
            .iter()
            .map(|hit| hit.lemma.as_str())
            .collect();
        assert_eq!(lemmas, expected, "{text}, limit={limit}");
    }
}

#[tokio::test]
async fn additive_merges_keep_mastered_and_suspended_status_and_reject_target_conflicts() {
    let (_dir, server) = start();
    for (lemma, status) in [("orbit", "mastered"), ("eclipse", "suspended")] {
        let mut original = entry(lemma);
        original["status"] = json!(status);
        let saved = server.create(&original).await;
        let before = server.detail(&saved.id).await;

        let mut additional = entry(&lemma.to_uppercase());
        additional["sense"]["gloss"] = json!("a second meaning");
        additional["tips"] = json!([note("new note")]);
        let merged = server.create(&additional).await;
        assert!(merged.merged);
        assert_eq!(merged.id, saved.id);
        assert_eq!(merged.status.as_str(), status);
        assert_eq!(merged.revision, saved.revision + 1);

        let after = server.detail(&saved.id).await;
        assert_eq!(after.status, merged.status);
        assert_eq!(after.senses.len(), 2);
        assert!(after.senses.contains(&before.senses[0]));
        assert!(after.senses.iter().any(|s| s.gloss == "a second meaning"));
        assert_eq!(after.tips.len(), 1);
        assert_eq!(after.tips[0].content, "new note");
        assert_eq!(after.lookup_count, before.lookup_count + 1);

        additional["target_lang"] = json!("de");
        error(server.post_keyed(ENTRIES, &key(), &additional), Conflict).await;
        assert_eq!(server.detail(&saved.id).await, after);
    }
    let health: VocabdHealth = server.get("/health").await;
    assert_eq!(
        (
            health.mastered_entries,
            health.suspended_entries,
            health.due_count
        ),
        (1, 1, 0)
    );
    assert!(server.get::<DueReviewsResponse>(DUE).await.items.is_empty());
}

#[tokio::test]
async fn attach_to_sense_reuses_only_a_sense_belonging_to_the_existing_entry() {
    let (_dir, server) = start();
    let mut original = entry("orbit");
    original["forms"] = json!(["orbits"]);
    let saved = server.create(&original).await;
    let before = server.detail(&saved.id).await;
    let sense_id = &before.senses[0].id;

    let mut attachment = entry("ORBIT");
    attachment.as_object_mut().unwrap().remove("sense");
    attachment["attach_to_sense_id"] = json!(format!("  {sense_id}  "));
    let merged = server.create(&attachment).await;
    let after = server.detail(&saved.id).await;
    assert!(merged.merged);
    assert_eq!(merged.id, saved.id);
    assert_eq!(merged.revision, before.revision + 1);
    assert_eq!(after.revision, merged.revision);
    assert_eq!(after.lookup_count, before.lookup_count + 1);
    assert_eq!(after.senses, before.senses);

    attachment["sense"] = json!({
        "pos": "verb", "gloss": "tourner autour", "definition": "To circle."
    });
    attachment["phonetic"] = json!(" /ɔːrbɪt/ ");
    attachment["forms"] = json!(["orbits", "orbited"]);
    attachment["tips"] = json!([note("new note")]);
    server.create(&attachment).await;
    let after = server.detail(&saved.id).await;
    assert_eq!(after.senses, before.senses);
    assert_eq!(after.forms, ["orbits", "orbited"]);
    assert_eq!(after.phonetic.as_deref(), Some("/ɔːrbɪt/"));
    assert_eq!(after.tips.len(), 1);
    assert_eq!(after.tips[0].content, "new note");

    let other = server.create(&entry("eclipse")).await;
    let other_detail = server.detail(&other.id).await;
    attachment.as_object_mut().unwrap().remove("sense");
    attachment.as_object_mut().unwrap().remove("tips");
    for invalid_id in [" ", "unknown-sense", &other_detail.senses[0].id] {
        attachment["attach_to_sense_id"] = json!(invalid_id);
        error(
            server.post_keyed(ENTRIES, &key(), &attachment),
            InvalidRequest,
        )
        .await;
    }

    attachment["attach_to_sense_id"] = json!(sense_id);
    attachment["target_lang"] = json!("de");
    error(server.post_keyed(ENTRIES, &key(), &attachment), Conflict).await;
    attachment["target_lang"] = json!("fr");
    attachment["lemma"] = json!("missing");
    error(
        server.post_keyed(ENTRIES, &key(), &attachment),
        InvalidRequest,
    )
    .await;

    assert_eq!(server.detail(&saved.id).await, after);
    assert_eq!(server.detail(&other.id).await, other_detail);
    assert_eq!(server.get::<VocabdHealth>("/health").await.total_entries, 2);
}

#[tokio::test]
async fn reworded_sense_reuses_an_existing_sense_with_an_overlapping_gloss_clause() {
    let (_dir, server) = start();
    let mut body = entry("ephemeral");
    body["target_lang"] = json!("zh-CN");
    body["sense"] = json!({
        "pos": "adj.", "gloss": "短暂的", "definition": "Lasting for a very short time."
    });
    let saved = server.create(&body).await;
    let before = server.detail(&saved.id).await;

    body["sense"] = json!({
        "pos": " ADJ. ", "gloss": "短暂的; 转瞬即逝的", "definition": "Passing quickly."
    });
    let merged = server.create(&body).await;
    let after = server.detail(&saved.id).await;
    assert!(merged.merged);
    assert_eq!(merged.revision, saved.revision + 1);
    assert_eq!(after.senses, before.senses);

    body["sense"]["gloss"] = json!("短命的");
    server.create(&body).await;
    let after = server.detail(&saved.id).await;
    assert_eq!(after.senses.len(), 2);
    assert!(after.senses.contains(&before.senses[0]));
    assert!(after.senses.iter().any(|s| s.gloss == "短命的"));

    // Multi-clause gloss sharing only 1 non-subset clause ("note") must NOT merge distinct senses!
    let mut note_entry = entry("note");
    note_entry["sense"] = json!({
        "pos": "noun", "gloss": "note / short written message", "definition": "A brief written record."
    });
    let saved_note = server.create(&note_entry).await;
    note_entry["sense"] = json!({
        "pos": "noun", "gloss": "note / musical pitch", "definition": "A single tone of definite pitch."
    });
    server.create(&note_entry).await;
    let note_detail = server.detail(&saved_note.id).await;
    assert_eq!(note_detail.senses.len(), 2);
}

#[tokio::test]
async fn new_entry_with_senses_and_tips_is_immediately_due() {
    let (_dir, server) = start();
    let mut body = entry("anchor");
    body["extra_senses"] = json!([
        {"pos": "verb", "gloss": "secure", "definition": "To hold in place."}
    ]);
    body["tips"] = json!([note("remember the anchor")]);
    let saved = server.create(&body).await;
    assert!(!saved.merged);
    assert_eq!(saved.revision, 1);
    let detail = server.detail(&saved.id).await;
    assert_eq!(detail.revision, saved.revision);
    assert_eq!(detail.senses.len(), 2);
    assert!(detail.senses.iter().any(|sense| sense.gloss == "meaning"));
    assert!(detail.senses.iter().any(|sense| sense.gloss == "secure"));
    assert_eq!(detail.tips.len(), 1);
    assert_eq!(detail.tips[0].content, "remember the anchor");
    assert_eq!(detail.tips[0].sense_id, None);
    let due: DueReviewsResponse = server.get(DUE).await;
    assert_eq!(due.total_due, 1);
    assert_eq!(due.items.len(), 1);
    assert_eq!(due.items[0].entry, detail);
    assert_eq!(detail.review.state, ReviewPhase::New);
    assert!(detail.review.due_at.is_some_and(|at| at <= due.as_of));
    assert_eq!(server.get::<VocabdHealth>("/health").await.due_count, 1);

    body["sense"] = Value::Null;
    body["extra_senses"] = json!([]);
    body["tips"] = json!([note("another note")]);
    let merged = server.create(&body).await;
    assert!(merged.merged);
    assert_eq!(merged.id, saved.id);
    let updated = server.detail(&saved.id).await;
    assert_eq!(updated.senses, detail.senses);
    assert_eq!(updated.review, detail.review);
    assert_eq!(updated.tips.len(), 2);
    assert!(updated.tips.iter().any(|tip| tip.content == "another note"));
}

#[tokio::test]
async fn idempotency_replays_original_responses_after_revision_changes_and_reopen() {
    let dir = test_dir();
    let db = dir.path().join("db");
    let socket = dir.path().join("http.sock");
    let mut server = Server::start(&db, &socket);
    let (entry_key, tip_key, review_key) = (key(), key(), key());
    let entry_body = entry("replay");
    let tip_body = note("store exactly once");
    let saved: SavedEntryResponse =
        success(server.post_keyed(ENTRIES, &entry_key, &entry_body)).await;
    let tips = format!("{ENTRIES}/{}/tips", saved.id);
    let tip: SavedTipResponse = success(server.post_keyed(&tips, &tip_key, &tip_body)).await;
    let review_body = SubmitReviewRequest {
        entry_id: saved.id.clone(),
        expected_revision: tip.entry_revision,
        rating: ReviewRating::Good,
        as_of: Some(server.get::<DueReviewsResponse>(DUE).await.as_of),
    };
    let review: SubmitReviewResponse =
        success(server.post_keyed(REVIEWS, &review_key, &review_body)).await;
    let patched = server
        .patch(
            &entry_path(&saved.id),
            json!({
                "expected_revision": review.entry_revision, "tags": ["updated"]
            }),
        )
        .await;
    assert!(patched.revision > review.entry_revision);
    assert!(review.entry_revision > tip.entry_revision);
    assert!(tip.entry_revision > saved.revision);

    for reopen in [false, true] {
        if reopen {
            server.shutdown().await;
            fs::remove_file(&socket).unwrap();
            server = Server::start(&db, &socket);
        }

        let replay: SavedEntryResponse =
            success(server.post_keyed(ENTRIES, &entry_key, &entry_body)).await;
        assert_eq!(replay, saved, "reopen={reopen}");
        let replay: SavedTipResponse = success(server.post_keyed(&tips, &tip_key, &tip_body)).await;
        assert_eq!(replay, tip, "reopen={reopen}");
        let replay: SubmitReviewResponse =
            success(server.post_keyed(REVIEWS, &review_key, &review_body)).await;
        assert_eq!(replay, review, "reopen={reopen}");

        error(
            server.post_keyed(ENTRIES, &entry_key, &entry("different")),
            Conflict,
        )
        .await;
        error(
            server.post_keyed(&tips, &tip_key, &note("different")),
            Conflict,
        )
        .await;
        let mut different_review = review_body.clone();
        different_review.rating = ReviewRating::Easy;
        error(
            server.post_keyed(REVIEWS, &review_key, &different_review),
            Conflict,
        )
        .await;

        let snapshot: ExportSnapshot = server.get(JSON_EXPORT).await;
        assert_eq!(snapshot.entries.len(), 1);
        let record = &snapshot.entries[0];
        assert_eq!(record.entry, patched);
        assert_eq!(record.entry.senses.len(), 1);
        assert_eq!(record.entry.tips.len(), 1);
        assert_eq!(record.entry.tips[0].id, tip.id);
        assert_eq!(record.review_logs.len(), 1);
        assert_eq!(record.review_logs[0].id, review.review_log_id);
    }
}

#[tokio::test]
async fn patch_omission_and_null_differ_and_stale_revisions_leave_entry_unchanged() {
    let (_dir, server) = start();
    let mut body = entry("anchor");
    body["phonetic"] = json!("æŋkər");
    body["sense"]["usage_note"] = json!("nautical");
    let saved = server.create(&body).await;
    let entry_url = entry_path(&saved.id);
    let detail = server.detail(&saved.id).await;
    let sense_id = &detail.senses[0].id;

    let updated = server
        .patch(
            &entry_url,
            json!({
                "expected_revision": detail.revision,
                "senses": [{"op": "update", "sense_id": sense_id, "gloss": "mooring device"}]
            }),
        )
        .await;
    assert_eq!(updated.phonetic.as_deref(), Some("æŋkər"));
    assert_eq!(updated.senses[0].usage_note.as_deref(), Some("nautical"));
    assert_eq!(updated.senses[0].gloss, "mooring device");

    let clear = |revision| {
        json!({
            "expected_revision": revision, "phonetic": null,
            "senses": [{"op": "update", "sense_id": sense_id, "usage_note": null}]
        })
    };
    error(
        server
            .request(Method::PATCH, &entry_url)
            .json(&clear(detail.revision)),
        Conflict,
    )
    .await;
    assert_eq!(server.detail(&saved.id).await, updated);
    let cleared = server.patch(&entry_url, clear(updated.revision)).await;
    assert_eq!(cleared.phonetic, None);
    assert_eq!(cleared.senses[0].usage_note, None);
    assert_eq!(cleared.senses[0].gloss, "mooring device");
    assert_eq!(cleared.revision, updated.revision + 1);

    let mut tip = note("original");
    tip["title"] = json!("Remember");
    tip["sense_id"] = json!(sense_id);
    let attached: SavedTipResponse =
        success(server.post_keyed(&format!("{entry_url}/tips"), &key(), &tip)).await;
    let path = tip_path(&saved.id, &attached.id);
    let updated = server
        .patch(
            &path,
            json!({
                "expected_revision": attached.entry_revision, "content": "edited"
            }),
        )
        .await;
    assert_eq!(updated.tips[0].title.as_deref(), Some("Remember"));
    assert_eq!(updated.tips[0].sense_id.as_deref(), Some(sense_id.as_str()));
    assert_eq!(updated.tips[0].content, "edited");

    let clear = |revision| {
        json!({
            "expected_revision": revision, "title": null, "sense_id": null
        })
    };
    error(
        server
            .request(Method::PATCH, &path)
            .json(&clear(attached.entry_revision)),
        Conflict,
    )
    .await;
    assert_eq!(server.detail(&saved.id).await, updated);
    let cleared = server.patch(&path, clear(updated.revision)).await;
    assert_eq!(cleared.tips[0].title, None);
    assert_eq!(cleared.tips[0].sense_id, None);
    assert_eq!(cleared.tips[0].content, "edited");
    assert_eq!(cleared.revision, updated.revision + 1);

    let delete = |revision| {
        server.request(
            Method::DELETE,
            &format!("{path}?expected_revision={revision}"),
        )
    };
    error(delete(updated.revision), Conflict).await;
    assert_eq!(server.detail(&saved.id).await, cleared);
    let deleted: EntryDetail = success(delete(cleared.revision)).await;
    assert_eq!(deleted.revision, cleared.revision + 1);
    assert!(deleted.tips.is_empty());
    assert_eq!(server.detail(&saved.id).await, deleted);
}

#[tokio::test]
async fn deleting_a_sense_detaches_its_tip_and_deleting_the_last_rolls_back() {
    let (_dir, server) = start();
    let mut body = entry("anchor");
    body["extra_senses"] = json!([
        {"pos": "verb", "gloss": "secure", "definition": "To hold in place."}
    ]);
    let saved = server.create(&body).await;
    let path = entry_path(&saved.id);
    let detail = server.detail(&saved.id).await;
    let [first, last] = detail.senses.as_slice() else {
        panic!("expected two senses");
    };
    for sense in [first, last] {
        let mut tip = note("preserve this tip");
        tip["sense_id"] = json!(sense.id);
        success::<SavedTipResponse>(server.post_keyed(&format!("{path}/tips"), &key(), &tip)).await;
    }
    let before = server.detail(&saved.id).await;

    let after = server
        .patch(
            &path,
            json!({
                "expected_revision": before.revision,
                "senses": [{"op": "delete", "sense_id": first.id}]
            }),
        )
        .await;
    assert_eq!(after.senses.as_slice(), std::slice::from_ref(last));
    let mut tips = before.tips;
    tips.iter_mut()
        .find(|tip| tip.sense_id.as_deref() == Some(first.id.as_str()))
        .unwrap()
        .sense_id = None;
    assert_eq!(after.tips, tips);
    assert_eq!(after.review, before.review);
    assert_eq!(after.revision, before.revision + 1);
    let due: DueReviewsResponse = server.get(DUE).await;
    assert_eq!(due.total_due, 1);
    assert_eq!(due.items[0].entry, after);

    let message = error(
        server.request(Method::PATCH, &path).json(&json!({
            "expected_revision": after.revision,
            "senses": [{"op": "delete", "sense_id": last.id}]
        })),
        InvalidRequest,
    )
    .await;
    assert_eq!(
        message,
        "Cannot delete the last sense of an entry; delete the entry instead"
    );
    assert_eq!(server.detail(&saved.id).await, after);
    assert_eq!(server.get::<VocabdHealth>("/health").await.due_count, 1);
    let due: DueReviewsResponse = server.get(DUE).await;
    assert_eq!(due.total_due, 1);
    assert_eq!(due.items[0].entry, after);
}

#[tokio::test]
async fn search_uses_fts_tokens_and_short_literal_substrings() {
    let (_dir, server) = start();
    let mut body = entry("café");
    body["sense"]["gloss"] = json!("harbor");
    body["sense"]["definition"] = json!("A quizzical definition.");
    body["tips"] = json!([{
        "kind": "note", "title": "Mnemonic", "content": "Remember the zephyr. 100% certain.",
        "source": "manual"
    }]);
    let saved = server.create(&body).await;
    server.create(&entry("ordinary")).await;
    for q in [
        "cafe",
        "harbor",
        "quizzical",
        "mnemonic",
        "zephyr",
        "z",
        "zz",
        "%25",
        "%C3%A9",
    ] {
        let result: EntryListResponse = server.get(&format!("{ENTRIES}?q={q}")).await;
        assert_eq!(result.total_count, 1, "q={q}");
        assert_eq!(result.items.len(), 1, "q={q}");
        assert_eq!(result.items[0].id, saved.id, "q={q}");
    }
    // The same inside-token fragment that matches via LIKE stops matching at three characters.
    let result: EntryListResponse = server.get(&format!("{ENTRIES}?q=izz")).await;
    assert_eq!(result.total_count, 0);
    assert!(result.items.is_empty());
}

#[tokio::test]
async fn search_matches_incremental_prefixes_and_literal_punctuation() {
    let (_dir, server) = start();
    let ephemeral = server.create(&entry("ephemeral")).await;
    let ecole = server.create(&entry("École")).await;
    let turn_down = server.create(&entry("turn down")).await;
    let cpp = server.create(&entry("C++/CLI")).await;

    let search = |query: &str| {
        let mut url = reqwest::Url::parse(&format!("http://localhost{ENTRIES}")).unwrap();
        url.query_pairs_mut().append_pair("q", query);
        server.client.get(url)
    };
    for (query, id) in [
        ("e", &ephemeral.id),
        ("ep", &ephemeral.id),
        ("eph", &ephemeral.id),
        ("ephem", &ephemeral.id),
        ("ephemeral", &ephemeral.id),
        ("ecol", &ecole.id),
        ("écol", &ecole.id),
        ("e", &ecole.id),
        ("turn do", &turn_down.id),
        ("C++/", &cpp.id),
    ] {
        let result: EntryListResponse = success(search(query)).await;
        assert!(result.items.iter().any(|item| &item.id == id), "q={query}");
    }
    let result: EntryListResponse = success(search(r#"ephem" OR *"#)).await;
    assert!(result.items.is_empty());
}

#[tokio::test]
async fn concurrent_searches_wait_for_reader_slots() {
    use konyac_vocabd::db::repo::{ListEntriesQuery, list_entries};

    let dir = test_dir();
    let db = DbPool::open(&dir.path().join("db")).unwrap();
    let mut searches = tokio::task::JoinSet::new();
    for _ in 0..32 {
        let db = db.clone();
        searches.spawn(async move {
            db.read(Duration::from_secs(3), |conn| {
                list_entries(
                    conn,
                    &ListEntriesQuery {
                        q: Some("eph".into()),
                        ..ListEntriesQuery::default()
                    },
                )
            })
            .await
        });
    }
    while let Some(result) = searches.join_next().await {
        assert!(result.unwrap().unwrap().items.is_empty());
    }
}

#[tokio::test]
async fn forms_exclude_the_lemma_on_create_merge_patch_and_legacy_reads() {
    let (dir, server) = start();
    let forms = json!(["ephemeral", "Ephemeral", "ephemerally"]);
    let mut body = entry("ephemeral");
    body["forms"] = forms.clone();
    let saved = server.create(&body).await;
    let db = rusqlite::Connection::open(dir.path().join("db")).unwrap();
    let stored = || -> Vec<String> {
        let raw: String = db
            .query_row(
                "SELECT forms_json FROM entries WHERE id = ?1",
                [&saved.id],
                |row| row.get(0),
            )
            .unwrap();
        serde_json::from_str(&raw).unwrap()
    };
    assert_eq!(stored(), ["ephemerally"]);
    assert_eq!(server.detail(&saved.id).await.forms, ["ephemerally"]);

    let restore_legacy_forms = || {
        db.execute(
            "UPDATE entries SET forms_json = ?1 WHERE id = ?2",
            rusqlite::params![forms.to_string(), saved.id],
        )
        .unwrap();
    };
    restore_legacy_forms();
    assert_eq!(server.detail(&saved.id).await.forms, ["ephemerally"]);
    let exported: ExportSnapshot = server.get(JSON_EXPORT).await;
    assert_eq!(exported.entries[0].entry.forms, ["ephemerally"]);
    let due: DueReviewsResponse = server.get(DUE).await;
    assert_eq!(due.items[0].entry.forms, ["ephemerally"]);

    let merged = server.create(&body).await;
    assert_eq!(merged.id, saved.id);
    assert_eq!(stored(), ["ephemerally"]);
    restore_legacy_forms();
    let patched = server
        .patch(
            &entry_path(&saved.id),
            json!({
                "expected_revision": merged.revision, "forms": forms
            }),
        )
        .await;
    assert_eq!(patched.forms, ["ephemerally"]);
    assert_eq!(stored(), ["ephemerally"]);
    assert_eq!(server.detail(&saved.id).await.forms, ["ephemerally"]);
    assert_eq!(
        matches(&server, "en", "ephemeral", 10).await.matches.len(),
        1
    );
}

#[tokio::test]
async fn pagination_cursor_is_bound_to_its_original_filters() {
    let (_dir, server) = start();
    let first = server.create(&entry("alpha")).await;
    let second = server.create(&entry("beta")).await;
    let mut mastered = entry("gamma");
    mastered["status"] = json!("mastered");
    server.create(&mastered).await;

    let page: EntryListResponse = server
        .get(&format!("{ENTRIES}?status=learning&limit=1"))
        .await;
    assert_eq!(page.total_count, 2);
    assert_eq!(page.items.len(), 1);
    let cursor = page.next_cursor.expect("second page cursor");
    let request = |status: &str| {
        let mut url = reqwest::Url::parse(&format!("http://localhost{ENTRIES}")).unwrap();
        url.query_pairs_mut()
            .append_pair("status", status)
            .append_pair("limit", "1")
            .append_pair("cursor", &cursor);
        server.client.get(url)
    };
    let next: EntryListResponse = success(request("learning")).await;
    assert_eq!(next.total_count, 2);
    assert!(next.next_cursor.is_none());
    assert_eq!(next.items.len(), 1);
    let mut paged_ids = [&page.items[0].id, &next.items[0].id];
    paged_ids.sort();
    let mut expected_ids = [&first.id, &second.id];
    expected_ids.sort();
    assert_eq!(paged_ids, expected_ids);
    error(request("mastered"), InvalidRequest).await;
}

#[tokio::test]
async fn all_rating_previews_match_submission_and_exported_review_logs() {
    let (_dir, server) = start();
    let mut entries = Vec::new();
    for rating in [
        ReviewRating::Again,
        ReviewRating::Hard,
        ReviewRating::Good,
        ReviewRating::Easy,
    ] {
        entries.push((rating, server.create(&entry(rating.as_str())).await));
    }
    let due: DueReviewsResponse = server.get(DUE).await;
    assert_eq!(due.total_due, 4);
    assert_eq!(due.items.len(), 4);
    let mut submitted = Vec::new();
    for (rating, saved) in entries {
        let card = due
            .items
            .iter()
            .find(|card| card.entry.id == saved.id)
            .unwrap();
        let preview = match rating {
            ReviewRating::Again => &card.previews.again,
            ReviewRating::Hard => &card.previews.hard,
            ReviewRating::Good => &card.previews.good,
            ReviewRating::Easy => &card.previews.easy,
        };
        assert_eq!(preview.rating, rating);
        let req = SubmitReviewRequest {
            entry_id: saved.id.clone(),
            expected_revision: card.entry.revision,
            rating,
            as_of: Some(due.as_of),
        };
        let review_key = key();
        let review: SubmitReviewResponse =
            success(server.post_keyed(REVIEWS, &review_key, &req)).await;
        assert_eq!(review.entry_id, saved.id);
        assert_eq!(review.entry_revision, card.entry.revision + 1);
        assert!(Uuid::parse_str(&review.review_log_id).is_ok());
        assert_eq!(review.review.state, preview.next_state, "{rating}");
        assert_eq!(review.review.due_at, Some(preview.next_due_at), "{rating}");
        assert_eq!(review.interval_days, preview.interval_days, "{rating}");
        assert_eq!(review.review.last_reviewed_at, Some(due.as_of));
        submitted.push((rating, review_key, review, &card.entry.review));
    }
    assert_eq!(server.get::<DueReviewsResponse>(DUE).await.total_due, 0);

    let snapshot: ExportSnapshot = server.get(JSON_EXPORT).await;
    assert_eq!(snapshot.export_version, 1);
    assert_eq!(
        snapshot.scheduler_policy_version,
        due.scheduler_policy_version
    );
    assert_eq!(snapshot.entries.len(), 4);
    for (rating, review_key, review, previous) in submitted {
        let record = snapshot
            .entries
            .iter()
            .find(|r| r.entry.id == review.entry_id)
            .unwrap();
        assert_eq!(record.entry.revision, review.entry_revision);
        assert_eq!(record.entry.review, review.review);
        assert_eq!(record.review_logs.len(), 1);
        let log = &record.review_logs[0];
        assert_eq!(log.id, review.review_log_id);
        assert_eq!(log.entry_id, review.entry_id);
        assert_eq!(log.rating, rating);
        assert_eq!(log.idempotency_key, review_key);
        assert_eq!(log.reviewed_at, due.as_of);
        assert_eq!(log.scheduler_policy_version, due.scheduler_policy_version);
        assert_eq!(
            &serde_json::from_str::<vocab_core::ReviewState>(&log.prev_state_json).unwrap(),
            previous
        );
        assert_eq!(
            serde_json::from_str::<vocab_core::ReviewState>(&log.next_state_json).unwrap(),
            review.review
        );
    }
}

#[tokio::test]
async fn anki_tsv_has_anki_directives_and_seven_escaped_columns() {
    let (_dir, server) = start();
    let mut body = entry("<lemma & \"quote\">");
    body["sense"]["gloss"] = json!("<sense> & 'gloss'");
    body["tips"] = json!([note("before\t<tip>\r\nafter")]);
    let saved = server.create(&body).await;
    let response = send(server.request(Method::GET, TSV_EXPORT)).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "text/tab-separated-values; charset=utf-8"
    );
    let bytes = response.bytes().await.unwrap();
    assert!(!bytes.starts_with(b"\xef\xbb\xbf"));
    let text = std::str::from_utf8(&bytes).unwrap();
    let (headers, rows): (Vec<_>, Vec<_>) = text.lines().partition(|line| line.starts_with('#'));
    assert_eq!(
        headers,
        vec![
            "#separator:tab",
            "#html:true",
            "#columns:id\tlemma\tphonetic\tsenses\texamples\ttips\ttags"
        ]
    );
    assert_eq!(rows.len(), 1, "{text:?}");
    let columns: Vec<_> = rows[0].split('\t').collect();
    assert_eq!(columns[0], saved.id);
    assert!(rows[0].contains("&lt;lemma &amp; &quot;quote&quot;&gt;"));
    assert!(rows[0].contains("&lt;sense&gt; &amp; &#39;gloss&#39;"));
    assert!(rows[0].contains("before &lt;tip&gt;<br>after"));
    assert_eq!(columns.len(), 7, "{text:?}");
}

#[tokio::test]
async fn export_rejects_invalid_format() {
    let (_dir, server) = start();
    error(
        server.request(Method::GET, "/v1/export?format=csv"),
        InvalidRequest,
    )
    .await;
}

#[tokio::test]
async fn entry_delete_requires_current_revision_and_removes_entry_from_all_views() {
    let (_dir, server) = start();
    let mut body = entry("obliterate");
    body["tips"] = json!([note("child tip")]);
    let saved = server.create(&body).await;
    let path = entry_path(&saved.id);
    let updated = server
        .patch(
            &path,
            json!({"expected_revision": saved.revision, "tags": ["updated"]}),
        )
        .await;

    let delete = |revision| {
        server.request(
            Method::DELETE,
            &format!("{path}?expected_revision={revision}"),
        )
    };
    error(delete(saved.revision), Conflict).await;
    assert_eq!(server.detail(&saved.id).await, updated);
    assert!(
        body_with_status(delete(updated.revision), StatusCode::NO_CONTENT)
            .await
            .is_empty()
    );
    error(server.request(Method::GET, &path), NotFound).await;
    assert!(
        server
            .get::<ExportSnapshot>(JSON_EXPORT)
            .await
            .entries
            .is_empty()
    );
    assert!(
        server
            .get::<EntryListResponse>(&format!("{ENTRIES}?q=obliterate"))
            .await
            .items
            .is_empty()
    );
    assert!(
        matches(&server, "auto", "obliterate", 10)
            .await
            .matches
            .is_empty()
    );
    let health: VocabdHealth = server.get("/health").await;
    assert_eq!((health.total_entries, health.due_count), (0, 0));
}

#[tokio::test]
async fn cjk_three_char_substring_and_api_contract_edge_cases_hold() {
    let (dir, server) = start();

    // 1. Embedded 3-char CJK substring AND accented Unicode case-insensitive search both match!
    let mut cjk = entry("École");
    cjk["sense"]["gloss"] = json!("这是短暂的变化");
    let saved = server.create(&cjk).await;
    let found: EntryListResponse = server.get(&format!("{ENTRIES}?q={}", "短暂的")).await;
    assert_eq!(found.items.len(), 1);
    assert_eq!(found.items[0].id, saved.id);
    let found_accent: EntryListResponse = server.get(&format!("{ENTRIES}?q={}", "école")).await;
    assert_eq!(found_accent.items.len(), 1);
    assert_eq!(found_accent.items[0].id, saved.id);

    // 2. Missing required JSON field -> 400 invalid_request; invalid query param -> 400 JSON; method not allowed -> 400 JSON.
    let mut missing_field = entry("anchor");
    missing_field.as_object_mut().unwrap().remove("lemma");
    error(
        server.post_keyed(ENTRIES, &key(), &missing_field),
        InvalidRequest,
    )
    .await;
    error(
        server.request(Method::GET, "/v1/entries?limit=bad"),
        InvalidRequest,
    )
    .await;
    error(server.request(Method::DELETE, "/health"), InvalidRequest).await;

    // 3. Future or pre-creation backdated as_of in POST /v1/reviews is rejected cleanly with 400 invalid_request.
    let due: DueReviewsResponse = server.get(DUE).await;
    let card = &due.items[0];
    error(
        server.post_keyed(
            REVIEWS,
            &key(),
            &SubmitReviewRequest {
                entry_id: card.entry.id.clone(),
                expected_revision: card.entry.revision,
                rating: ReviewRating::Good,
                as_of: Some(due.as_of + 10_000_000),
            },
        ),
        InvalidRequest,
    )
    .await;
    error(
        server.post_keyed(
            REVIEWS,
            &key(),
            &SubmitReviewRequest {
                entry_id: card.entry.id.clone(),
                expected_revision: card.entry.revision,
                rating: ReviewRating::Good,
                as_of: Some(card.entry.created_at - 1),
            },
        ),
        InvalidRequest,
    )
    .await;

    // 4. Hard-linked SQLite database file is refused by DataDirLock.
    let db_path = dir.path().join("db");
    let alias_db = dir.path().join("db-hardlink");
    fs::hard_link(&db_path, &alias_db).unwrap();
    let link_err = DataDirLock::acquire_and_prepare(&alias_db)
        .err()
        .expect("hard-linked db should be rejected");
    assert_eq!(link_err.kind(), ErrorKind::PermissionDenied);
}

#[tokio::test]
async fn language_pairs_scope_entry_pages_and_due_batches() {
    let (dir, server) = start();
    let oldest = server.create(&entry("outside target")).await;
    let mut other_source = entry("outside source");
    other_source["source_lang"] = json!("ja");
    other_source["target_lang"] = json!("zh-cn");
    server.create(&other_source).await;
    let mut matching = entry("scoped word");
    matching["target_lang"] = json!("zh-cn");
    let first = server.create(&matching).await;
    matching["lemma"] = json!("another scoped word");
    server.create(&matching).await;
    matching["lemma"] = json!("mastered word");
    matching["status"] = json!("mastered");
    server.create(&matching).await;

    // Set distinct group timestamps and equal timestamps for the two other pairs.
    {
        let db = rusqlite::Connection::open(dir.path().join("db")).unwrap();
        db.execute_batch(
            "UPDATE entries SET updated_at = CASE WHEN source_lang = 'en'
               AND target_lang = 'zh-cn' THEN 200 ELSE 100 END;
             UPDATE review_states SET due_at = (
               SELECT CASE lemma WHEN 'outside target' THEN 1 WHEN 'outside source' THEN 2
                 WHEN 'scoped word' THEN 3 ELSE 4 END
               FROM entries WHERE id = review_states.entry_id
             ) WHERE due_at IS NOT NULL;",
        )
        .unwrap();
    }
    let health: VocabdHealth = server.get("/health").await;
    let pairs: Vec<_> = health
        .language_pairs
        .iter()
        .map(|pair| {
            (
                pair.source_lang.as_str(),
                pair.target_lang.as_str(),
                pair.total_entries,
                pair.due_count,
                pair.last_updated_at,
            )
        })
        .collect();
    assert_eq!(
        pairs,
        [
            ("en", "zh-cn", 3, 2, 200),
            ("en", "fr", 1, 1, 100),
            ("ja", "zh-cn", 1, 1, 100)
        ]
    );

    let list: EntryListResponse = server
        .get(&format!(
            "{ENTRIES}?source_lang=EN&target_lang=zh-CN&limit=1"
        ))
        .await;
    assert_eq!(list.total_count, 3);
    assert_eq!(list.items[0].target_lang, "zh-cn");
    let mut url = reqwest::Url::parse(&format!("http://localhost{ENTRIES}")).unwrap();
    url.query_pairs_mut()
        .append_pair("source_lang", "en")
        .append_pair("target_lang", "fr")
        .append_pair("cursor", &list.next_cursor.unwrap());
    error(server.client.get(url), InvalidRequest).await;

    let unfiltered: DueReviewsResponse = server.get(&format!("{DUE}?limit=1")).await;
    assert_eq!(unfiltered.items[0].entry.id, oldest.id);
    let scoped: DueReviewsResponse = server
        .get(&format!("{DUE}?source_lang=EN&target_lang=zh-CN&limit=1"))
        .await;
    assert_eq!(scoped.total_due, 2);
    assert_eq!(scoped.items.len(), 1);
    assert_eq!(scoped.items[0].entry.id, first.id);
    for path in [
        format!("{ENTRIES}?target_lang=not_valid"),
        format!("{DUE}?source_lang=not_valid"),
        format!("{DUE}?target_lang=not_valid"),
    ] {
        error(server.request(Method::GET, &path), InvalidRequest).await;
    }
}

fn migrated_connection() -> Connection {
    let conn = Connection::open_in_memory().unwrap();
    run_migrations(&conn, now_ms()).unwrap();
    conn
}

fn save_test_entry(
    conn: &mut Connection,
    idempotency_key: &str,
    body: &Value,
) -> Result<SavedEntryResponse, ApiError> {
    let request = serde_json::from_value(body.clone()).unwrap();
    let stored = save_entry(conn, idempotency_key, &request)?;
    Ok(serde_json::from_str(&stored.body).unwrap())
}

fn search_entries(conn: &mut Connection, query: &str) -> EntryListResponse {
    list_entries(
        conn,
        &ListEntriesQuery {
            q: Some(query.into()),
            limit: 20,
            ..Default::default()
        },
    )
    .unwrap()
}

#[test]
fn search_finds_parent_lemma_by_normalized_alias_prefix_and_substring() {
    let mut conn = migrated_connection();
    let mut body = entry("go");
    body["forms"] = json!(["went", "has   gone away", "literal%_marker"]);
    let saved = save_test_entry(&mut conn, &key(), &body).unwrap();
    let mut decoy = entry("walk");
    decoy["forms"] = json!(["literalABmarker"]);
    save_test_entry(&mut conn, &key(), &decoy).unwrap();

    for query in [
        "went",
        "wen",
        "WeNT",
        "HAS   GoNe aW",
        "has gone away",
        "one aw",
        "%_mark",
    ] {
        let result = search_entries(&mut conn, query);
        assert_eq!(result.total_count, 1, "{query}");
        assert_eq!(result.items[0].id, saved.id, "{query}");
        assert_eq!(result.items[0].lemma, "go", "{query}");
    }
}

#[test]
fn multi_sense_create_is_atomic_deduplicates_and_indexes_every_sense() {
    let mut conn = migrated_connection();
    let mut body = entry("Chinese");
    body["sense"] = json!({"pos": "noun", "gloss": "language", "definition": "Sinitic speech"});
    let adjective =
        json!({"pos": "adjective", "gloss": "national", "definition": "Relating to China"});
    let people = json!({"pos": "noun", "gloss": "people", "definition": "Inhabitants of China"});
    body["extra_senses"] = json!([adjective, body["sense"], people, adjective]);

    let mut invalid = body.clone();
    invalid["extra_senses"][3]["definition"] = json!("  ");
    let idempotency_key = key();
    assert_eq!(
        save_test_entry(&mut conn, &idempotency_key, &invalid)
            .unwrap_err()
            .code,
        InvalidRequest
    );
    assert_eq!(search_entries(&mut conn, "").total_count, 0);
    assert_eq!(
        get_due_reviews(&mut conn, 20, None, None)
            .unwrap()
            .total_due,
        0
    );

    let saved = save_test_entry(&mut conn, &idempotency_key, &body).unwrap();
    let detail = get_entry(&mut conn, &saved.id).unwrap();
    assert_eq!(detail.review.state, ReviewPhase::New);
    assert_eq!(detail.lookup_count, 1);
    assert_eq!(
        detail
            .senses
            .iter()
            .map(|s| s.gloss.as_str())
            .collect::<Vec<_>>(),
        ["language", "national", "people"]
    );
    for query in ["Sinitic", "national", "Inhabitants"] {
        let result = search_entries(&mut conn, query);
        assert_eq!(result.total_count, 1, "{query}");
        assert_eq!(result.items[0].id, saved.id, "{query}");
    }

    body["attach_to_sense_id"] = json!(detail.senses[0].id);
    assert_eq!(
        save_test_entry(&mut conn, &key(), &body).unwrap_err().code,
        InvalidRequest
    );
    assert_eq!(get_entry(&mut conn, &saved.id).unwrap(), detail);

    body.as_object_mut().unwrap().remove("attach_to_sense_id");
    body.as_object_mut().unwrap().remove("sense");
    assert!(save_test_entry(&mut conn, &key(), &body).unwrap().merged);
    assert_eq!(
        get_entry(&mut conn, &saved.id).unwrap().senses,
        detail.senses
    );

    body["lemma"] = json!("Mandarin");
    let extra_only = save_test_entry(&mut conn, &key(), &body).unwrap();
    let detail = get_entry(&mut conn, &extra_only.id).unwrap();
    assert_eq!(detail.senses.len(), 3);
    assert_eq!(detail.review.state, ReviewPhase::New);
}
