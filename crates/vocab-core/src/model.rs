use serde::{Deserialize, Deserializer, Serialize};
use std::fmt;
use std::str::FromStr;

pub const DAY_MS: i64 = 86_400_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryKind {
    Word,
    PhrasalVerb,
    Idiom,
    Collocation,
    Term,
}

impl EntryKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Word => "word",
            Self::PhrasalVerb => "phrasal_verb",
            Self::Idiom => "idiom",
            Self::Collocation => "collocation",
            Self::Term => "term",
        }
    }

    pub const ALL: [Self; 5] = [
        Self::Word,
        Self::PhrasalVerb,
        Self::Idiom,
        Self::Collocation,
        Self::Term,
    ];
}

impl fmt::Display for EntryKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for EntryKind {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "word" => Ok(Self::Word),
            "phrasal_verb" => Ok(Self::PhrasalVerb),
            "idiom" => Ok(Self::Idiom),
            "collocation" => Ok(Self::Collocation),
            "term" => Ok(Self::Term),
            _ => Err(format!("Unknown entry kind '{s}'")),
        }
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

impl fmt::Display for EntryStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for EntryStatus {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "learning" => Ok(Self::Learning),
            "mastered" => Ok(Self::Mastered),
            "suspended" => Ok(Self::Suspended),
            _ => Err(format!("Unknown entry status '{s}'")),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TipKind {
    Mnemonic,
    Etymology,
    Contrast,
    Usage,
    Note,
}

impl TipKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Mnemonic => "mnemonic",
            Self::Etymology => "etymology",
            Self::Contrast => "contrast",
            Self::Usage => "usage",
            Self::Note => "note",
        }
    }

    pub const ALL: [Self; 5] = [
        Self::Mnemonic,
        Self::Etymology,
        Self::Contrast,
        Self::Usage,
        Self::Note,
    ];
}

impl fmt::Display for TipKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for TipKind {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "mnemonic" => Ok(Self::Mnemonic),
            "etymology" => Ok(Self::Etymology),
            "contrast" => Ok(Self::Contrast),
            "usage" => Ok(Self::Usage),
            "note" => Ok(Self::Note),
            _ => Err(format!("Unknown tip kind '{s}'")),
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

impl fmt::Display for TipSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for TipSource {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "manual" => Ok(Self::Manual),
            "follow_up" => Ok(Self::FollowUp),
            _ => Err(format!("Unknown tip source '{s}'")),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewPhase {
    Unscheduled,
    New,
    Learning,
    Review,
    Relearning,
}

impl ReviewPhase {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unscheduled => "unscheduled",
            Self::New => "new",
            Self::Learning => "learning",
            Self::Review => "review",
            Self::Relearning => "relearning",
        }
    }
}

impl fmt::Display for ReviewPhase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ReviewPhase {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "unscheduled" => Ok(Self::Unscheduled),
            "new" => Ok(Self::New),
            "learning" => Ok(Self::Learning),
            "review" => Ok(Self::Review),
            "relearning" => Ok(Self::Relearning),
            _ => Err(format!("Unknown review phase '{s}'")),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewRating {
    Again,
    Hard,
    Good,
    Easy,
}

impl ReviewRating {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Again => "again",
            Self::Hard => "hard",
            Self::Good => "good",
            Self::Easy => "easy",
        }
    }

    pub const fn fsrs_grade(self) -> u8 {
        match self {
            Self::Again => 1,
            Self::Hard => 2,
            Self::Good => 3,
            Self::Easy => 4,
        }
    }
}

