mod events;
mod followup;
mod input;
mod translate;
pub mod types;
mod vocab;
mod workbench;

#[cfg(test)]
mod tests;

pub use crate::schemas::{StructuredTarget, normalize_lemma};
pub(crate) use input::{edit_single_line, insert_at_grapheme};
pub use types::*;
pub use workbench::{
    add_workbench_card_context, build_card_preview_request, build_create_entry_request,
    build_distill_tip_request, finish_distill_tip, merge_trusted_extra,
};

use crate::cli::{Cli, InitialCapture};
use crate::client::konyac::{ServiceInfo, ThinkingLevel};
use crate::client::vocabd::EntryDetail;
use crate::config::TuiConfig;
use crate::editor_layout::WrappedEditorLayout;
use crate::history::HistoryEntry;
use crate::keymap::{KeySpec, Scope};
use crate::schemas::SchemaManifest;
use crate::ui::state::LayoutMetrics;
use crate::vocab::{ReviewUiState, VocabState};
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;
use unicode_segmentation::UnicodeSegmentation;

pub struct App {
    pub config: TuiConfig,
    pub output_file: Option<PathBuf>,
    pub popup_mode: bool,
    pub mode: Mode,
    pub pending_g: bool,
    pub view: View,
    pub standalone_vocab_mode: bool,
    pub vocab: VocabState,
    pub followup_origin: FollowupOrigin,
    pub word_followup: WordFollowup,
    pub overlay: Option<Overlay>,
    pub(super) dispatching_overlay: Option<OverlayKind>,
    // Ignore repeats of the shortcut that opened the current text field.
    pub(super) text_entry_key: Option<KeySpec>,
    pub workbench_wide: bool,
    pub kitty_enhanced: bool,
    pub spinner_tick: usize,

    // Runtime daemon metadata
    pub meta_gen: u64,
    pub konyac_meta_gen: u64,
    pub konyac_online: bool,
    pub konyac_status_msg: Option<String>,
    pub services: Vec<ServiceInfo>,
    pub daemon_default_target_lang: String,
    pub explicit_target_lang: Option<String>,
    pub explicit_service: Option<String>,
    pub explicit_model: Option<String>,
    pub explicit_thinking: Option<ThinkingLevel>,

    pub vocabd_meta_gen: u64,
    pub vocabd_online: bool,
    pub vocabd_writable: bool,
    pub vocabd_due_count: Option<u32>,
    pub vocabd_status_msg: Option<String>,
    pub schema_manifest: SchemaManifest,
    pub vocab_writes_blocked_reason: Option<String>,

    // Request context
    pub context_label: Option<String>,
    pub trusted_extra: Option<String>,

    // Source & Translate state
    pub source_text: String,
    pub source_cursor: usize,
    pub source_gen: u64,
    pub source_scroll: u16,
    pub source_max_scroll: u16,
    pub preferred_cursor_col: Option<usize>,
    pub input_inner_width: u16,
    pub help_viewport_height: u16,
    pub card_preview_viewport_height: u16,
    pub tip_preview_viewport_height: u16,
    pub tip_edit_content_width: u16,
    pub workbench_detail_viewport_height: u16,
    pub history_preview_viewport_height: u16,
    pub history_wide: bool,
    pub help_max_scroll: u16,

    pub translated_source: String,
    pub translated_source_gen: u64,
    pub translated_target_lang: String,
    pub translation_text: String,
    pub translation_stream: StreamState,
    pub(super) translate_prefix: PrefixParser,
    pub output_scroll: u16,
    pub output_max_scroll: u16,
    pub output_viewport_height: u16,
    pub latest_snapshot: Option<TranslationSnapshot>,

    // Paginated Vocab Workbench cache + sequential save queue
    pub workbench_cache: Option<VocabWorkbenchState>,
    pub(super) workbench_card_context: Option<Arc<WorkbenchCardContext>>,
    pub pending_save_after_load: HashMap<(u64, u64), (SchemaManifest, String)>,
    pub save_queue: VecDeque<SaveQueueItem>,
    pub in_flight_wb_save: Option<InFlightWbSave>,
    pub blocked_wb_saves: Vec<BlockedWbSave>,

    // Persistent Translation History
    pub history: Vec<HistoryEntry>,
    pub acknowledged_history: Vec<HistoryEntry>,
    pub active_history_id: Option<String>,
    pub pending_history_ops: VecDeque<PendingHistoryOp>,
    pub(super) history_seq: u64,
    pub(super) history_rev: u64,

