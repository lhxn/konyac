use crate::db::repo::{
    ExportFormat, ListEntriesQuery, StoredResponse, attach_tip, delete_entry, delete_tip,
    export_snapshot, get_due_reviews, get_entry, get_health, list_entries, match_text, patch_entry,
    patch_tip, save_entry, submit_review,
};
use crate::db::{ApiError, DbPool};
use axum::body::to_bytes;
use axum::extract::{FromRequest, FromRequestParts, Path, Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use std::time::Duration;
use uuid::Uuid;
use vocab_core::model::{
    AttachTipRequest, CreateEntryRequest, EntryKind, EntryStatus, MatchRequest, PatchEntryRequest,
    PatchTipRequest, SubmitReviewRequest,
};
use vocab_core::schemas::authoritative_manifest;

const MAX_REQUEST_BYTES: usize = 2 * 1024 * 1024;
const READ_TIMEOUT: Duration = Duration::from_secs(2);
const MATCH_TIMEOUT: Duration = Duration::from_millis(350);
const WRITE_TIMEOUT: Duration = Duration::from_secs(4);
const EXPORT_TIMEOUT: Duration = Duration::from_secs(10);

fn api_error_response(err: ApiError) -> Response {
    let status = StatusCode::from_u16(err.code.http_status_u16())
        .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    (status, Json(err.into_body())).into_response()
}

fn stored_json_response(stored: StoredResponse) -> Response {
    let status = StatusCode::from_u16(stored.status).unwrap_or(StatusCode::OK);
    (
        status,
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        )],
        stored.body,
    )
        .into_response()
}

/// Custom JSON extractor returning the uniform `{"code","error"}` envelope with exact
/// `422 unprocessable_entity` for type mismatches vs `400 invalid_request` for malformed/missing payloads.
pub struct ApiJson<T>(pub T);

impl<S, T> FromRequest<S> for ApiJson<T>
where
    S: Send + Sync,
    T: DeserializeOwned,
{
    type Rejection = Response;

    async fn from_request(req: Request, _state: &S) -> Result<Self, Self::Rejection> {
        let ct = req
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if !ct.is_empty() && !ct.to_ascii_lowercase().starts_with("application/json") {
            return Err(api_error_response(ApiError::invalid_request(
                "Content-Type must be application/json",
            )));
        }
        let bytes = to_bytes(req.into_body(), MAX_REQUEST_BYTES)
            .await
            .map_err(|e| {
                api_error_response(ApiError::invalid_request(format!("Invalid body: {e}")))
            })?;
        if bytes.is_empty() {
            return Err(api_error_response(ApiError::invalid_request(
                "Request JSON body cannot be empty",
            )));
        }
        serde_json::from_slice::<T>(&bytes)
            .map(ApiJson)
            .map_err(|err| {
                let code = if err.is_data() {
                    let msg = err.to_string();
                    if msg.contains("unknown variant") || msg.contains("missing field") {
                        vocab_core::ApiErrorCode::InvalidRequest
                    } else {
                        vocab_core::ApiErrorCode::UnprocessableEntity
                    }
                } else {
                    vocab_core::ApiErrorCode::InvalidRequest
                };
                api_error_response(ApiError {
                    code,
                    message: err.to_string(),
                })
            })
    }
}

struct ApiQuery<T>(T);

impl<S, T> FromRequestParts<S> for ApiQuery<T>
where
    S: Send + Sync,
    T: DeserializeOwned + Send,
{
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        state: &S,
    ) -> Result<Self, Self::Rejection> {
        match Query::<T>::from_request_parts(parts, state).await {
            Ok(Query(value)) => Ok(Self(value)),
            Err(err) => Err(api_error_response(ApiError::invalid_request(
                err.body_text(),
            ))),
        }
    }
}

struct ApiPath<T>(T);

impl<S, T> FromRequestParts<S> for ApiPath<T>
where
    S: Send + Sync,
    T: DeserializeOwned + Send,
{
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        state: &S,
    ) -> Result<Self, Self::Rejection> {
        match Path::<T>::from_request_parts(parts, state).await {
            Ok(Path(value)) => Ok(Self(value)),
            Err(err) => Err(api_error_response(ApiError::invalid_request(
                err.body_text(),
            ))),
        }
    }
}

fn require_idempotency_key(headers: &HeaderMap) -> Result<String, ApiError> {
    let raw = headers
        .get("Idempotency-Key")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ApiError::invalid_request("Missing required Idempotency-Key header"))?;
    Uuid::parse_str(raw)
        .map_err(|_| ApiError::invalid_request("Idempotency-Key must be a valid UUID"))?;
    Ok(raw.to_string())
}