impl fmt::Display for ReviewRating {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ReviewRating {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "again" => Ok(Self::Again),
            "hard" => Ok(Self::Hard),
            "good" => Ok(Self::Good),
            "easy" => Ok(Self::Easy),
            _ => Err(format!("Unknown review rating '{s}'")),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct BilingualExample {
    pub source: String,
    pub translation: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Sense {
    pub id: String,
    pub entry_id: String,
    pub pos: String,
    pub gloss: String,
    pub definition: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_note: Option<String>,
    #[serde(default)]
    pub collocations: Vec<String>,
    #[serde(default)]
    pub examples: Vec<BilingualExample>,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Tip {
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

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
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
pub struct ReviewLog {
    pub id: String,
    pub entry_id: String,
    pub rating: ReviewRating,
    pub reviewed_at: i64,
    pub scheduler_policy_version: String,
    pub prev_state_json: String,
    pub next_state_json: String,
    pub idempotency_key: String,
}

/// Flat Entry aggregate returned directly by `GET /v1/entries/{id}` (compatible with `konyac-tui`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct EntryDetail {
    pub id: String,
    pub schema_version: u32,
    pub revision: u64,
    pub source_lang: String,
    pub target_lang: String,
    pub lemma: String,
    pub normalized_lemma: String,
    pub kind: EntryKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phonetic: Option<String>,
    #[serde(default)]
    pub forms: Vec<String>,
    pub status: EntryStatus,
    #[serde(default)]
    pub tags: Vec<String>,
    pub lookup_count: u32,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(default)]
    pub senses: Vec<Sense>,
    #[serde(default)]
    pub tips: Vec<Tip>,
    pub review: ReviewState,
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

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LanguagePairSummary {
    pub source_lang: String,
    pub target_lang: String,
    pub total_entries: u64,
    pub due_count: u64,
    pub last_updated_at: i64,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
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

const fn default_match_limit() -> usize {
    20
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct MatchRequest {
    pub source_lang: String,
    pub text: String,
    #[serde(default = "default_match_limit")]
    pub limit: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MatchHit {
    pub entry_id: String,
    pub lemma: String,
    pub status: EntryStatus,
    #[serde(default)]
    pub glosses: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MatchResponse {
    pub matches: Vec<MatchHit>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CreateEntrySense {
    pub pos: String,
    pub gloss: String,
    pub definition: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_note: Option<String>,
    #[serde(default)]
    pub collocations: Vec<String>,
    #[serde(default)]
    pub examples: Vec<BilingualExample>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct InitialTipPayload {
    pub kind: TipKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub content: String,
    pub source: TipSource,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CreateEntryRequest {
    pub source_lang: String,
    pub target_lang: String,
    pub lemma: String,
    pub kind: EntryKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phonetic: Option<String>,
    #[serde(default)]
    pub forms: Vec<String>,
    pub status: EntryStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sense: Option<CreateEntrySense>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_senses: Vec<CreateEntrySense>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attach_to_sense_id: Option<String>,
    #[serde(default)]
    pub tips: Vec<InitialTipPayload>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SavedEntryResponse {
    pub id: String,
    pub revision: u64,
    pub lemma: String,
    pub status: EntryStatus,
    pub merged: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct AttachTipRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sense_id: Option<String>,
    pub kind: TipKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub content: String,
    pub source: TipSource,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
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

pub fn deserialize_patch_field<'de, D, T>(deserializer: D) -> Result<PatchField<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    match Option::<T>::deserialize(deserializer)? {
        Some(v) => Ok(PatchField::Value(v)),
        None => Ok(PatchField::Null),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum PatchSenseOp {
    Add {
        sense: CreateEntrySense,
    },
    Update {
        sense_id: String,
        #[serde(default)]
        pos: Option<String>,
        #[serde(default)]
        gloss: Option<String>,
        #[serde(default)]
        definition: Option<String>,
        #[serde(
            default,
            skip_serializing_if = "PatchField::is_omitted",
            deserialize_with = "deserialize_patch_field"
        )]
        usage_note: PatchField<String>,
        #[serde(default)]
        collocations: Option<Vec<String>>,
        #[serde(default)]
        examples: Option<Vec<BilingualExample>>,
    },
    Delete {
        sense_id: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PatchEntryRequest {
    pub expected_revision: u64,
    #[serde(default)]
    pub status: Option<EntryStatus>,
    #[serde(default)]
    pub kind: Option<EntryKind>,
    #[serde(
        default,
        skip_serializing_if = "PatchField::is_omitted",
        deserialize_with = "deserialize_patch_field"
    )]
    pub phonetic: PatchField<String>,
    #[serde(default)]
    pub forms: Option<Vec<String>>,
    #[serde(default)]
    pub tags: Option<Vec<String>>,
    #[serde(default)]
    pub senses: Vec<PatchSenseOp>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PatchTipRequest {
    pub expected_revision: u64,
    #[serde(default)]
    pub kind: Option<TipKind>,
    #[serde(
        default,
        skip_serializing_if = "PatchField::is_omitted",
        deserialize_with = "deserialize_patch_field"
    )]
    pub title: PatchField<String>,
    #[serde(default)]
    pub content: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "PatchField::is_omitted",
        deserialize_with = "deserialize_patch_field"
    )]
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
    #[serde(default)]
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

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ExportEntryRecord {
    #[serde(flatten)]
    pub entry: EntryDetail,
    #[serde(default)]
    pub review_logs: Vec<ReviewLog>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ExportSnapshot {
    pub export_version: u32,
    pub exported_at: i64,
    pub scheduler_policy_version: String,
    pub entries: Vec<ExportEntryRecord>,
}