    // Pure domain revision counters for UI cache invalidation
    pub translation_rev: u64,
    pub workbench_rev: u64,
    pub editor_source_cache: Option<EditorLayoutCache>,

    pub translate_followup: FollowupSession,

    // Preview / Save / Clipboard bookkeeping
    pub active_sheet_job: Option<u64>,
    pub tip_needs_explicit_choice: bool,
    pub pending_save: Option<PendingSave>,
    pub pending_copy_quit_op: Option<u64>,
    pub pending_copy_quit_text: Option<String>,
    pub(super) next_job_id: u64,
    pub(super) next_preview_id: u64,

    pub toast: Option<Toast>,
}

impl App {
    pub fn followup_session(&self) -> &FollowupSession {
        match self.followup_origin {
            FollowupOrigin::Translate => &self.translate_followup,
            _ => &self.word_followup.session,
        }
    }

    pub fn followup_session_mut(&mut self) -> &mut FollowupSession {
        match self.followup_origin {
            FollowupOrigin::Translate => &mut self.translate_followup,
            _ => &mut self.word_followup.session,
        }
    }

    pub fn word_followup_entry(&self) -> Option<&EntryDetail> {
        if self.followup_origin == FollowupOrigin::Translate {
            None
        } else {
            self.word_followup.entry.as_ref()
        }
    }

    pub fn new(cli: &Cli, config: TuiConfig, capture: InitialCapture) -> Self {
        let initial_mode = if capture.auto_translate || cli.standalone_vocab_mode() {
            Mode::Normal
        } else {
            Mode::Insert
        };
        let source_cursor = capture.text.graphemes(true).count();
        let trusted_extra =
            merge_trusted_extra(config.default_extra.as_deref(), cli.extra.as_deref());
        let toast = capture.warnings.first().map(|w| Toast {
            scope: ToastScope::Base,
            kind: ToastKind::Warning,
            text: w.clone(),
            expires_at: Some(Instant::now() + ERROR_TOAST_DURATION),
        });

        let initial_effective_target = cli.target_lang.clone().unwrap_or_else(|| "zh-CN".into());

        Self {
            config,
            output_file: cli.output_file.clone(),
            popup_mode: capture.popup_mode,
            mode: initial_mode,
            pending_g: false,
            view: if cli.vocab {
                View::Wordbook
            } else if cli.review {
                View::Review
            } else {
                View::Translate
            },
            standalone_vocab_mode: cli.standalone_vocab_mode(),
            vocab: VocabState::new(cli.standalone_vocab_mode()),
            followup_origin: FollowupOrigin::Translate,
            word_followup: WordFollowup::default(),
            translate_followup: FollowupSession::default(),
            overlay: None,
            dispatching_overlay: None,
            text_entry_key: None,
            workbench_wide: false,
            kitty_enhanced: false,
            spinner_tick: 0,
            meta_gen: 1,
            konyac_meta_gen: 0,
            konyac_online: false,
            konyac_status_msg: Some("Connecting...".into()),
            services: Vec::new(),
            daemon_default_target_lang: "zh-CN".into(),
            explicit_target_lang: cli.target_lang.clone(),
            explicit_service: cli.service.clone(),
            explicit_model: cli.model.clone(),
            explicit_thinking: cli.thinking,
            vocabd_meta_gen: 0,
            vocabd_online: false,
            vocabd_writable: false,
            vocabd_due_count: None,
            vocabd_status_msg: None,
            schema_manifest: SchemaManifest::bundled(),
            vocab_writes_blocked_reason: None,
            context_label: cli.context.clone(),
            trusted_extra,
            source_text: capture.text,
            source_cursor,
            source_gen: 1,
            source_scroll: 0,
            source_max_scroll: 0,
            preferred_cursor_col: None,
            input_inner_width: 60,
            help_viewport_height: 10,
            card_preview_viewport_height: 8,
            tip_preview_viewport_height: 8,
            tip_edit_content_width: 60,
            workbench_detail_viewport_height: 8,
            history_preview_viewport_height: 8,
            history_wide: false,
            help_max_scroll: 0,
            translated_source: String::new(),
            translated_source_gen: 0,
            translated_target_lang: initial_effective_target,
            translation_text: String::new(),
            translation_stream: StreamState::Idle,
            translate_prefix: PrefixParser::PassThrough,
            output_scroll: 0,
            output_max_scroll: 0,
            output_viewport_height: 16,
            latest_snapshot: None,
            workbench_cache: None,
            workbench_card_context: None,
            pending_save_after_load: HashMap::new(),
            save_queue: VecDeque::new(),
            in_flight_wb_save: None,
            blocked_wb_saves: Vec::new(),
            history: Vec::new(),
            acknowledged_history: Vec::new(),
            active_history_id: None,
            pending_history_ops: VecDeque::new(),
            history_seq: 0,
            history_rev: 0,
            translation_rev: 0,
            workbench_rev: 0,
            editor_source_cache: None,
            active_sheet_job: None,
            tip_needs_explicit_choice: false,
            pending_save: None,
            pending_copy_quit_op: None,
            pending_copy_quit_text: None,
            next_job_id: 1,
            next_preview_id: 1,
            toast,
        }
    }

