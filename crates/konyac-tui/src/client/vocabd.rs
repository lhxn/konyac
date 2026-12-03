pub use crate::schemas::TipKind;
use crate::schemas::{
    BilingualExample, EntryKind, SchemaManifest, VocabCardOutput, VocabSenseOutput,
};
use reqwest::{Method, RequestBuilder, Response, StatusCode, Url};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use std::fmt;
use std::path::PathBuf;
use std::time::Duration;
use tokio::sync::OnceCell;

const HEALTH_TIMEOUT: Duration = Duration::from_millis(1500);
const SCHEMA_TIMEOUT: Duration = Duration::from_secs(2);
const MATCH_TIMEOUT: Duration = Duration::from_millis(400);
const READ_TIMEOUT: Duration = Duration::from_secs(3);
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct VocabdHealth {
    pub status: String,
    pub version: String,
    pub api_version: u32,
    pub schema_manifest_etag: String,
    pub due_count: u32,
    #[serde(default)]
    pub total_entries: u64,
    #[serde(default)]
    pub learning_entries: u64,
    #[serde(default)]
    pub mastered_entries: u64,
    #[serde(default)]
    pub suspended_entries: u64,
    #[serde(default)]
    pub language_pairs: Vec<LanguagePairSummary>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct LanguagePairSummary {
    pub source_lang: String,
    pub target_lang: String,
    pub total_entries: u64,
    pub due_count: u64,
    pub last_updated_at: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct MatchRequest<'a> {
    pub source_lang: &'a str,
    pub text: &'a str,
    pub limit: usize,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct MatchHit {
    pub entry_id: String,
    pub lemma: String,
    pub status: String,
    #[serde(default)]
    pub glosses: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct EntrySenseDetail {
    pub id: String,
    pub pos: String,
    pub gloss: String,
    pub definition: String,
    pub usage_note: Option<String>,
    pub collocations: Vec<String>,
    pub examples: Vec<BilingualExample>,
    pub created_at: i64,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
pub struct EntryDetail {
    pub id: String,
    #[serde(default)]
    pub source_lang: String,
    pub lemma: String,
    pub status: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub phonetic: Option<String>,
    #[serde(default)]
    pub forms: Vec<String>,
    #[serde(default)]
    pub senses: Vec<EntrySenseDetail>,
    #[serde(default)]
    pub revision: u64,
    #[serde(default)]
    pub target_lang: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub lookup_count: u32,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub updated_at: i64,
    #[serde(default)]
    pub tips: Vec<EntryTip>,
    #[serde(default)]
    pub review: ReviewState,
}

impl EntryDetail {
    pub fn sense_summaries(&self) -> Vec<(String, String, String)> {
        self.senses
            .iter()
            .map(|sense| (sense.id.clone(), sense.pos.clone(), sense.gloss.clone()))
            .collect()
    }

    pub fn to_card(&self, fallback_kind: EntryKind) -> Option<VocabCardOutput> {
        let kind = serde_json::from_value(serde_json::Value::String(self.kind.clone()))
            .unwrap_or(fallback_kind);
        VocabCardOutput::from_senses(
            self.lemma.clone(),
            kind,
            self.phonetic.clone().unwrap_or_default(),
            self.forms.clone(),
            self.senses.iter().map(|sense| VocabSenseOutput {
                pos: sense.pos.clone(),
                gloss: sense.gloss.clone(),
                definition: sense.definition.clone(),
                usage_note: sense.usage_note.clone().unwrap_or_default(),
                collocations: sense.collocations.clone(),
                examples: sense.examples.clone(),
            }),
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryStatus {
    Learning,
    Mastered,
    Suspended,
}

impl EntryStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Learning => "learning",
            Self::Mastered => "mastered",
            Self::Suspended => "suspended",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TipSource {
    Manual,
    FollowUp,
}

impl TipSource {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::FollowUp => "follow_up",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ReviewPhase {
    #[default]
    Unscheduled,
    New,
    Learning,
    Review,
    Relearning,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewRating {
    Again,
    Hard,
    Good,
    Easy,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EntryTip {
    pub id: String,
    pub entry_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sense_id: Option<String>,
    pub kind: TipKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub content: String,
    pub source: TipSource,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct ReviewState {
    pub algorithm: String,
    pub state: ReviewPhase,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub due_at: Option<i64>,
    pub stability: f64,
    pub difficulty: f64,
    pub reps: u32,
    pub lapses: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_reviewed_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EntrySummary {
    pub id: String,
    pub revision: u64,
    pub source_lang: String,
    pub target_lang: String,
    pub lemma: String,
    pub kind: EntryKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phonetic: Option<String>,
    pub status: EntryStatus,
    #[serde(default)]
    pub tags: Vec<String>,
    pub lookup_count: u32,
    pub sense_count: u32,
    pub tip_count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub primary_gloss: Option<String>,
    pub review_state: ReviewPhase,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub due_at: Option<i64>,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EntryListResponse {
    pub items: Vec<EntrySummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    pub total_count: u64,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct ListEntriesParams {
    pub q: Option<String>,
    pub status: Option<EntryStatus>,
    pub kind: Option<EntryKind>,
    pub source_lang: Option<String>,
    pub target_lang: Option<String>,
    pub limit: Option<usize>,
    pub cursor: Option<String>,
    pub include_total: Option<bool>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct MatchResponse {
    #[serde(default)]
    pub matches: Vec<MatchHit>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CreateEntrySense {
    pub pos: String,
    pub gloss: String,
    pub definition: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage_note: Option<String>,
    #[serde(default)]
    pub collocations: Vec<String>,
    #[serde(default)]
    pub examples: Vec<BilingualExample>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct InitialTipPayload {
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub content: String,
    pub source: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CreateEntryRequest {
    pub source_lang: String,
    pub target_lang: String,
    pub lemma: String,
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phonetic: Option<String>,
    #[serde(default)]
    pub forms: Vec<String>,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sense: Option<CreateEntrySense>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_senses: Vec<CreateEntrySense>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attach_to_sense_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tips: Vec<InitialTipPayload>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct SavedEntryResponse {
    pub id: String,
    pub revision: u64,
    pub lemma: String,
    pub status: String,
    #[serde(default)]
    pub merged: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AttachTipRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sense_id: Option<String>,
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub content: String,
    pub source: String,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct SavedTipResponse {
    pub id: String,
    pub entry_id: String,
    pub entry_revision: u64,
}

/// Three-state PATCH field distinguishing omitted (`Omitted`), explicit `null` (`Null`), and value (`Value`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum PatchField<T> {
    #[default]
    Omitted,
    Null,
    Value(T),
}

impl<T: Serialize> Serialize for PatchField<T> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Omitted | Self::Null => serializer.serialize_none(),
            Self::Value(v) => v.serialize(serializer),
        }
    }
}

impl<T> PatchField<T> {
    pub fn is_omitted(&self) -> bool {
        matches!(self, Self::Omitted)
    }
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum PatchSenseOp {
    Add {
        sense: CreateEntrySense,
    },
    Update {
        sense_id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        pos: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        gloss: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        definition: Option<String>,
        #[serde(skip_serializing_if = "PatchField::is_omitted")]
        usage_note: PatchField<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        collocations: Option<Vec<String>>,
        #[serde(skip_serializing_if = "Option::is_none")]
        examples: Option<Vec<BilingualExample>>,
    },
    Delete {
        sense_id: String,
    },
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct PatchEntryRequest {
    pub expected_revision: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<EntryStatus>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<EntryKind>,
    #[serde(skip_serializing_if = "PatchField::is_omitted")]
    pub phonetic: PatchField<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub forms: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tags: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub senses: Vec<PatchSenseOp>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct PatchTipRequest {
    pub expected_revision: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<TipKind>,
    #[serde(skip_serializing_if = "PatchField::is_omitted")]
    pub title: PatchField<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    #[serde(skip_serializing_if = "PatchField::is_omitted")]
    pub sense_id: PatchField<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RatingPreview {
    pub rating: ReviewRating,
    pub next_state: ReviewPhase,
    pub next_due_at: i64,
    pub interval_days: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RatingPreviews {
    pub again: RatingPreview,
    pub hard: RatingPreview,
    pub good: RatingPreview,
    pub easy: RatingPreview,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DueCard {
    pub entry: EntryDetail,
    pub previews: RatingPreviews,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DueReviewsResponse {
    pub as_of: i64,
    pub scheduler_policy_version: String,
    pub items: Vec<DueCard>,
    pub total_due: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SubmitReviewRequest {
    pub entry_id: String,
    pub expected_revision: u64,
    pub rating: ReviewRating,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub as_of: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SubmitReviewResponse {
    pub entry_id: String,
    pub entry_revision: u64,
    pub review_log_id: String,
    pub review: ReviewState,
    pub interval_days: u32,
}

#[derive(Debug, Clone, Deserialize)]
pub struct VocabdErrorBody {
    #[serde(default)]
    pub code: String,
    #[serde(default)]
    pub error: String,
}

#[derive(Debug)]
pub enum VocabClientError {
    Offline(String),
    AmbiguousWrite(String),
    Conflict(String),
    HttpStatus {
        status: StatusCode,
        code: String,
        message: String,
    },
    Protocol(String),
}

impl fmt::Display for VocabClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Offline(msg) => write!(f, "konyac-vocabd offline: {msg}"),
            Self::AmbiguousWrite(msg) => write!(f, "Write outcome unknown (safe to retry): {msg}"),
            Self::Conflict(msg) => write!(f, "Conflict: {msg}"),
            Self::HttpStatus {
                status,
                code,
                message,
            } => {
                write!(f, "vocabd HTTP {status} ({code}): {message}")
            }
            Self::Protocol(msg) => write!(f, "vocabd protocol error: {msg}"),
        }
    }
}

impl std::error::Error for VocabClientError {}

pub struct VocabdClient {
    socket_path: PathBuf,
    client: OnceCell<(reqwest::Client, Url)>,
}

impl VocabdClient {
    pub fn new(socket_path: PathBuf) -> Self {
        Self {
            socket_path,
            client: OnceCell::new(),
        }
    }

    pub fn socket_path(&self) -> &PathBuf {
        &self.socket_path
    }

    async fn client_and_base(&self) -> Result<&(reqwest::Client, Url), VocabClientError> {
        self.client
            .get_or_try_init(|| async {
                let client = reqwest::Client::builder()
                    .no_proxy()
                    .redirect(reqwest::redirect::Policy::none())
                    .retry(reqwest::retry::never())
                    .http1_only()
                    .unix_socket(self.socket_path.clone())
                    .connect_timeout(Duration::from_secs(2))
                    .build()
                    .map_err(|e| VocabClientError::Protocol(e.to_string()))?;
                let base = Url::parse("http://localhost").expect("static localhost URL");
                Ok((client, base))
            })
            .await
    }

    async fn request(
        &self,
        method: Method,
        path: &[&str],
    ) -> Result<RequestBuilder, VocabClientError> {
        self.request_with_query(method, path, &[]).await
    }

    async fn request_with_query(
        &self,
        method: Method,
        path: &[&str],
        query: &[(&str, Option<&str>)],
    ) -> Result<RequestBuilder, VocabClientError> {
        let (client, base) = self.client_and_base().await?;
        let mut url = base.clone();
        url.path_segments_mut()
            .expect("static HTTP base")
            .clear()
            .extend(path);
        let pairs = query.iter().filter_map(|&(key, value)| Some((key, value?)));
        url.query_pairs_mut().extend_pairs(pairs);
        // An empty query serializer adds a trailing question mark.
        if url.query() == Some("") {
            url.set_query(None);
        }
        Ok(client.request(method, url))
    }

    async fn send(
        &self,
        request: RequestBuilder,
        timeout: Duration,
        write: bool,
    ) -> Result<Response, VocabClientError> {
        let request = request
            .timeout(timeout)
            .build()
            .map_err(|err| VocabClientError::Protocol(err.to_string()))?;
        // Recheck the path even when reqwest has a pooled connection.
        let metadata = std::fs::symlink_metadata(&self.socket_path)
            .map_err(|err| VocabClientError::Offline(err.to_string()))?;
        if metadata.file_type().is_symlink() {
            return Err(VocabClientError::Protocol(format!(
                "vocabd socket path is a symlink: {}",
                self.socket_path.display()
            )));
        }

        let (client, _) = self.client_and_base().await?;
        let response = client.execute(request).await.map_err(|err| {
            if err.is_connect() {
                VocabClientError::Offline(err.to_string())
            } else if write {
                VocabClientError::AmbiguousWrite(err.to_string())
            } else {
                VocabClientError::Protocol(err.to_string())
            }
        })?;
        let status = response.status();
        if status.is_success() {
            Ok(response)
        } else {
            Err(decode_status_error(
                status,
                response.text().await.unwrap_or_default(),
            ))
        }
    }

    async fn send_json<T: DeserializeOwned>(
        &self,
        request: RequestBuilder,
        timeout: Duration,
        write: bool,
    ) -> Result<T, VocabClientError> {
        self.send(request, timeout, write)
            .await?
            .json()
            .await
            .map_err(|err| {
                if write {
                    VocabClientError::AmbiguousWrite(err.to_string())
                } else {
                    VocabClientError::Protocol(err.to_string())
                }
            })
    }

    pub async fn health(&self) -> Result<VocabdHealth, VocabClientError> {
        let request = self.request(Method::GET, &["health"]).await?;
        self.send_json(request, HEALTH_TIMEOUT, false).await
    }

    pub async fn fetch_schema_manifest(&self) -> Result<SchemaManifest, VocabClientError> {
        let request = self.request(Method::GET, &["v1", "schema"]).await?;
        let raw: Value = self.send_json(request, SCHEMA_TIMEOUT, false).await?;
        SchemaManifest::validate_from_raw(&raw).map_err(VocabClientError::Protocol)
    }

    pub async fn get_entry(&self, entry_id: &str) -> Result<EntryDetail, VocabClientError> {
        let request = self
            .request(Method::GET, &["v1", "entries", entry_id])
            .await?;
        self.send_json(request, Duration::from_secs(1), false).await
    }

    pub async fn match_text(
        &self,
        source_lang: &str,
        text: &str,
        limit: usize,
    ) -> Result<Vec<MatchHit>, VocabClientError> {
        let request = self
            .request(Method::POST, &["v1", "match"])
            .await?
            .json(&MatchRequest {
                source_lang,
                text,
                limit,
            });
        let response: MatchResponse = self.send_json(request, MATCH_TIMEOUT, false).await?;
        Ok(response.matches)
    }

    pub async fn create_or_merge_entry(
        &self,
        idempotency_key: &str,
        req: &CreateEntryRequest,
    ) -> Result<SavedEntryResponse, VocabClientError> {
        self.post_idempotent(&["v1", "entries"], idempotency_key, req)
            .await
    }

    pub async fn attach_tip(
        &self,
        entry_id: &str,
        idempotency_key: &str,
        req: &AttachTipRequest,
    ) -> Result<SavedTipResponse, VocabClientError> {
        self.post_idempotent(&["v1", "entries", entry_id, "tips"], idempotency_key, req)
            .await
    }

    pub async fn list_entries(
        &self,
        params: &ListEntriesParams,
    ) -> Result<EntryListResponse, VocabClientError> {
        let limit = params.limit.map(|limit| limit.to_string());
        let include_total = params
            .include_total
            .map(|include| if include { "true" } else { "false" });
        let query = [
            ("q", params.q.as_deref()),
            ("status", params.status.map(EntryStatus::as_str)),
            ("kind", params.kind.as_ref().map(EntryKind::as_str)),
            ("source_lang", params.source_lang.as_deref()),
            ("target_lang", params.target_lang.as_deref()),
            ("limit", limit.as_deref()),
            ("cursor", params.cursor.as_deref()),
            ("include_total", include_total),
        ];
        let request = self
            .request_with_query(Method::GET, &["v1", "entries"], &query)
            .await?;
        self.send_json(request, READ_TIMEOUT, false).await
    }

    pub async fn patch_entry(
        &self,
        entry_id: &str,
        req: &PatchEntryRequest,
    ) -> Result<EntryDetail, VocabClientError> {
        let request = self
            .request(Method::PATCH, &["v1", "entries", entry_id])
            .await?
            .json(req);
        self.send_json(request, WRITE_TIMEOUT, true).await
    }

    pub async fn delete_entry(
        &self,
        entry_id: &str,
        expected_revision: Option<u64>,
    ) -> Result<(), VocabClientError> {
        let revision = expected_revision.map(|revision| revision.to_string());
        let request = self
            .request_with_query(
                Method::DELETE,
                &["v1", "entries", entry_id],
                &[("expected_revision", revision.as_deref())],
            )
            .await?;
        let response = self.send(request, WRITE_TIMEOUT, true).await?;
        if response.status() == StatusCode::NO_CONTENT {
            Ok(())
        } else {
            Err(VocabClientError::AmbiguousWrite(format!(
                "expected HTTP 204 from DELETE entry, got {}",
                response.status()
            )))
        }
    }

    pub async fn patch_tip(
        &self,
        entry_id: &str,
        tip_id: &str,
        req: &PatchTipRequest,
    ) -> Result<EntryDetail, VocabClientError> {
        let request = self
            .request(Method::PATCH, &["v1", "entries", entry_id, "tips", tip_id])
            .await?
            .json(req);
        self.send_json(request, WRITE_TIMEOUT, true).await
    }

    pub async fn delete_tip(
        &self,
        entry_id: &str,
        tip_id: &str,
        expected_revision: u64,
    ) -> Result<EntryDetail, VocabClientError> {
        let revision = expected_revision.to_string();
        let request = self
            .request_with_query(
                Method::DELETE,
                &["v1", "entries", entry_id, "tips", tip_id],
                &[("expected_revision", Some(&revision))],
            )
            .await?;
        self.send_json(request, WRITE_TIMEOUT, true).await
    }

    pub async fn get_due_reviews(
        &self,
        limit: usize,
        source_lang: Option<&str>,
        target_lang: Option<&str>,
    ) -> Result<DueReviewsResponse, VocabClientError> {
        let limit = limit.to_string();
        let request = self
            .request_with_query(
                Method::GET,
                &["v1", "reviews", "due"],
                &[
                    ("limit", Some(&limit)),
                    ("source_lang", source_lang),
                    ("target_lang", target_lang),
                ],
            )
            .await?;
        self.send_json(request, READ_TIMEOUT, false).await
    }

    pub async fn submit_review(
        &self,
        idempotency_key: &str,
        req: &SubmitReviewRequest,
    ) -> Result<SubmitReviewResponse, VocabClientError> {
        self.post_idempotent(&["v1", "reviews"], idempotency_key, req)
            .await
    }

    async fn post_idempotent<Req: Serialize, Resp: DeserializeOwned>(
        &self,
        path: &[&str],
        idempotency_key: &str,
        payload: &Req,
    ) -> Result<Resp, VocabClientError> {
        let request = self
            .request(Method::POST, path)
            .await?
            .header("Idempotency-Key", idempotency_key)
            .json(payload);
        self.send_json(request, WRITE_TIMEOUT, true).await
    }
}

fn decode_status_error(status: StatusCode, body: String) -> VocabClientError {
    let parsed = serde_json::from_str::<VocabdErrorBody>(&body).unwrap_or(VocabdErrorBody {
        code: "unknown".into(),
        error: body,
    });
    if status == StatusCode::CONFLICT {
        return VocabClientError::Conflict(parsed.error);
    }
    VocabClientError::HttpStatus {
        status,
        code: parsed.code,
        message: parsed.error,
    }
}

pub fn format_skip_hints(matches: &[MatchHit]) -> Vec<String> {
    let mut keyed: Vec<(String, String)> = matches
        .iter()
        .filter(|m| !m.glosses.is_empty())
        .map(|m| {
            let norm = m
                .lemma
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .to_ascii_lowercase();
            let line = format!("{}[{}] [{}]", m.lemma, m.glosses.join("; "), m.status);
            (norm, line)
        })
        .collect();
    keyed.sort();
    let mut lines: Vec<String> = keyed.into_iter().map(|(_, line)| line).collect();
    lines.dedup();
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_sorted_skip_hints() {
        let hits = vec![
            MatchHit {
                entry_id: "3".into(),
                lemma: "tip-only".into(),
                status: "learning".into(),
                glosses: vec![],
            },
            MatchHit {
                entry_id: "5".into(),
                lemma: "äpfel".into(),
                status: "learning".into(),
                glosses: vec!["苹果".into()],
            },
            MatchHit {
                entry_id: "6".into(),
                lemma: "Öl".into(),
                status: "learning".into(),
                glosses: vec!["油".into()],
            },
            MatchHit {
                entry_id: "4".into(),
                lemma: "Zoo".into(),
                status: "learning".into(),
                glosses: vec!["动物园".into(), "混乱".into()],
            },
            MatchHit {
                entry_id: "2".into(),
                lemma: "put up with".into(),
                status: "mastered".into(),
                glosses: vec!["忍受".into()],
            },
            MatchHit {
                entry_id: "1".into(),
                lemma: "apple".into(),
                status: "learning".into(),
                glosses: vec!["苹果".into()],
            },
            MatchHit {
                entry_id: "1b".into(),
                lemma: "apple".into(),
                status: "learning".into(),
                glosses: vec!["苹果".into()],
            },
        ];
        assert_eq!(
            format_skip_hints(&hits),
            vec![
                "apple[苹果] [learning]".to_string(),
                "put up with[忍受] [mastered]".to_string(),
                "Zoo[动物园; 混乱] [learning]".to_string(),
                "Öl[油] [learning]".to_string(),
                "äpfel[苹果] [learning]".to_string(),
            ]
        );
    }
}
