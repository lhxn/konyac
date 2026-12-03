use crate::client::vocabd::{
    AttachTipRequest, DueCard, DueReviewsResponse, EntryDetail, EntryListResponse, EntryStatus,
    EntrySummary, EntryTip, LanguagePairSummary, ListEntriesParams, PatchEntryRequest, PatchField,
    PatchSenseOp, PatchTipRequest, ReviewRating, SubmitReviewRequest, TipSource, VocabClientError,
    VocabdClient, VocabdHealth,
};
use crate::keymap::KeySpec;
use crate::schemas::{EntryKind, TipKind};
use crossterm::event::KeyEvent;
use std::time::{Duration, Instant};
use unicode_segmentation::UnicodeSegmentation;
use uuid::Uuid;

#[derive(Debug, Default, Clone)]
pub struct TextInput {
    pub value: String,
    pub cursor: usize,
}

impl From<String> for TextInput {
    fn from(value: String) -> Self {
        Self {
            cursor: value.graphemes(true).count(),
            value,
        }
    }
}

impl TextInput {
    pub fn edit(&mut self, spec: KeySpec, key: KeyEvent) -> bool {
        crate::app::edit_single_line(&mut self.value, &mut self.cursor, spec, key)
    }

    pub fn insert(&mut self, text: &str) {
        let text: String = text
            .chars()
            .filter_map(|c| match c {
                '\n' | '\r' | '\t' => Some(' '),
                c if c.is_control() => None,
                c => Some(c),
            })
            .collect();
        self.cursor = crate::app::insert_at_grapheme(&mut self.value, self.cursor, &text);
    }
}

#[derive(Debug, Clone)]
pub struct EntryForm {
    pub fields: [TextInput; 3],
    pub selected: usize,
}

#[derive(Debug, Clone)]
pub enum VocabModal {
    ConfirmDeleteEntry {
        entry: EntryDetail,
    },
    ConfirmDeleteSense {
        entry: EntryDetail,
        selected: usize,
    },
    ConfirmDeleteTip {
        entry: EntryDetail,
        tip: EntryTip,
    },
    EditEntry {
        entry: EntryDetail,
        form: EntryForm,
    },
    TipForm {
        entry: EntryDetail,
        tip: Option<EntryTip>,
        form: EntryForm,
    },
}

impl VocabModal {
    pub fn form_mut(&mut self) -> Option<&mut EntryForm> {
        match self {
            Self::EditEntry { form, .. } | Self::TipForm { form, .. } => Some(form),
            _ => None,
        }
    }

    pub fn edit_entry(entry: EntryDetail) -> Self {
        let form = EntryForm {
            fields: [
                entry.phonetic.clone().unwrap_or_default().into(),
                entry.forms.join(", ").into(),
                entry.tags.join(", ").into(),
            ],
            selected: 0,
        };
        Self::EditEntry { entry, form }
    }

    pub fn tip_form(entry: EntryDetail, tip: Option<EntryTip>) -> Self {
        let form = EntryForm {
            fields: [
                tip.as_ref()
                    .map_or(TipKind::Note, |tip| tip.kind.clone())
                    .as_str()
                    .to_owned()
                    .into(),
                tip.as_ref()
                    .and_then(|tip| tip.title.clone())
                    .unwrap_or_default()
                    .into(),
                tip.as_ref()
                    .map(|tip| tip.content.clone())
                    .unwrap_or_default()
                    .into(),
            ],
            selected: 0,
        };
        Self::TipForm { entry, tip, form }
    }