    /// Only the session processing an event owns the history worker's state.
    /// Keep per-translation IDs and overlay cursors with their respective sessions.
    pub fn swap_shared_history(&mut self, other: &mut Self) {
        use std::mem::swap;
        swap(&mut self.history, &mut other.history);
        swap(
            &mut self.acknowledged_history,
            &mut other.acknowledged_history,
        );
        swap(
            &mut self.pending_history_ops,
            &mut other.pending_history_ops,
        );
        swap(&mut self.history_seq, &mut other.history_seq);
        swap(&mut self.history_rev, &mut other.history_rev);
        other.clamp_history_overlay_cursor();
    }

    pub fn effective_target_lang(&self) -> &str {
        self.explicit_target_lang
            .as_deref()
            .unwrap_or(&self.daemon_default_target_lang)
    }

    pub fn effective_service(&self) -> Option<&str> {
        self.explicit_service
            .as_deref()
            .or_else(|| self.services.first().map(|s| s.name.as_str()))
    }

    pub fn effective_model(&self) -> Option<&str> {
        if let Some(m) = self.explicit_model.as_deref() {
            return Some(m);
        }
        let svc_name = self.effective_service()?;
        self.services
            .iter()
            .find(|s| s.name == svc_name)
            .and_then(|s| s.models.first().map(String::as_str))
    }

    pub fn alloc_job_id(&mut self) -> u64 {
        let id = self.next_job_id;
        self.next_job_id += 1;
        id
    }

    pub fn alloc_preview_id(&mut self) -> u64 {
        let id = self.next_preview_id;
        self.next_preview_id += 1;
        id
    }

    pub fn begin_metadata_refresh(&mut self) -> u64 {
        self.meta_gen += 1;
        // Invalidate write readiness immediately while handshake is re-verified.
        self.vocabd_writable = false;
        self.vocab_writes_blocked_reason = None;
        self.meta_gen
    }

    pub fn has_active_spinner(&self) -> bool {
        matches!(self.vocab.review, ReviewUiState::Submitting(_))
            || self.vocab.pending_mutation.is_some()
            || self.active_translate_job().is_some()
            || self.followup_session().active_job.is_some()
            || self.in_flight_wb_save.is_some()
            || self.pending_save.is_some()
            || self.workbench_is_loading()
            || matches!(
                &self.overlay,
                Some(Overlay::CardPreview(s)) if matches!(s.as_ref(), CardPreviewState::Loading { .. })
            )
            || matches!(
                &self.overlay,
                Some(Overlay::TipPreview(s)) if matches!(s.as_ref(), TipPreviewState::Loading { .. })
            )
    }

    pub fn has_topbar_spinner(&self) -> bool {
        self.in_flight_wb_save.is_some()
            || self.pending_save.is_some()
            || (!matches!(self.overlay, Some(Overlay::VocabWorkbench))
                && self.workbench_cache.as_ref().is_some_and(|wb| {
                    let strip_shows_page_spinner = self.view == View::Translate
                        && self.overlay.is_none()
                        && matches!(
                            wb.page_status,
                            WorkbenchPageStatus::LoadingInitial | WorkbenchPageStatus::LoadingMore
                        );
                    let hidden_page_loading = !strip_shows_page_spinner
                        && (wb.active_page_job.is_some()
                            || matches!(
                                wb.page_status,
                                WorkbenchPageStatus::LoadingInitial
                                    | WorkbenchPageStatus::LoadingMore
                            ));
                    let cards_loading = wb
                        .rows
                        .iter()
                        .any(|row| matches!(row.card_state, CardLoadState::Loading { .. }));
                    hidden_page_loading || cards_loading
                }))
    }

    pub(super) fn workbench_is_loading(&self) -> bool {
        self.workbench_cache.as_ref().is_some_and(|wb| {
            wb.active_page_job.is_some()
                || matches!(
                    wb.page_status,
                    WorkbenchPageStatus::LoadingInitial | WorkbenchPageStatus::LoadingMore
                )
                || wb
                    .rows
                    .iter()
                    .any(|row| matches!(row.card_state, CardLoadState::Loading { .. }))
        })
    }