pub fn router(db: DbPool) -> Router {
    Router::new()
        .route("/health", get(handle_health))
        .route("/v1/schema", get(handle_schema))
        .route("/v1/match", post(handle_match))
        .route(
            "/v1/entries",
            get(handle_list_entries).post(handle_create_entry),
        )
        .route(
            "/v1/entries/{id}",
            get(handle_get_entry)
                .patch(handle_patch_entry)
                .delete(handle_delete_entry),
        )
        .route("/v1/entries/{id}/tips", post(handle_attach_tip))
        .route(
            "/v1/entries/{id}/tips/{tip_id}",
            patch(handle_patch_tip).delete(handle_delete_tip),
        )
        .route("/v1/reviews/due", get(handle_due_reviews))
        .route("/v1/reviews", post(handle_submit_review))
        .route("/v1/export", get(handle_export))
        .fallback(handle_not_found)
        .method_not_allowed_fallback(handle_method_not_allowed)
        .with_state(db)
}

async fn handle_not_found() -> Response {
    api_error_response(ApiError::not_found("Route not found"))
}

async fn handle_method_not_allowed() -> Response {
    api_error_response(ApiError::invalid_request(
        "HTTP method not allowed on this route",
    ))
}

async fn handle_health(State(db): State<DbPool>) -> Response {
    match db.read(READ_TIMEOUT, get_health).await {
        Ok(h) => (StatusCode::OK, Json(h)).into_response(),
        Err(e) => api_error_response(e),
    }
}

async fn handle_schema() -> Response {
    (StatusCode::OK, Json(authoritative_manifest())).into_response()
}

async fn handle_match(State(db): State<DbPool>, ApiJson(req): ApiJson<MatchRequest>) -> Response {
    match db
        .read(MATCH_TIMEOUT, move |conn| match_text(conn, &req))
        .await
    {
        Ok(resp) => (StatusCode::OK, Json(resp)).into_response(),
        Err(e) => api_error_response(e),
    }
}

async fn handle_create_entry(
    State(db): State<DbPool>,
    headers: HeaderMap,
    ApiJson(req): ApiJson<CreateEntryRequest>,
) -> Response {
    let key = match require_idempotency_key(&headers) {
        Ok(k) => k,
        Err(e) => return api_error_response(e),
    };
    match db
        .write(WRITE_TIMEOUT, move |conn| save_entry(conn, &key, &req))
        .await
    {
        Ok(stored) => stored_json_response(stored),
        Err(e) => api_error_response(e),
    }
}

async fn handle_attach_tip(
    State(db): State<DbPool>,
    ApiPath(entry_id): ApiPath<String>,
    headers: HeaderMap,
    ApiJson(req): ApiJson<AttachTipRequest>,
) -> Response {
    let key = match require_idempotency_key(&headers) {
        Ok(k) => k,
        Err(e) => return api_error_response(e),
    };
    match db
        .write(WRITE_TIMEOUT, move |conn| {
            attach_tip(conn, &entry_id, &key, &req)
        })
        .await
    {
        Ok(stored) => stored_json_response(stored),
        Err(e) => api_error_response(e),
    }
}

#[derive(Debug, Deserialize)]
struct ListParams {
    #[serde(default)]
    q: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    source_lang: Option<String>,
    target_lang: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    cursor: Option<String>,
    include_total: Option<bool>,
}

async fn handle_list_entries(
    State(db): State<DbPool>,
    ApiQuery(params): ApiQuery<ListParams>,
) -> Response {
    let status = match params.status.as_deref().filter(|s| !s.is_empty()) {
        Some(s) => match s.parse::<EntryStatus>() {
            Ok(v) => Some(v),
            Err(e) => return api_error_response(ApiError::invalid_request(e)),
        },
        None => None,
    };
    let kind = match params.kind.as_deref().filter(|s| !s.is_empty()) {
        Some(s) => match s.parse::<EntryKind>() {
            Ok(v) => Some(v),
            Err(e) => return api_error_response(ApiError::invalid_request(e)),
        },
        None => None,
    };
    let q = ListEntriesQuery {
        q: params.q,
        status,
        kind,
        source_lang: params.source_lang.filter(|s| !s.trim().is_empty()),
        target_lang: params.target_lang,
        limit: params.limit.unwrap_or(30),
        cursor: params.cursor.filter(|s| !s.trim().is_empty()),
        include_total: params.include_total,
    };
    match db
        .read(READ_TIMEOUT, move |conn| list_entries(conn, &q))
        .await
    {
        Ok(resp) => (StatusCode::OK, Json(resp)).into_response(),
        Err(e) => api_error_response(e),
    }
}

async fn handle_get_entry(
    State(db): State<DbPool>,
    ApiPath(entry_id): ApiPath<String>,
) -> Response {
    match db
        .read(READ_TIMEOUT, move |conn| get_entry(conn, &entry_id))
        .await
    {
        Ok(detail) => (StatusCode::OK, Json(detail)).into_response(),
        Err(e) => api_error_response(e),
    }
}