    pub fn mutation(&self) -> Result<Mutation, &'static str> {
        Ok(match self {
            Self::ConfirmDeleteEntry { entry } => {
                Mutation::DeleteEntry(entry.id.clone(), entry.revision)
            }
            Self::ConfirmDeleteSense { entry, selected } => Mutation::PatchEntry(
                entry.id.clone(),
                PatchEntryRequest {
                    senses: vec![PatchSenseOp::Delete {
                        sense_id: entry.senses[*selected].id.clone(),
                    }],
                    ..entry_patch(entry.revision)
                },
            ),
            Self::ConfirmDeleteTip { entry, tip } => {
                Mutation::DeleteTip(entry.id.clone(), tip.id.clone(), entry.revision)
            }
            Self::EditEntry { entry, form } => {
                let [phonetic, forms, tags] = &form.fields;
                let comma_list = |text: &TextInput| {
                    text.value
                        .split(',')
                        .map(str::trim)
                        .filter(|part| !part.is_empty())
                        .map(str::to_owned)
                        .collect()
                };
                Mutation::PatchEntry(
                    entry.id.clone(),
                    PatchEntryRequest {
                        phonetic: if phonetic.value == entry.phonetic.as_deref().unwrap_or_default()
                        {
                            PatchField::Omitted
                        } else {
                            nullable(&phonetic.value)
                        },
                        forms: (forms.value != entry.forms.join(", ")).then(|| comma_list(forms)),
                        tags: (tags.value != entry.tags.join(", ")).then(|| comma_list(tags)),
                        ..entry_patch(entry.revision)
                    },
                )
            }
            Self::TipForm { entry, tip, form } => {
                let [kind, title, content] = &form.fields;
                let kind = match kind.value.trim() {
                    "mnemonic" => TipKind::Mnemonic,
                    "etymology" => TipKind::Etymology,
                    "contrast" => TipKind::Contrast,
                    "usage" => TipKind::Usage,
                    "note" => TipKind::Note,
                    _ => {
                        return Err(
                            "Tip kind must be mnemonic, etymology, contrast, usage, or note",
                        );
                    }
                };
                let content = content.value.trim();
                if content.is_empty() {
                    return Err("Enter tip content");
                }
                match tip {
                    Some(tip) => Mutation::PatchTip(
                        entry.id.clone(),
                        tip.id.clone(),
                        PatchTipRequest {
                            expected_revision: entry.revision,
                            kind: Some(kind),
                            title: nullable(&title.value),
                            content: Some(content.to_owned()),
                            sense_id: PatchField::Omitted,
                        },
                    ),
                    None => Mutation::AddTip {
                        entry_id: entry.id.clone(),
                        key: Uuid::now_v7().to_string(),
                        request: AttachTipRequest {
                            sense_id: None,
                            kind: kind.as_str().to_owned(),
                            title: Some(title.value.trim().to_owned()).filter(|s| !s.is_empty()),
                            content: content.to_owned(),
                            source: TipSource::Manual.as_str().to_owned(),
                        },
                    },
                }
            }
        })
    }
}

fn nullable(value: &str) -> PatchField<String> {
    let value = value.trim();
    if value.is_empty() {
        PatchField::Null
    } else {
        PatchField::Value(value.to_owned())
    }
}

fn entry_patch(expected_revision: u64) -> PatchEntryRequest {
    PatchEntryRequest {
        expected_revision,
        status: None,
        kind: None,
        phonetic: PatchField::Omitted,
        forms: None,
        tags: None,
        senses: Vec::new(),
    }
}

#[derive(Debug, Clone)]
pub enum Mutation {
    PatchEntry(String, PatchEntryRequest),
    DeleteEntry(String, u64),
    PatchTip(String, String, PatchTipRequest),
    DeleteTip(String, String, u64),
    AddTip {
        entry_id: String,
        key: String,
        request: AttachTipRequest,
    },
}

impl Mutation {
    pub fn toggle_status(entry: &EntryDetail, status: EntryStatus) -> Self {
        Self::PatchEntry(
            entry.id.clone(),
            PatchEntryRequest {
                status: Some(if entry.status == status.as_str() {
                    EntryStatus::Learning
                } else {
                    status
                }),
                ..entry_patch(entry.revision)
            },
        )
    }

    async fn run(self, client: &VocabdClient) -> Result<(), VocabClientError> {
        match self {
            Self::PatchEntry(id, req) => client.patch_entry(&id, &req).await.map(drop),
            Self::DeleteEntry(id, rev) => client.delete_entry(&id, Some(rev)).await,
            Self::PatchTip(id, tip, req) => client.patch_tip(&id, &tip, &req).await.map(drop),
            Self::DeleteTip(id, tip, rev) => client.delete_tip(&id, &tip, rev).await.map(drop),
            Self::AddTip {
                entry_id,
                key,
                request,
            } => client.attach_tip(&entry_id, &key, &request).await.map(drop),
        }
    }
}