    pub fn source_editor_layout(&mut self, width: u16) -> &WrappedEditorLayout {
        let needs_rebuild = !matches!(
            &self.editor_source_cache,
            Some(c) if c.width == width && c.revision == self.source_gen
        );
        if needs_rebuild {
            self.editor_source_cache = Some(EditorLayoutCache {
                width,
                revision: self.source_gen,
                layout: WrappedEditorLayout::build(&self.source_text, width),
            });
        }
        &self.editor_source_cache.as_ref().unwrap().layout
    }

    pub fn followup_editor_layout(&mut self, width: u16) -> &WrappedEditorLayout {
        let needs_rebuild = !matches!(
            &self.followup_session().editor_cache,
            Some(c) if c.width == width && c.revision == self.followup_session().draft_gen
        );
        if needs_rebuild {
            self.followup_session_mut().editor_cache = Some(EditorLayoutCache {
                width,
                revision: self.followup_session().draft_gen,
                layout: WrappedEditorLayout::build(&self.followup_session().input, width),
            });
        }
        &self
            .followup_session()
            .editor_cache
            .as_ref()
            .unwrap()
            .layout
    }

    pub fn history_revision(&self) -> u64 {
        self.history_rev
    }

    pub fn sync_ui_metrics(&mut self, metrics: &LayoutMetrics) {
        self.input_inner_width = metrics.input_inner_width;
        self.source_max_scroll = metrics.source_max_scroll;
        self.source_scroll = self.source_scroll.min(self.source_max_scroll);
        self.output_viewport_height = metrics.output_viewport_height;
        self.output_max_scroll = metrics.output_max_scroll;
        self.output_scroll = self.output_scroll.min(self.output_max_scroll);
        self.help_viewport_height = metrics.help_viewport_height;
        self.help_max_scroll = metrics.help_max_scroll;
        self.card_preview_viewport_height = metrics.card_preview_viewport_height;
        self.tip_preview_viewport_height = metrics.tip_preview_viewport_height;
        self.tip_edit_content_width = metrics.tip_edit_content_width;
        self.workbench_detail_viewport_height = metrics.workbench_detail_viewport_height;
        self.workbench_wide = metrics.workbench_wide;
        self.history_wide = metrics.history_wide;
        self.history_preview_viewport_height = metrics.history_preview_viewport_height;

        self.vocab.detail_height = metrics.vocab_detail_height;
        self.vocab.detail_max_scroll = metrics.vocab_detail_max_scroll;
        self.vocab.detail_scroll = self.vocab.detail_scroll.min(self.vocab.detail_max_scroll);
        self.vocab.review_height = metrics.vocab_review_height;
        self.vocab.review_max_scroll = metrics.vocab_review_max_scroll;
        self.vocab.review_scroll = self.vocab.review_scroll.min(self.vocab.review_max_scroll);

        if let Some(ref mut wb) = self.workbench_cache {
            wb.list_scroll = metrics.workbench_list_scroll;
            wb.detail_max_scroll = metrics.workbench_detail_max_scroll;
            wb.detail_scroll = wb.detail_scroll.min(wb.detail_max_scroll);
        }

        match &mut self.overlay {
            Some(Overlay::Help { scroll }) => {
                *scroll = (*scroll).min(metrics.help_max_scroll);
            }
            Some(Overlay::History(hist)) => {
                hist.scroll = metrics.history_list_scroll;
                hist.preview_max_scroll = metrics.history_preview_max_scroll;
                hist.preview_scroll = hist.preview_scroll.min(hist.preview_max_scroll);
            }
            _ => {}
        }

        if self.view == View::Followup {
            let session = if metrics.followup_for_word {
                &mut self.word_followup.session
            } else {
                &mut self.translate_followup
            };
            session.viewport_height = metrics.followup_viewport_height;
            session.max_scroll = metrics.followup_max_scroll;
            session.turn_ranges = metrics.followup_turn_ranges.clone();
            if session.follow_tail && session.active_job.is_some() {
                session.scroll = session.max_scroll;
            } else {
                session.scroll = session.scroll.min(session.max_scroll);
            }
        }
    }

    pub fn active_translate_job(&self) -> Option<u64> {
        match self.translation_stream {
            StreamState::Streaming { job_id } => Some(job_id),
            _ => None,
        }
    }

    pub fn has_pending_save(&self) -> bool {
        self.vocab.pending_mutation.is_some()
            || matches!(self.vocab.review, ReviewUiState::Submitting(_))
            || self.pending_save.is_some()
            || self.in_flight_wb_save.is_some()
            || !self.save_queue.is_empty()
            || !self.pending_save_after_load.is_empty()
    }

