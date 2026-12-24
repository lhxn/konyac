use super::App;
use crate::client::konyac::{
    HealthResponse, ThinkingLevel, TranslateRequest, UNTRANSLATABLE_SENTINEL,
};
use crate::client::vocabd::{
    AttachTipRequest, CreateEntryRequest, EntryDetail, InitialTipPayload, MatchHit,
    SavedEntryResponse, SavedTipResponse, VocabClientError, VocabdHealth,
};
use crate::config::{CefrLevel, StructuredThinking};
use crate::editor_layout::WrappedEditorLayout;
use crate::history::HistoryEntry;
use crate::schemas::{
    EntryKind, ExtractTipOutput, ParsedCardResult, SchemaManifest, TipKind, VocabCardOutput,
    WorkbenchIndexOutput,
};
use crate::vocab::{Request as VocabRequest, Response as VocabResponse, VocabModal};
use serde_json::Value;
use std::borrow::Cow;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use unicode_segmentation::UnicodeSegmentation;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Insert,
    Normal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum View {
    Translate,
    Followup,
    Wordbook,
    Review,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TipAttachTarget {
    ExistingEntry {
        entry_id: String,
        lemma: String,
        status: String,
        source_lang: String,
        glosses: Vec<String>,
    },
    ExistingSense {
        entry_id: String,
        lemma: String,
        sense_id: String,
        pos: String,
        gloss: String,
    },
    CreateWithFallbackCard {
        lemma: String,
        source_lang: String,
    },
}

#[derive(Debug, Clone)]
pub struct FollowupTurn {
    pub question: String,
    pub answer: String,
    pub complete: bool,
    pub error: Option<String>,
    pub rev: u64,
}

#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaveTarget {
    Entry(CreateEntryRequest),
    TipFallback(Box<TipFallback>),
    TipAttach {
        entry_id: String,
        req: AttachTipRequest,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TipFallback {
    pub lemma: String,
    pub source_lang: String,
    pub target_lang: String,
    pub tip: InitialTipPayload,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaveState {
    Idle,
    Saving {
        idempotency_key: String,
        target: SaveTarget,
    },
    Failed {
        idempotency_key: String,
        target: SaveTarget,
        error: String,
    },
}

#[derive(Debug, Clone)]
pub struct PendingSave {
    pub job_id: u64,
    pub preview_id: u64,
    pub idempotency_key: String,
    pub target: SaveTarget,
}

#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone)]
pub enum CardPreviewState {
    Loading {
        preview_id: u64,
        job_id: u64,
        expression: String,
        target_lang: String,
        manifest: SchemaManifest,
    },
    Ready {
        preview_id: u64,
        expression: String,
        source_lang: String,
        target_lang: String,
        manifest: SchemaManifest,
        card: VocabCardOutput,
        matched_sense_id: Option<String>,
        existing_matches: Vec<MatchHit>,
        existing_senses: Vec<(String, String, String)>,
        scroll: u16,
        save_state: SaveState,
    },
    Error {
        preview_id: u64,
        error: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TipEditField {
    Kind,
    Title,
    Content,
}

impl TipEditField {
    pub fn next(self) -> Self {
        match self {
            Self::Kind => Self::Title,
            Self::Title => Self::Content,
            Self::Content => Self::Kind,
        }
    }

    pub fn prev(self) -> Self {
        match self {
            Self::Kind => Self::Content,
            Self::Title => Self::Kind,
            Self::Content => Self::Title,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TipPreviewEditState {
    pub kind: TipKind,
    pub title: String,
    pub title_cursor: usize,
    pub content: String,
    pub content_cursor: usize,
    pub preferred_col: Option<usize>,
    pub field: TipEditField,
}

impl TipPreviewEditState {
    pub fn from_parts(kind: TipKind, title: String, content: String, field: TipEditField) -> Self {
        Self {
            kind,
            title_cursor: title.graphemes(true).count(),
            title,
            content_cursor: content.graphemes(true).count(),
            content,
            preferred_col: None,
            field,
        }
    }

    pub fn from_tip(tip: &ExtractTipOutput) -> Self {
        Self::from_parts(
            tip.kind.clone(),
            tip.title.clone(),
            tip.content.clone(),
            TipEditField::Content,
        )
    }
}

#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone)]
pub enum TipPreviewState {
    Loading {
        preview_id: u64,
        job_id: u64,
        question: String,
        reply: String,
        source_text: String,
        target_lang: String,
        manifest: SchemaManifest,
    },
    Ready {
        preview_id: u64,
        tip: ExtractTipOutput,
        targets: Vec<TipAttachTarget>,
        selected_target: usize,
        source_text: String,
        source_lang: String,
        target_lang: String,
        manifest: SchemaManifest,
        scroll: u16,
        edit_rev: u64,
        editing: Option<Box<TipPreviewEditState>>,
        save_state: SaveState,
    },
    Error {
        preview_id: u64,
        error: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranslationSnapshot {
    pub id: u64,
    pub source_text: String,
    pub translation_text: String,
    pub target_lang: String,
    pub is_partial: bool,
    pub is_complete: bool,
}

impl TranslationSnapshot {
    pub fn is_source_only(&self) -> bool {
        !self.is_partial && !self.is_complete && self.translation_text.trim().is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MatchLookupState {
    Checking,
    Cancelled,
    New,
    InWordbook { entry_id: String, status: String },
    Covered { status: String },
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkbenchSaveFrozen {
    pub idempotency_key: String,
    pub req: CreateEntryRequest,
    pub status: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum RowSaveState {
    Idle,
    Queued,
    Saving,
    Saved {
        merged: bool,
        status: String,
    },
    Failed {
        manifest: Box<SchemaManifest>,
        frozen: Box<WorkbenchSaveFrozen>,
        error: String,
    },
}

#[derive(Debug, Clone)]
pub enum CardLoadState {
    Idle,
    Loading { job_id: u64 },
    Ready(Box<VocabCardOutput>),
    Failed { error: String },
}

#[derive(Debug, Clone)]
pub struct WorkbenchRow {
    pub row_id: u64,
    pub lemma: String,
    pub preview_gloss: String,
    pub kind: EntryKind,
    pub cefr: CefrLevel,
    pub card_state: CardLoadState,
    pub stored_card: Option<Box<VocabCardOutput>>,
    pub matched_sense_id: Option<String>,
    pub existing_senses: Vec<(String, String, String)>,
    pub source_lang: String,
    pub selected: bool,
    pub match_gen: Option<u64>,
    pub match_state: MatchLookupState,
    pub save_state: RowSaveState,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkbenchPageStatus {
    Idle,
    LoadingInitial,
    LoadingMore,
    Error(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkbenchFocus {
    List,
    Detail,
}

#[derive(Debug, Clone)]
pub struct VocabWorkbenchState {
    pub cefr: CefrLevel,
    pub shown_lemmas: Vec<String>,
    pub snapshot: TranslationSnapshot,
    pub source_lang: Option<String>,
    pub manifest: SchemaManifest,
    pub rows: Vec<WorkbenchRow>,
    pub row_indices: HashMap<u64, usize>,
    pub cursor: usize,
    pub list_scroll: u16,
    pub detail_scroll: u16,
    pub detail_max_scroll: u16,
    pub narrow_focus: WorkbenchFocus,
    pub has_more: bool,
    pub skipped_invalid: usize,
    pub completed_initial_fetch: bool,
    pub page_status: WorkbenchPageStatus,
    pub active_page_job: Option<u64>,
}

impl VocabWorkbenchState {
    pub fn row_by_id_mut(&mut self, row_id: u64) -> Option<&mut WorkbenchRow> {
        self.rows.get_mut(*self.row_indices.get(&row_id)?)
    }

    pub(super) fn row_by_id(&self, row_id: u64) -> Option<&WorkbenchRow> {
        self.rows.get(*self.row_indices.get(&row_id)?)
    }

    pub(super) fn push_row(&mut self, row: WorkbenchRow) {
        self.row_indices.insert(row.row_id, self.rows.len());
        self.rows.push(row);
    }

    pub(super) fn reindex_rows(&mut self) {
        self.row_indices.clear();
        self.row_indices.extend(
            self.rows
                .iter()
                .enumerate()
                .map(|(index, row)| (row.row_id, index)),
        );
    }
}

#[derive(Debug, Clone)]
pub struct SaveQueueItem {
    pub snapshot_id: u64,
    pub row_id: u64,
    pub manifest: SchemaManifest,
    pub frozen: WorkbenchSaveFrozen,
}

#[derive(Debug, Clone)]
pub struct InFlightWbSave {
    pub job_id: u64,
    pub snapshot_id: u64,
    pub row_id: u64,
    pub manifest: SchemaManifest,
    pub frozen: WorkbenchSaveFrozen,
}

#[derive(Debug, Clone)]
pub struct BlockedWbSave {
    pub snapshot_id: u64,
    pub row_id: u64,
    pub manifest: SchemaManifest,
    pub frozen: WorkbenchSaveFrozen,
    pub error: String,
    pub auto_resume: bool,
}

#[derive(Debug, Clone)]
pub enum PendingHistoryOp {
    Upsert {
        seq: u64,
        entry: HistoryEntry,
        max_entries: usize,
    },
    Delete {
        seq: u64,
        id: String,
        max_entries: usize,
    },
    Clear {
        seq: u64,
    },
}

impl PendingHistoryOp {
    pub fn seq(&self) -> u64 {
        match self {
            Self::Upsert { seq, .. } | Self::Delete { seq, .. } | Self::Clear { seq } => *seq,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum HistoryFocus {
    #[default]
    List,
    Preview,
}

#[derive(Debug, Clone, Default)]
pub struct HistoryOverlayState {
    pub cursor: usize,
    pub scroll: u16,
    pub filter: String,
    pub filter_cursor: usize,
    pub filter_active: bool,
    pub confirm_clear: bool,
    pub clear_armed_at: Option<Instant>,
    pub preview_scroll: u16,
    pub preview_max_scroll: u16,
    pub narrow_focus: HistoryFocus,
    pub filter_cache: Option<HistoryFilterCache>,
}

#[derive(Debug, Clone)]
pub struct HistoryFilterCache {
    pub(super) filter: String,
    pub(super) revision: u64,
    pub indices: Vec<usize>,
}

impl HistoryOverlayState {
    pub fn refresh_filter(&mut self, app: &App) {
        if self
            .filter_cache
            .as_ref()
            .is_none_or(|cache| cache.revision != app.history_rev || cache.filter != self.filter)
        {
            self.filter_cache = Some(HistoryFilterCache {
                filter: self.filter.clone(),
                revision: app.history_rev,
                indices: app.history_filtered_indices(&self.filter),
            });
        }
    }

    pub fn matching_indices<'a>(&'a self, app: &App) -> Cow<'a, [usize]> {
        if let Some(cache) = &self.filter_cache
            && cache.revision == app.history_rev
            && cache.filter == self.filter
        {
            Cow::Borrowed(&cache.indices)
        } else {
            Cow::Owned(app.history_filtered_indices(&self.filter))
        }
    }

    pub(super) fn reset_selection(&mut self) {
        self.cursor = 0;
        self.scroll = 0;
        self.preview_scroll = 0;
    }

    pub(super) fn cancel_clear(&mut self) {
        self.confirm_clear = false;
        self.clear_armed_at = None;
    }
}

#[derive(Debug, Clone)]
pub struct EditorLayoutCache {
    pub width: u16,
    pub revision: u64,
    pub layout: WrappedEditorLayout,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PaletteScreen {
    Root,
    ServiceModel,
    TargetLang,
    Thinking,
    CefrLevel,
    PendingSaves,
}

#[derive(Debug, Clone)]
pub struct CommandPaletteState {
    pub screen: PaletteScreen,
    pub root_cursor: usize,
    pub cursor: usize,
    pub custom_lang: String,
    pub custom_lang_cursor: usize,
}

#[derive(Debug, Clone)]
pub enum Overlay {
    ManualPhrase { input: String, cursor: usize },
    VocabWorkbench,
    History(HistoryOverlayState),
    CardPreview(Box<CardPreviewState>),
    TipPreview(Box<TipPreviewState>),
    CommandPalette(CommandPaletteState),
    Help { scroll: u16 },
    Vocab(Box<VocabModal>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverlayKind {
    ManualPhrase,
    VocabWorkbench,
    History,
    CardPreview,
    TipPreview,
    CommandPalette,
    Help,
    Vocab,
}

impl Overlay {
    pub fn kind(&self) -> OverlayKind {
        match self {
            Self::ManualPhrase { .. } => OverlayKind::ManualPhrase,
            Self::VocabWorkbench => OverlayKind::VocabWorkbench,
            Self::History(_) => OverlayKind::History,
            Self::CardPreview(_) => OverlayKind::CardPreview,
            Self::TipPreview(_) => OverlayKind::TipPreview,
            Self::CommandPalette(_) => OverlayKind::CommandPalette,
            Self::Help { .. } => OverlayKind::Help,
            Self::Vocab(_) => OverlayKind::Vocab,
        }
    }

    pub fn preview_id(&self) -> Option<u64> {
        match self {
            Self::CardPreview(s) => match s.as_ref() {
                CardPreviewState::Loading { preview_id, .. }
                | CardPreviewState::Ready { preview_id, .. }
                | CardPreviewState::Error { preview_id, .. } => Some(*preview_id),
            },
            Self::TipPreview(s) => match s.as_ref() {
                TipPreviewState::Loading { preview_id, .. }
                | TipPreviewState::Ready { preview_id, .. }
                | TipPreviewState::Error { preview_id, .. } => Some(*preview_id),
            },
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastKind {
    Info,
    Success,
    Warning,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastScope {
    Base,
    Overlay(OverlayKind),
    Global,
}

#[derive(Debug, Clone)]
pub struct Toast {
    pub scope: ToastScope,
    pub kind: ToastKind,
    pub text: String,
    pub expires_at: Option<Instant>,
}

pub(super) const TRANSIENT_TOAST_DURATION: Duration = Duration::from_millis(3500);
pub(super) const ERROR_TOAST_DURATION: Duration = Duration::from_millis(5000);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamState {
    Idle,
    Streaming { job_id: u64 },
    Done,
    Cancelled,
    Untranslatable(String),
    Error(String),
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) enum PrefixParser {
    Buffering(String),
    #[default]
    PassThrough,
    Untranslatable(String),
}

pub(super) enum PrefixEnd {
    Text,
    Truncated,
    Rejected(String),
}

impl PrefixParser {
    pub(super) fn marker_reason(text: &str) -> Option<&str> {
        let rest = text.trim_start().strip_prefix(UNTRANSLATABLE_SENTINEL)?;
        (rest.is_empty()
            || rest.starts_with(|ch: char| {
                ch.is_whitespace() || ch.is_alphanumeric() || matches!(ch, ':' | '：' | '(' | '（')
            }))
        .then_some(rest)
    }

    pub(super) fn push(&mut self, chunk: &str, output: &mut String) {
        match self {
            Self::PassThrough => output.push_str(chunk),
            Self::Untranslatable(reason) => {
                let part = if reason.is_empty() {
                    chunk.trim_start()
                } else {
                    chunk
                };
                reason.push_str(&part[..part.floor_char_boundary(2048 - reason.len())]);
            }
            Self::Buffering(buf) => {
                buf.push_str(chunk);
                let trimmed = buf.trim_start();
                if let Some(reason) = Self::marker_reason(trimmed) {
                    if !reason.is_empty() {
                        let reason = reason.trim_start();
                        *self = Self::Untranslatable(
                            reason[..reason.floor_char_boundary(2048)].to_owned(),
                        );
                    }
                } else if trimmed.is_empty() && buf.len() >= 4096 {
                    output.push_str(buf);
                    buf.clear();
                } else if !UNTRANSLATABLE_SENTINEL.starts_with(trimmed) {
                    output.push_str(buf);
                    *self = Self::PassThrough;
                }
            }
        }
    }

    pub(super) fn finish(&mut self, output: &mut String, interrupted: bool) -> PrefixEnd {
        let message = |reason: &str| {
            let reason = reason.trim();
            if reason.is_empty() {
                "Input cannot be translated.".into()
            } else {
                reason.to_owned()
            }
        };
        match std::mem::take(self) {
            Self::PassThrough => PrefixEnd::Text,
            Self::Untranslatable(reason) => PrefixEnd::Rejected(message(&reason)),
            Self::Buffering(buf) => {
                let trimmed = buf.trim_start();
                if let Some(reason) = Self::marker_reason(trimmed) {
                    PrefixEnd::Rejected(message(reason))
                } else if interrupted
                    && !trimmed.is_empty()
                    && UNTRANSLATABLE_SENTINEL.starts_with(trimmed)
                {
                    output.clear();
                    PrefixEnd::Truncated
                } else {
                    output.push_str(&buf);
                    PrefixEnd::Text
                }
            }
        }
    }
}

#[derive(Debug)]
pub struct WorkbenchCardContext {
    pub source_text: String,
    pub translation_text: String,
    pub target_lang: String,
    pub service: Option<String>,
    pub model: Option<String>,
    pub thinking: Option<ThinkingLevel>,
    pub structured_thinking: StructuredThinking,
    pub cefr: CefrLevel,
    pub card_schema: Value,
}

#[derive(Debug)]
pub enum Action {
    StartTranslate {
        job_id: u64,
        req: TranslateRequest,
    },
    StartFollowup {
        job_id: u64,
        req: TranslateRequest,
    },
    StartWorkbenchIndex {
        job_id: u64,
        snapshot_id: u64,
        source_text: String,
        translation_text: String,
        target_lang: String,
        already_shown: Vec<String>,
        existing_source_lang: Option<String>,
        service: Option<String>,
        model: Option<String>,
        thinking: Option<ThinkingLevel>,
        cefr: crate::config::CefrLevel,
        structured_thinking: StructuredThinking,
        bypass_cache: bool,
    },
    FetchWorkbenchCard {
        job_id: u64,
        snapshot_id: u64,
        row_id: u64,
        lemma: String,
        preview_gloss: String,
        source_lang: String,
        context: Arc<WorkbenchCardContext>,
        new_lemma: bool,
        existing_senses: Vec<(String, String, String)>,
        bypass_cache: bool,
    },
    MatchWorkbenchRows {
        snapshot_id: u64,
        match_gen: u64,
        source_lang: String,
        rows: Vec<(u64, String)>,
    },
    SaveWorkbenchRow {
        job_id: u64,
        snapshot_id: u64,
        row_id: u64,
        idempotency_key: String,
        req: CreateEntryRequest,
    },
    StartCardPreview {
        job_id: u64,
        structured_thinking: StructuredThinking,
        expression: String,
        preview_gloss: Option<String>,
        source_text: String,
        translation_text: String,
        target_lang: String,
        service: Option<String>,
        model: Option<String>,
        thinking: Option<ThinkingLevel>,
        cefr: crate::config::CefrLevel,
        card_schema: Value,
    },
    StartDistillTip {
        job_id: u64,
        word_entry: Option<Box<EntryDetail>>,
        question: String,
        reply: String,
        source_text: String,
        target_lang: String,
        service: Option<String>,
        model: Option<String>,
        thinking: Option<ThinkingLevel>,
        tip_schema: Value,
    },
    GenerateTipFallback {
        job_id: u64,
        req: TranslateRequest,
    },
    SaveEntry {
        job_id: u64,
        idempotency_key: String,
        req: CreateEntryRequest,
    },
    SaveTipAttach {
        job_id: u64,
        idempotency_key: String,
        entry_id: String,
        req: AttachTipRequest,
    },
    UpsertHistory {
        seq: u64,
        entry: HistoryEntry,
        max_entries: usize,
    },
    DeleteHistory {
        seq: u64,
        id: String,
        max_entries: usize,
    },
    ClearHistory {
        seq: u64,
    },
    CancelJob(u64),
    WriteClipboard {
        op_id: u64,
        text: String,
        quit_after: bool,
    },
    RefreshMetadata {
        meta_gen: u64,
    },
    WriteOutputAndQuit {
        path: PathBuf,
        text: String,
    },
    Vocab(Box<VocabRequest>),
    Quit,
}

#[derive(Debug)]
pub struct CardPreviewResult {
    pub parsed: crate::schemas::ParsedCardResult,
    pub matches: Vec<MatchHit>,
    pub existing_senses: Vec<(String, String, String)>,
    pub source_lang: String,
}

pub type WorkbenchMatchResult = (u64, Result<Option<EntryDetail>, ()>);

#[derive(Debug)]
pub enum AppEvent {
    Vocab(Box<VocabResponse>),
    KonyacHealth {
        meta_gen: u64,
        result: Result<HealthResponse, String>,
    },
    VocabdSnapshot {
        meta_gen: u64,
        health: Result<VocabdHealth, String>,
        schema: Option<Result<SchemaManifest, String>>,
    },
    TranslateChunk {
        job_id: u64,
        chunk: String,
    },
    TranslateDone {
        job_id: u64,
    },
    TranslateUntranslatable {
        job_id: u64,
        message: String,
    },
    TranslateError {
        job_id: u64,
        error: String,
    },
    FollowupChunk {
        job_id: u64,
        chunk: String,
    },
    FollowupDone {
        job_id: u64,
    },
    FollowupError {
        job_id: u64,
        error: String,
    },
    WorkbenchIndexLoaded {
        job_id: u64,
        snapshot_id: u64,
        result: Result<WorkbenchIndexOutput, String>,
    },
    WorkbenchCardLoaded {
        job_id: u64,
        snapshot_id: u64,
        row_id: u64,
        result: Result<ParsedCardResult, String>,
    },
    WorkbenchMatchesLoaded {
        snapshot_id: u64,
        match_gen: u64,
        results: Vec<WorkbenchMatchResult>,
    },
    WorkbenchRowSaved {
        job_id: u64,
        snapshot_id: u64,
        row_id: u64,
        result: Result<SavedEntryResponse, VocabClientError>,
    },
    HistoryLoaded {
        result: Result<Vec<HistoryEntry>, String>,
    },
    HistorySynced {
        seq: u64,
        entries: Vec<HistoryEntry>,
    },
    HistoryCleared {
        seq: u64,
    },
    HistoryError {
        seq: u64,
        error: String,
    },
    CardPreviewLoaded {
        job_id: u64,
        result: Result<CardPreviewResult, String>,
    },
    TipDistilled {
        job_id: u64,
        result: Result<(ExtractTipOutput, Vec<TipAttachTarget>, String, bool), String>,
    },
    TipFallbackGenerated {
        job_id: u64,
        result: Result<VocabCardOutput, String>,
    },
    EntrySaved {
        job_id: u64,
        result: Result<SavedEntryResponse, VocabClientError>,
    },
    TipSaved {
        job_id: u64,
        result: Result<SavedTipResponse, VocabClientError>,
    },
    ClipboardWritten {
        op_id: u64,
        quit_after: bool,
        result: Result<(), String>,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum FollowupOrigin {
    #[default]
    Translate,
    Wordbook {
        entry_id: String,
        lemma: String,
    },
    Review {
        entry_id: String,
        lemma: String,
    },
}

#[derive(Default)]
pub struct WordFollowup {
    pub entry: Option<EntryDetail>,
    pub session: FollowupSession,
}

pub struct FollowupSession {
    pub editor_cache: Option<EditorLayoutCache>,
    pub input: String,
    pub cursor: usize,
    pub draft_gen: u64,
    pub turns: Vec<FollowupTurn>,
    pub turn_ranges: Vec<(usize, usize)>,
    pub follow_tail: bool,
    pub scroll: u16,
    pub max_scroll: u16,
    pub viewport_height: u16,
    pub selected: usize,
    pub active_job: Option<u64>,
    pub base_translation: Option<String>,
}

impl Default for FollowupSession {
    fn default() -> Self {
        Self {
            editor_cache: None,
            input: String::new(),
            cursor: 0,
            draft_gen: 1,
            turns: Vec::new(),
            turn_ranges: Vec::new(),
            follow_tail: true,
            scroll: 0,
            max_scroll: 0,
            viewport_height: 16,
            selected: 0,
            active_job: None,
            base_translation: None,
        }
    }
}

pub const COMMON_LANGS: &[&str] = &["zh-CN", "zh-TW", "en", "ja", "ko", "fr", "de", "es"];