#[derive(Debug, Clone)]
pub struct InFlight {
    pub key: String,
    pub request: SubmitReviewRequest,
}

#[derive(Debug, Default)]
pub enum ReviewUiState {
    #[default]
    Empty,
    Hidden,
    Revealed,
    Submitting(InFlight),
    FailedRetry(InFlight, String),
}

#[derive(Debug)]
pub enum Request {
    Entries(u64, ListEntriesParams),
    Detail(u64, String),
    Due(u64, Option<String>, Option<String>),
    Mutate(Mutation),
    Rate(InFlight),
}

#[derive(Debug)]
pub enum Response {
    Entries(u64, Result<EntryListResponse, VocabClientError>),
    Detail(u64, Result<Box<EntryDetail>, VocabClientError>),
    Due(u64, Result<DueReviewsResponse, VocabClientError>),
    Mutated(Result<(), VocabClientError>),
    Rated(String, Result<(), VocabClientError>),
}

impl Request {
    pub async fn run(self, client: &VocabdClient) -> Response {
        match self {
            Self::Entries(generation, params) => {
                Response::Entries(generation, client.list_entries(&params).await)
            }
            Self::Detail(generation, id) => {
                Response::Detail(generation, client.get_entry(&id).await.map(Box::new))
            }
            Self::Due(generation, source, target) => Response::Due(
                generation,
                client
                    .get_due_reviews(50, source.as_deref(), target.as_deref())
                    .await,
            ),
            Self::Mutate(mutation) => Response::Mutated(mutation.run(client).await),
            Self::Rate(flight) => {
                let result = client
                    .submit_review(&flight.key, &flight.request)
                    .await
                    .map(drop);
                Response::Rated(flight.key, result)
            }
        }
    }
}

pub fn conflict_or_missing(error: &VocabClientError) -> bool {
    matches!(
        error,
        VocabClientError::Conflict(_)
            | VocabClientError::HttpStatus {
                status: reqwest::StatusCode::NOT_FOUND,
                ..
            }
    )
}

pub fn retryable(error: &VocabClientError) -> bool {
    match error {
        VocabClientError::Offline(_) | VocabClientError::AmbiguousWrite(_) => true,
        VocabClientError::HttpStatus { status, .. } => {
            status.is_server_error()
                || matches!(
                    *status,
                    reqwest::StatusCode::REQUEST_TIMEOUT | reqwest::StatusCode::TOO_MANY_REQUESTS
                )
        }
        _ => false,
    }
}

#[derive(Debug, Default)]
pub struct VocabState {
    pub visited: bool,
    pub supported: bool,
    pub pending_mutation: Option<Mutation>,
    pub retry_mutation: Option<Mutation>,
    pub search: TextInput,
    pub search_focused: bool,
    pub search_deadline: Option<Instant>,
    pub source_lang_filter: Option<String>,
    pub target_lang_filter: Option<String>,
    pub language_pairs: Vec<LanguagePairSummary>,
    scope_initialized: bool,
    pub status: Option<EntryStatus>,
    pub kind: Option<EntryKind>,
    pub entries_gen: u64,
    pub detail_gen: u64,
    pub detail_loading: bool,
    pub due_gen: u64,
    pub entries_loading: bool,
    pub due_loading: bool,
    pub entries: Vec<EntrySummary>,
    pub selected: usize,
    pub selected_detail: Option<EntryDetail>,
    pub select_after_refresh: Option<String>,
    pub selected_tip_index: usize,
    pub detail_scroll: u16,
    pub detail_max_scroll: u16,
    pub detail_height: u16,
    pub total_entries: u64,
    pub next_cursor: Option<String>,
    cursors: Vec<String>,
    pub due: Option<DueCard>,
    pub due_count: u32,
    pub review: ReviewUiState,
    pub review_scroll: u16,
    pub review_height: u16,
    pub review_max_scroll: u16,
}

impl VocabState {
    pub fn new(visited: bool) -> Self {
        Self {
            visited,
            ..Self::default()
        }
    }