    pub fn has_workbench_source(&self) -> bool {
        !self.source_text.trim().is_empty()
            || self
                .latest_snapshot
                .as_ref()
                .is_some_and(|s| !s.source_text.trim().is_empty())
    }

    pub fn is_workbench_stale(&self) -> bool {
        let Some(ref wb) = self.workbench_cache else {
            return false;
        };
        if let Some(ref latest) = self.latest_snapshot
            && latest.id != wb.snapshot.id
        {
            return true;
        }
        if wb.snapshot.is_source_only() && wb.snapshot.target_lang != self.effective_target_lang() {
            return true;
        }
        self.translated_source_gen != 0 && self.translated_source_gen != self.source_gen
    }

    pub fn set_toast(&mut self, kind: ToastKind, text: impl Into<String>) {
        self.set_scoped_toast(self.current_toast_scope(), kind, text.into());
    }

    pub fn set_global_toast(&mut self, kind: ToastKind, text: impl Into<String>) {
        self.set_scoped_toast(ToastScope::Global, kind, text.into());
    }

    pub(super) fn current_toast_scope(&self) -> ToastScope {
        self.overlay
            .as_ref()
            .map(Overlay::kind)
            .or(self.dispatching_overlay)
            .map_or(ToastScope::Base, ToastScope::Overlay)
    }

    pub fn active_toast(&self) -> Option<&Toast> {
        self.toast.as_ref().filter(|toast| {
            toast.scope == ToastScope::Global || toast.scope == self.current_toast_scope()
        })
    }

    pub(super) fn prune_stale_overlay_toast(&mut self) {
        if let Some(toast) = &self.toast
            && matches!(toast.scope, ToastScope::Overlay(_))
            && toast.scope != self.current_toast_scope()
        {
            self.toast = None;
        }
    }

    pub(super) fn set_scoped_toast(&mut self, scope: ToastScope, kind: ToastKind, text: String) {
        if matches!(scope, ToastScope::Overlay(_))
            && scope != self.current_toast_scope()
            && self.active_toast().is_some()
        {
            return;
        }
        let dur = match kind {
            ToastKind::Error => ERROR_TOAST_DURATION,
            ToastKind::Info | ToastKind::Success | ToastKind::Warning => TRANSIENT_TOAST_DURATION,
        };
        self.toast = Some(Toast {
            scope,
            kind,
            text,
            expires_at: Some(Instant::now() + dur),
        });
    }

    pub fn clear_expired_toast(&mut self, now: Instant) -> bool {
        if let Some(ref t) = self.toast
            && let Some(exp) = t.expires_at
            && now >= exp
        {
            self.toast = None;
            return true;
        }
        false
    }

    pub fn set_mode(&mut self, mode: Mode) {
        if self.mode != mode {
            self.mode = mode;
            self.preferred_cursor_col = None;
            self.pending_g = false;
        }
    }

    pub fn current_scope(&self) -> Scope {
        match &self.overlay {
            Some(Overlay::ManualPhrase { .. }) => Scope::ManualPhrase,
            Some(Overlay::VocabWorkbench) => Scope::VocabWorkbench,
            Some(Overlay::History(_)) => Scope::History,
            Some(Overlay::CardPreview(_)) => Scope::CardPreview,
            Some(Overlay::TipPreview(_)) => Scope::TipPreview,
            Some(Overlay::CommandPalette(_)) => Scope::CommandPalette,
            Some(Overlay::Help { .. }) => Scope::Help,
            Some(Overlay::Vocab(_)) | None => self.base_scope(),
        }
    }

    pub fn base_scope(&self) -> Scope {
        match (self.view, self.mode) {
            (_, Mode::Insert) => Scope::Insert,
            (View::Translate, Mode::Normal) => Scope::TranslateNormal,
            (View::Followup, Mode::Normal) => Scope::FollowupNormal,
            (View::Wordbook, Mode::Normal) => Scope::Wordbook,
            (View::Review, Mode::Normal) => Scope::Review,
        }
    }

    pub(super) fn mutate_source(&mut self) -> Vec<Action> {
        self.source_gen += 1;
        self.preferred_cursor_col = None;
        self.editor_source_cache = None;
        Vec::new()
    }

    pub(super) fn mutate_followup(&mut self) {
        self.followup_session_mut().draft_gen += 1;
        self.preferred_cursor_col = None;
        self.followup_session_mut().editor_cache = None;
    }
}