async fn handle_patch_entry(
    State(db): State<DbPool>,
    ApiPath(entry_id): ApiPath<String>,
    ApiJson(req): ApiJson<PatchEntryRequest>,
) -> Response {
    match db
        .write(WRITE_TIMEOUT, move |conn| {
            patch_entry(conn, &entry_id, &req)
        })
        .await
    {
        Ok(detail) => (StatusCode::OK, Json(detail)).into_response(),
        Err(e) => api_error_response(e),
    }
}

#[derive(Debug, Deserialize)]
struct RevisionQuery {
    #[serde(default)]
    expected_revision: Option<u64>,
}

async fn handle_delete_entry(
    State(db): State<DbPool>,
    ApiPath(entry_id): ApiPath<String>,
    ApiQuery(q): ApiQuery<RevisionQuery>,
) -> Response {
    match db
        .write(WRITE_TIMEOUT, move |conn| {
            delete_entry(conn, &entry_id, q.expected_revision)
        })
        .await
    {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => api_error_response(e),
    }
}

async fn handle_patch_tip(
    State(db): State<DbPool>,
    ApiPath((entry_id, tip_id)): ApiPath<(String, String)>,
    ApiJson(req): ApiJson<PatchTipRequest>,
) -> Response {
    match db
        .write(WRITE_TIMEOUT, move |conn| {
            patch_tip(conn, &entry_id, &tip_id, &req)
        })
        .await
    {
        Ok(detail) => (StatusCode::OK, Json(detail)).into_response(),
        Err(e) => api_error_response(e),
    }
}

async fn handle_delete_tip(
    State(db): State<DbPool>,
    ApiPath((entry_id, tip_id)): ApiPath<(String, String)>,
    ApiQuery(q): ApiQuery<RevisionQuery>,
) -> Response {
    let Some(expected_rev) = q.expected_revision else {
        return api_error_response(ApiError::invalid_request(
            "DELETE tip requires expected_revision query parameter",
        ));
    };
    match db
        .write(WRITE_TIMEOUT, move |conn| {
            delete_tip(conn, &entry_id, &tip_id, expected_rev)
        })
        .await
    {
        Ok(detail) => (StatusCode::OK, Json(detail)).into_response(),
        Err(e) => api_error_response(e),
    }
}

#[derive(Debug, Deserialize)]
struct DueParams {
    source_lang: Option<String>,
    target_lang: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
}

async fn handle_due_reviews(
    State(db): State<DbPool>,
    ApiQuery(params): ApiQuery<DueParams>,
) -> Response {
    let limit = params.limit.unwrap_or(50);
    match db
        .read(READ_TIMEOUT, move |conn| {
            get_due_reviews(
                conn,
                limit,
                params.source_lang.as_deref(),
                params.target_lang.as_deref(),
            )
        })
        .await
    {
        Ok(resp) => (StatusCode::OK, Json(resp)).into_response(),
        Err(e) => api_error_response(e),
    }
}

async fn handle_submit_review(
    State(db): State<DbPool>,
    headers: HeaderMap,
    ApiJson(req): ApiJson<SubmitReviewRequest>,
) -> Response {
    let key = match require_idempotency_key(&headers) {
        Ok(k) => k,
        Err(e) => return api_error_response(e),
    };
    match db
        .write(WRITE_TIMEOUT, move |conn| submit_review(conn, &key, &req))
        .await
    {
        Ok(stored) => stored_json_response(stored),
        Err(e) => api_error_response(e),
    }
}

#[derive(Debug, Deserialize)]
struct ExportParams {
    #[serde(default)]
    format: Option<String>,
}

async fn handle_export(
    State(db): State<DbPool>,
    ApiQuery(params): ApiQuery<ExportParams>,
) -> Response {
    let (fmt, content_type) = match params.format.as_deref().unwrap_or("anki_tsv") {
        "anki_tsv" => (
            ExportFormat::AnkiTsv,
            "text/tab-separated-values; charset=utf-8",
        ),
        "json" => (ExportFormat::Json, "application/json; charset=utf-8"),
        other => {
            return api_error_response(ApiError::invalid_request(format!(
                "Unsupported export format '{other}' (expected anki_tsv or json)"
            )));
        }
    };
    match db
        .read(EXPORT_TIMEOUT, move |conn| export_snapshot(conn, fmt))
        .await
    {
        Ok(body) => (
            StatusCode::OK,
            [(header::CONTENT_TYPE, HeaderValue::from_static(content_type))],
            body,
        )
            .into_response(),
        Err(e) => api_error_response(e),
    }
}