    pub fn apply_health(&mut self, health: &VocabdHealth) {
        self.language_pairs.clone_from(&health.language_pairs);
        if !self.scope_initialized
            && let Some(pair) = self.language_pairs.first()
        {
            self.source_lang_filter = Some(pair.source_lang.clone());
            self.target_lang_filter = Some(pair.target_lang.clone());
            self.scope_initialized = true;
            self.reset_page();
        }
    }

    pub fn cycle_language(&mut self, source: bool) -> bool {
        if matches!(
            self.review,
            ReviewUiState::Submitting(_) | ReviewUiState::FailedRetry(..)
        ) {
            return false;
        }
        let values = |source, source_filter: Option<&str>| {
            let mut options = Vec::new();
            for pair in &self.language_pairs {
                let value = if source {
                    &pair.source_lang
                } else {
                    if source_filter.is_some_and(|lang| lang != pair.source_lang) {
                        continue;
                    }
                    &pair.target_lang
                };
                if !options.contains(value) {
                    options.push(value.clone());
                }
            }
            options
        };
        if source {
            self.source_lang_filter = cycle(self.source_lang_filter.take(), values(true, None));
            if self.target_lang_filter.as_ref().is_some_and(|lang| {
                !values(false, self.source_lang_filter.as_deref()).contains(lang)
            }) {
                self.target_lang_filter = None;
            }
        } else {
            self.target_lang_filter = cycle(
                self.target_lang_filter.take(),
                values(false, self.source_lang_filter.as_deref()),
            );
        }
        self.scope_initialized = true;
        self.reset_page();
        self.clear_review();
        true
    }

    pub fn page(&self) -> usize {
        self.cursors.len() + 1
    }

    fn clear_list_selection(&mut self) {
        self.selected = 0;
        self.entries.clear();
        self.next_cursor = None;
        self.entries_gen += 1;
        self.clear_detail();
    }

    pub fn reset_page(&mut self) {
        self.cursors.clear();
        self.total_entries = 0;
        self.select_after_refresh = None;
        self.clear_list_selection();
    }

    pub fn search_changed(&mut self) {
        self.search_deadline = Some(Instant::now() + Duration::from_millis(60));
        self.entries_gen += 1;
        self.entries_loading = false;
        self.reset_page();
    }

    pub fn change_page(&mut self, forward: bool) -> Option<Request> {
        if self.entries_loading {
            return None;
        }
        if forward {
            self.cursors.push(self.next_cursor.take()?);
        } else {
            self.cursors.pop()?;
        }
        self.select_after_refresh = None;
        self.clear_list_selection();
        Some(self.load_entries())
    }

    pub fn load_entries(&mut self) -> Request {
        self.search_deadline = None;
        self.entries_gen += 1;
        self.entries_loading = true;
        let q = self.search.value.trim();
        Request::Entries(
            self.entries_gen,
            ListEntriesParams {
                q: (!q.is_empty()).then(|| q.to_owned()),
                status: self.status,
                kind: self.kind.clone(),
                source_lang: self.source_lang_filter.clone(),
                target_lang: self.target_lang_filter.clone(),
                limit: Some(30),
                cursor: self.cursors.last().cloned(),
                include_total: Some(self.cursors.is_empty()),
            },
        )
    }

    pub fn apply_entries(&mut self, list: EntryListResponse) -> Option<Request> {
        let previous_id = self.entries.get(self.selected).map(|entry| &entry.id);
        let preferred_id = self.select_after_refresh.take();
        let selected = preferred_id
            .as_ref()
            .or(previous_id)
            .and_then(|id| list.items.iter().position(|entry| &entry.id == id));
        if selected.is_none() && preferred_id.is_some() && !self.cursors.is_empty() {
            // Updating a tip can move the selected entry to the first page.
            self.reset_page();
            self.select_after_refresh = preferred_id;
            return Some(self.load_entries());
        }
        self.selected =
            selected.unwrap_or_else(|| self.selected.min(list.items.len().saturating_sub(1)));
        let selection_unchanged = previous_id.is_some()
            && list.items.get(self.selected).map(|entry| &entry.id) == previous_id;
        self.entries = list.items;
        self.next_cursor = list.next_cursor;
        if self.cursors.is_empty() {
            self.total_entries = list.total_count;
        }
        self.entries_gen += 1;
        if selection_unchanged && (self.detail_loading || self.selected_detail.is_some()) {
            None
        } else {
            self.load_detail()
        }
    }

    pub fn clear_detail(&mut self) {
        self.detail_gen += 1;
        self.detail_loading = false;
        self.selected_detail = None;
        self.selected_tip_index = 0;
        self.detail_scroll = 0;
        self.detail_max_scroll = 0;
    }

    pub fn load_detail(&mut self) -> Option<Request> {
        let id = self
            .entries
            .get(self.selected)
            .map(|entry| entry.id.clone());
        if !self
            .selected_detail
            .as_ref()
            .is_some_and(|entry| Some(&entry.id) == id.as_ref())
        {
            self.clear_detail();
        }
        self.detail_gen += 1;
        self.detail_loading = id.is_some();
        id.map(|id| Request::Detail(self.detail_gen, id))
    }

    pub fn apply_detail(&mut self, entry: EntryDetail) {
        let selected_tip = self
            .selected_detail
            .as_ref()
            .and_then(|old| old.tips.get(self.selected_tip_index))
            .and_then(|old| entry.tips.iter().position(|tip| tip.id == old.id));
        self.selected_tip_index = selected_tip.unwrap_or_else(|| {
            self.selected_tip_index
                .min(entry.tips.len().saturating_sub(1))
        });
        self.detail_loading = false;
        self.selected_detail = Some(entry);
        self.detail_gen += 1;
    }

    pub fn load_due(&mut self) -> Request {
        self.due_gen += 1;
        self.due_loading = true;
        Request::Due(
            self.due_gen,
            self.source_lang_filter.clone(),
            self.target_lang_filter.clone(),
        )
    }

    pub fn apply_due(&mut self, due: DueReviewsResponse) {
        self.due_count = due.total_due;
        if matches!(
            self.review,
            ReviewUiState::Submitting(_) | ReviewUiState::FailedRetry(..)
        ) {
            return;
        }
        let current_id = self.due.as_ref().map(|card| card.entry.id.as_str());
        let mut cards = due.items;
        let same = cards
            .iter()
            .position(|card| Some(card.entry.id.as_str()) == current_id);
        if same.is_none() {
            self.clear_review();
        }
        self.due = match same {
            Some(index) => Some(cards.swap_remove(index)),
            None => cards.into_iter().next(),
        };
        if self.due.is_some() && matches!(self.review, ReviewUiState::Empty) {
            self.review = ReviewUiState::Hidden;
        }
        self.due_gen += 1;
    }

    pub fn clear_review(&mut self) {
        self.due_gen += 1;
        self.due = None;
        self.due_count = 0;
        self.review = ReviewUiState::Empty;
        self.review_scroll = 0;
        self.review_max_scroll = 0;
    }

    pub fn rate(&mut self, rating: ReviewRating) -> Option<Request> {
        if self.due_loading || !matches!(self.review, ReviewUiState::Revealed) {
            return None;
        }
        let card = self.due.as_ref()?;
        let flight = InFlight {
            key: Uuid::now_v7().to_string(),
            request: SubmitReviewRequest {
                entry_id: card.entry.id.clone(),
                expected_revision: card.entry.revision,
                rating,
                as_of: None,
            },
        };
        self.review = ReviewUiState::Submitting(flight.clone());
        Some(Request::Rate(flight))
    }

    pub fn retry_rating(&mut self) -> Option<Request> {
        let ReviewUiState::FailedRetry(flight, _) = &self.review else {
            return None;
        };
        let flight = flight.clone();
        self.review = ReviewUiState::Submitting(flight.clone());
        Some(Request::Rate(flight))
    }
}

pub fn cycle<T: PartialEq>(current: Option<T>, values: impl IntoIterator<Item = T>) -> Option<T> {
    let mut values = values.into_iter();
    match current {
        None => values.next(),
        Some(current) => {
            values.find(|value| value == &current)?;
            values.next()
        }
    }
}
