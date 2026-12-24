use super::*;
use crate::client::konyac::{ThinkingLevel, TranslateRequest};
use crate::config::CefrLevel;
use crate::history::HistoryEntry;
use crate::keymap::KeySpec;
use crate::schemas::{
    SUPPORTED_VOCABD_API_VERSION, SchemaManifest, build_translation_payload_text_and_extra,
    validate_bcp47_lang,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::time::{Duration, Instant};
use unicode_segmentation::UnicodeSegmentation;

impl App {
    pub fn start_initial_translation_if_needed(&mut self) -> Vec<Action> {
        if !self.standalone_vocab_mode && !self.source_text.trim().is_empty() {
            self.trigger_translation()
        } else {
            Vec::new()
        }
    }

    pub fn trigger_translation(&mut self) -> Vec<Action> {
        self.trigger_translation_with_options(false)
    }

    pub fn trigger_translation_with_options(&mut self, bypass_cache: bool) -> Vec<Action> {
        if self.source_text.trim().is_empty() {
            self.set_toast(ToastKind::Warning, "Nothing to translate: enter text");
            return Vec::new();
        }

        self.set_mode(Mode::Normal);

        let mut actions = Vec::new();
        if let Some(old) = self.active_translate_job() {
            actions.push(Action::CancelJob(old));
        }
        actions.extend(self.cancel_workbench_loads());
        if let Some(old_fu) = self.translate_followup.active_job.take() {
            actions.push(Action::CancelJob(old_fu));
        }

        self.translated_source = self.source_text.clone();
        self.translated_source_gen = self.source_gen;
        self.translated_target_lang = self.effective_target_lang().to_string();
        self.translation_text.clear();
        self.translation_rev = self.translation_rev.wrapping_add(1);
        self.output_scroll = 0;
        self.active_history_id = None;
        self.translate_followup.turns.clear();
        self.translate_followup.draft_gen += 1;
        self.translate_followup.scroll = 0;
        self.translate_followup.selected = 0;
        self.translate_followup.base_translation = None;

        if !self.source_text.chars().any(char::is_alphanumeric) {
            self.mark_translation_untranslatable(
                "Input contains only symbols or punctuation with no translatable text.".into(),
            );
            return actions;
        }

        let job_id = self.alloc_job_id();
        let snap_id = self.alloc_preview_id();
        self.translation_stream = StreamState::Streaming { job_id };
        self.translate_prefix = PrefixParser::Buffering(String::new());
        self.latest_snapshot = Some(TranslationSnapshot {
            id: snap_id,
            source_text: self.translated_source.clone(),
            translation_text: String::new(),
            target_lang: self.translated_target_lang.clone(),
            is_partial: true,
            is_complete: false,
        });

        let (text, extra) = build_translation_payload_text_and_extra(
            &self.source_text,
            self.trusted_extra.as_deref(),
            self.context_label.as_deref(),
        );
        let req = TranslateRequest {
            text,
            target_lang: self.explicit_target_lang.clone(),
            system: None,
            extra,
            history: None,
            service: self.explicit_service.clone(),
            model: self.explicit_model.clone(),
            thinking: self.explicit_thinking,
            json_schema: None,
            cache_key: None,
            no_cache: bypass_cache,
        };
        actions.push(Action::StartTranslate { job_id, req });
        actions
    }

    pub(super) fn open_command_palette(&mut self) {
        self.preferred_cursor_col = None;
        self.pending_g = false;
        self.overlay = Some(Overlay::CommandPalette(CommandPaletteState {
            screen: PaletteScreen::Root,
            root_cursor: 0,
            cursor: 0,
            custom_lang: String::new(),
            custom_lang_cursor: 0,
        }));
    }

    pub(super) fn open_history_overlay(&mut self) {
        self.preferred_cursor_col = None;
        self.pending_g = false;
        self.overlay = Some(Overlay::History(HistoryOverlayState::default()));
    }

    pub(super) fn swap_target_language(&mut self) -> Vec<Action> {
        let next_lang = if self.effective_target_lang() == self.daemon_default_target_lang {
            self.config.secondary_lang.clone()
        } else {
            self.daemon_default_target_lang.clone()
        };
        self.explicit_target_lang = Some(next_lang);
        if !self.source_text.trim().is_empty() {
            return self.trigger_translation();
        }
        Vec::new()
    }

    pub(super) fn handle_translate_normal_key(
        &mut self,
        spec: KeySpec,
        is_repeat: bool,
        matched: &mut bool,
    ) -> Vec<Action> {
        let was_pending_g = self.pending_g;
        self.pending_g = false;
        let help_key = KeySpec::char('?');
        if spec == help_key && self.config.keybindings.translate_alias_available(help_key) {
            if !is_repeat {
                self.overlay = Some(Overlay::Help { scroll: 0 });
            }
            return Vec::new();
        }
        if spec == KeySpec::char('g') && self.config.keybindings.translate_alias_available(spec) {
            if was_pending_g {
                self.output_scroll = 0;
            } else {
                self.pending_g = true;
            }
            return Vec::new();
        }
        if spec == KeySpec::char('G') && self.config.keybindings.translate_alias_available(spec) {
            self.output_scroll = self.output_max_scroll;
            return Vec::new();
        }

        let kb = &self.config.keybindings.translate_normal;
        if spec == kb.enter_insert {
            if is_repeat {
                return Vec::new();
            }
            self.text_entry_key = Some(spec);
            self.set_mode(Mode::Insert);
            return Vec::new();
        }
        if spec == kb.scroll_down
            || (spec == KeySpec::new(KeyCode::Down, KeyModifiers::NONE)
                && self.config.keybindings.translate_alias_available(spec))
        {
            self.output_scroll = self
                .output_scroll
                .saturating_add(1)
                .min(self.output_max_scroll);
            return Vec::new();
        }
        if spec == kb.scroll_up
            || (spec == KeySpec::new(KeyCode::Up, KeyModifiers::NONE)
                && self.config.keybindings.translate_alias_available(spec))
        {
            self.output_scroll = self.output_scroll.saturating_sub(1);
            return Vec::new();
        }
        if spec == kb.half_page_down
            || (spec == KeySpec::new(KeyCode::PageDown, KeyModifiers::NONE)
                && self.config.keybindings.translate_alias_available(spec))
        {
            let step = (self.output_viewport_height / 2).max(1);
            self.output_scroll = self
                .output_scroll
                .saturating_add(step)
                .min(self.output_max_scroll);
            return Vec::new();
        }
        if spec == kb.half_page_up
            || (spec == KeySpec::new(KeyCode::PageUp, KeyModifiers::NONE)
                && self.config.keybindings.translate_alias_available(spec))
        {
            let step = (self.output_viewport_height / 2).max(1);
            self.output_scroll = self.output_scroll.saturating_sub(step);
            return Vec::new();
        }
        if spec == kb.copy {
            if self.translation_text.is_empty() {
                self.set_toast(ToastKind::Warning, "No translation to copy");
                return Vec::new();
            }
            let op_id = self.alloc_job_id();
            return vec![Action::WriteClipboard {
                op_id,
                text: self.translation_text.clone(),
                quit_after: false,
            }];
        }
        if spec == kb.copy_and_quit {
            if is_repeat {
                return Vec::new();
            }
            if self.has_pending_save() {
                self.set_toast(
                    ToastKind::Warning,
                    "Save in progress — wait for result before quitting",
                );
                return Vec::new();
            }
            if self.translation_text.is_empty() {
                self.set_toast(ToastKind::Warning, "No translation to copy");
                return Vec::new();
            }
            let op_id = self.alloc_job_id();
            self.pending_copy_quit_op = Some(op_id);
            self.pending_copy_quit_text = Some(self.translation_text.clone());
            return vec![Action::WriteClipboard {
                op_id,
                text: self.translation_text.clone(),
                quit_after: true,
            }];
        }
        if spec == kb.retranslate {
            if is_repeat {
                return Vec::new();
            }
            return self.trigger_translation_with_options(true);
        }
        if spec == kb.swap_lang {
            if is_repeat {
                return Vec::new();
            }
            return self.swap_target_language();
        }
        if spec == kb.enter_followup {
            if is_repeat {
                return Vec::new();
            }
            if matches!(self.translation_stream, StreamState::Untranslatable(_)) {
                self.set_toast(
                    ToastKind::Warning,
                    "Cannot start follow-up for untranslatable input",
                );
                return Vec::new();
            }
            if self.active_translate_job().is_some() {
                self.set_toast(
                    ToastKind::Warning,
                    "Wait for translation stream to finish or press Esc to cancel first",
                );
                return Vec::new();
            }
            if self.translation_text.trim().is_empty() && self.translated_source.trim().is_empty() {
                self.set_toast(
                    ToastKind::Warning,
                    "Translate something first before entering follow-up",
                );
                return Vec::new();
            }
            if self.translation_stream == StreamState::Done
                && !self.translation_text.trim().is_empty()
            {
                self.followup_session_mut().base_translation = Some(self.translation_text.clone());
            }
            self.view = View::Followup;
            self.text_entry_key = Some(spec);
            self.set_mode(Mode::Insert);
            return Vec::new();
        }
        if spec == kb.extract_vocab {
            if is_repeat {
                return Vec::new();
            }
            return self.open_vocab_workbench();
        }
        if spec == kb.history {
            if is_repeat {
                return Vec::new();
            }
            self.open_history_overlay();
            return Vec::new();
        }
        if spec == kb.manual_phrase {
            if is_repeat {
                return Vec::new();
            }
            self.text_entry_key = Some(spec);
            self.overlay = Some(Overlay::ManualPhrase {
                cursor: 0,
                input: String::new(),
            });
            return Vec::new();
        }
        if matches!(
            (spec.code, spec.modifiers),
            (KeyCode::Tab, KeyModifiers::NONE | KeyModifiers::SHIFT)
        ) {
            if is_repeat {
                return Vec::new();
            }
            return self.switch_primary_view(spec.modifiers == KeyModifiers::NONE);
        }
        if spec == kb.command_palette {
            if is_repeat {
                return Vec::new();
            }
            self.open_command_palette();
            return Vec::new();
        }
        if spec == kb.quit {
            if is_repeat {
                return Vec::new();
            }
            if self.has_pending_save() {
                self.set_toast(
                    ToastKind::Warning,
                    "Save in progress — wait for result before quitting",
                );
                return Vec::new();
            }
            return vec![Action::Quit];
        }
        *matched = false;
        Vec::new()
    }

    pub(super) fn history_filtered_indices(&self, filter: &str) -> Vec<usize> {
        let q = filter.trim().to_ascii_lowercase();
        let contains = |text: &str| {
            q.is_empty()
                || text
                    .as_bytes()
                    .windows(q.len())
                    .any(|window| window.eq_ignore_ascii_case(q.as_bytes()))
        };
        self.history
            .iter()
            .enumerate()
            .filter(|(_, e)| {
                contains(&e.source_text)
                    || contains(&e.translation_text)
                    || contains(&e.target_lang)
            })
            .map(|(idx, _)| idx)
            .collect()
    }

    pub(super) fn handle_history_key(
        &mut self,
        mut hist: HistoryOverlayState,
        spec: KeySpec,
        raw: KeyEvent,
        is_repeat: bool,
        was_pending_g: bool,
        matched: &mut bool,
    ) -> Vec<Action> {
        if hist.filter_active {
            if raw.code == KeyCode::Enter && raw.modifiers == KeyModifiers::NONE {
                if !is_repeat {
                    hist.filter_active = false;
                }
                self.overlay = Some(Overlay::History(hist));
                return Vec::new();
            }
            let old_len = hist.filter.len();
            *matched = edit_single_line(&mut hist.filter, &mut hist.filter_cursor, spec, raw);
            if hist.filter.len() != old_len {
                hist.reset_selection();
            }
            self.overlay = Some(Overlay::History(hist));
            return Vec::new();
        }

        hist.refresh_filter(self);
        let filtered = &hist.filter_cache.as_ref().unwrap().indices;
        let len = filtered.len();
        if hist.cursor >= len && len > 0 {
            hist.cursor = len - 1;
        }

        if spec == KeySpec::char('/') && !is_repeat {
            self.text_entry_key = Some(spec);
            hist.filter_active = true;
            self.overlay = Some(Overlay::History(hist));
            return Vec::new();
        }
        if !self.history_wide
            && !is_repeat
            && matches!(
                (spec.code, spec.modifiers),
                (KeyCode::Tab, KeyModifiers::NONE | KeyModifiers::SHIFT)
            )
        {
            hist.narrow_focus = match hist.narrow_focus {
                HistoryFocus::List => HistoryFocus::Preview,
                HistoryFocus::Preview => HistoryFocus::List,
            };
            self.overlay = Some(Overlay::History(hist));
            return Vec::new();
        }
        if spec == self.config.keybindings.translate_normal.scroll_down
            || spec == KeySpec::char('j')
            || spec == KeySpec::new(KeyCode::Down, KeyModifiers::NONE)
        {
            if len > 0 && hist.cursor + 1 < len {
                hist.cursor += 1;
                hist.preview_scroll = 0;
            }
            self.overlay = Some(Overlay::History(hist));
            return Vec::new();
        }
        if spec == self.config.keybindings.translate_normal.scroll_up
            || spec == KeySpec::char('k')
            || spec == KeySpec::new(KeyCode::Up, KeyModifiers::NONE)
        {
            if hist.cursor > 0 {
                hist.cursor -= 1;
                hist.preview_scroll = 0;
            }
            self.overlay = Some(Overlay::History(hist));
            return Vec::new();
        }
        if spec == KeySpec::char('g') {
            if was_pending_g {
                hist.cursor = 0;
                hist.preview_scroll = 0;
            } else {
                self.pending_g = true;
            }
            self.overlay = Some(Overlay::History(hist));
            return Vec::new();
        }
        if spec == KeySpec::char('G') {
            if len > 0 {
                hist.cursor = len - 1;
                hist.preview_scroll = 0;
            }
            self.overlay = Some(Overlay::History(hist));
            return Vec::new();
        }
        if spec == self.config.keybindings.translate_normal.half_page_down
            || spec == KeySpec::new(KeyCode::PageDown, KeyModifiers::NONE)
        {
            hist.preview_scroll = hist
                .preview_scroll
                .saturating_add((self.history_preview_viewport_height / 2).max(1))
                .min(hist.preview_max_scroll);
            self.overlay = Some(Overlay::History(hist));
            return Vec::new();
        }
        if spec == self.config.keybindings.translate_normal.half_page_up
            || spec == KeySpec::new(KeyCode::PageUp, KeyModifiers::NONE)
        {
            hist.preview_scroll = hist
                .preview_scroll
                .saturating_sub((self.history_preview_viewport_height / 2).max(1));
            self.overlay = Some(Overlay::History(hist));
            return Vec::new();
        }
        if spec == KeySpec::new(KeyCode::Enter, KeyModifiers::NONE) && !is_repeat {
            if let Some(&real_idx) = filtered.get(hist.cursor)
                && let Some(entry) = self.history.get(real_idx).cloned()
            {
                return self.restore_history_entry(entry);
            }
            self.overlay = Some(Overlay::History(hist));
            return Vec::new();
        }
        if spec == self.config.keybindings.translate_normal.copy && !is_repeat {
            if let Some(&real_idx) = filtered.get(hist.cursor)
                && let Some(entry) = self.history.get(real_idx)
                && !entry.translation_text.is_empty()
            {
                let text = entry.translation_text.clone();
                let op_id = self.alloc_job_id();
                self.overlay = Some(Overlay::History(hist));
                return vec![Action::WriteClipboard {
                    op_id,
                    text,
                    quit_after: false,
                }];
            }
            self.overlay = Some(Overlay::History(hist));
            return Vec::new();
        }
        if spec == KeySpec::char('d') && !is_repeat {
            if let Some(&real_idx) = filtered.get(hist.cursor) {
                let removed = self.history.remove(real_idx);
                self.history_changed();
                let new_len = len.saturating_sub(1);
                if new_len == 0 {
                    hist.cursor = 0;
                } else if hist.cursor >= new_len {
                    hist.cursor = new_len - 1;
                }
                hist.preview_scroll = 0;
                if self.active_history_id.as_deref() == Some(removed.id.as_str()) {
                    self.active_history_id = None;
                }
                self.overlay = Some(Overlay::History(hist));
                let seq = self.alloc_history_seq();
                self.pending_history_ops
                    .push_back(PendingHistoryOp::Delete {
                        seq,
                        id: removed.id.clone(),
                        max_entries: self.config.history_max_entries,
                    });
                return vec![Action::DeleteHistory {
                    seq,
                    id: removed.id,
                    max_entries: self.config.history_max_entries,
                }];
            }
            self.overlay = Some(Overlay::History(hist));
            return Vec::new();
        }
        if spec == KeySpec::char('D') && !is_repeat {
            if self.history.is_empty() {
                self.overlay = Some(Overlay::History(hist));
                return Vec::new();
            }
            if !hist.confirm_clear {
                hist.confirm_clear = true;
                hist.clear_armed_at = Some(Instant::now());
                self.overlay = Some(Overlay::History(hist));
                return Vec::new();
            }
            if hist
                .clear_armed_at
                .is_some_and(|armed| armed.elapsed() < Duration::from_millis(250))
            {
                self.overlay = Some(Overlay::History(hist));
                return Vec::new();
            }
            hist.cancel_clear();
            self.overlay = Some(Overlay::History(hist));
            self.set_toast(ToastKind::Info, "Clearing translation history...");
            let seq = self.alloc_history_seq();
            self.pending_history_ops
                .push_back(PendingHistoryOp::Clear { seq });
            return vec![Action::ClearHistory { seq }];
        }

        self.overlay = Some(Overlay::History(hist));
        *matched = false;
        Vec::new()
    }

    pub(super) fn restore_history_entry(&mut self, entry: HistoryEntry) -> Vec<Action> {
        let mut actions = Vec::new();
        if let Some(old) = self.active_translate_job() {
            actions.push(Action::CancelJob(old));
        }
        if let Some(old) = self.translate_followup.active_job.take() {
            actions.push(Action::CancelJob(old));
        }
        actions.extend(self.cancel_workbench_loads());

        self.overlay = None;
        self.view = View::Translate;
        self.set_mode(Mode::Normal);
        self.source_text = entry.source_text.clone();
        self.source_cursor = self.source_text.graphemes(true).count();
        self.source_scroll = 0;
        self.source_gen += 1;
        self.editor_source_cache = None;
        self.translated_source = entry.source_text.clone();
        self.translated_source_gen = self.source_gen;
        self.translated_target_lang = entry.target_lang.clone();
        self.explicit_target_lang = Some(entry.target_lang.clone());
        self.translation_text = entry.translation_text.clone();
        self.translation_rev = self.translation_rev.wrapping_add(1);
        self.translate_prefix = PrefixParser::PassThrough;
        self.translation_stream = if entry.translation_complete {
            StreamState::Done
        } else {
            StreamState::Cancelled
        };
        self.output_scroll = 0;
        self.translate_followup.turns = entry
            .followup_turns
            .iter()
            .map(|(q, a)| FollowupTurn {
                question: q.clone(),
                answer: a.clone(),
                complete: true,
                error: None,
                rev: 0,
            })
            .collect();
        self.translate_followup.selected = self.translate_followup.turns.len().saturating_sub(1);
        self.translate_followup.base_translation = entry
            .translation_complete
            .then(|| entry.translation_text.clone());
        self.translate_followup.draft_gen += 1;
        self.translate_followup.editor_cache = None;
        self.translate_followup.scroll = 0;
        self.active_history_id = Some(entry.id);
        self.workbench_cache = None;
        self.workbench_card_context = None;
        self.workbench_rev = self.workbench_rev.wrapping_add(1);
        let snap_id = self.alloc_preview_id();
        self.latest_snapshot = Some(TranslationSnapshot {
            id: snap_id,
            source_text: entry.source_text,
            translation_text: entry.translation_text,
            target_lang: entry.target_lang,
            is_partial: false,
            is_complete: entry.translation_complete,
        });
        self.set_toast(ToastKind::Info, "Restored translation from history");
        actions
    }

    pub(super) fn vocab_write_block_reason(
        &self,
        pinned: &SchemaManifest,
    ) -> Option<(ToastKind, String)> {
        if let Some(reason) = &self.vocab_writes_blocked_reason {
            return Some((ToastKind::Error, reason.clone()));
        }
        if !self.vocabd_online || !self.vocabd_writable {
            return Some((
                ToastKind::Warning,
                "konyac-vocabd is offline or schema handshake incomplete — cannot save".to_string(),
            ));
        }
        if !pinned.from_daemon
            || pinned.api_version != SUPPORTED_VOCABD_API_VERSION
            || pinned.manifest_etag != self.schema_manifest.manifest_etag
            || pinned.schemas != self.schema_manifest.schemas
        {
            return Some((
                ToastKind::Warning,
                "Preview schema is stale or generated offline — reopen after refresh".to_string(),
            ));
        }
        None
    }

    pub(super) fn handle_palette_key(
        &mut self,
        mut pal: CommandPaletteState,
        spec: KeySpec,
        raw: KeyEvent,
        is_repeat: bool,
        matched: &mut bool,
    ) -> Vec<Action> {
        let enter_spec = KeySpec::new(KeyCode::Enter, KeyModifiers::NONE);
        let up_spec = KeySpec::new(KeyCode::Up, KeyModifiers::NONE);
        let down_spec = KeySpec::new(KeyCode::Down, KeyModifiers::NONE);

        let len = match pal.screen {
            PaletteScreen::Root => {
                if self.blocked_wb_saves.is_empty() {
                    7
                } else {
                    8
                }
            }
            PaletteScreen::ServiceModel => self
                .services
                .iter()
                .map(|s| s.models.len())
                .sum::<usize>()
                .max(1),
            PaletteScreen::TargetLang => COMMON_LANGS.len(),
            PaletteScreen::Thinking => 5,
            PaletteScreen::CefrLevel => CefrLevel::ALL.len(),
            PaletteScreen::PendingSaves => self.blocked_wb_saves.len().max(1),
        };

        if pal.screen == PaletteScreen::PendingSaves && !is_repeat {
            if spec == KeySpec::char('r') {
                self.overlay = Some(Overlay::CommandPalette(pal.clone()));
                let acts = self.retry_blocked_wb_saves(false);
                self.overlay = None;
                if !self.blocked_wb_saves.is_empty() {
                    pal.cursor = pal.cursor.min(self.blocked_wb_saves.len() - 1);
                    self.overlay = Some(Overlay::CommandPalette(pal));
                }
                return acts;
            }
            if spec == KeySpec::char('d') {
                let removed = self.discard_blocked_wb_save_at(pal.cursor);
                if !self.blocked_wb_saves.is_empty() {
                    pal.cursor = pal.cursor.min(self.blocked_wb_saves.len() - 1);
                    self.overlay = Some(Overlay::CommandPalette(pal));
                    if let Some(removed) = removed {
                        self.set_toast(
                            ToastKind::Info,
                            format!("Discarded pending save '{}'", removed.frozen.req.lemma),
                        );
                    }
                }
                return Vec::new();
            }
        }

        if spec == up_spec
            || (pal.screen != PaletteScreen::TargetLang && spec == KeySpec::char('k'))
        {
            pal.cursor = (pal.cursor + len - 1) % len;
            self.overlay = Some(Overlay::CommandPalette(pal));
            return Vec::new();
        }
        if spec == down_spec
            || (pal.screen != PaletteScreen::TargetLang && spec == KeySpec::char('j'))
        {
            pal.cursor = (pal.cursor + 1) % len;
            self.overlay = Some(Overlay::CommandPalette(pal));
            return Vec::new();
        }

        if pal.screen == PaletteScreen::TargetLang
            && edit_single_line(&mut pal.custom_lang, &mut pal.custom_lang_cursor, spec, raw)
        {
            self.overlay = Some(Overlay::CommandPalette(pal));
            return Vec::new();
        }

        if spec == enter_spec {
            if is_repeat {
                self.overlay = Some(Overlay::CommandPalette(pal));
                return Vec::new();
            }
            if pal.screen == PaletteScreen::Root {
                pal.root_cursor = pal.cursor;
            }
            match pal.screen {
                PaletteScreen::Root => match pal.cursor {
                    0 => {
                        pal.screen = PaletteScreen::ServiceModel;
                        pal.cursor = 0;
                        self.overlay = Some(Overlay::CommandPalette(pal));
                    }
                    1 => {
                        pal.screen = PaletteScreen::TargetLang;
                        pal.cursor = 0;
                        pal.custom_lang.clear();
                        pal.custom_lang_cursor = 0;
                        self.overlay = Some(Overlay::CommandPalette(pal));
                    }
                    2 => {
                        pal.screen = PaletteScreen::Thinking;
                        pal.cursor = 0;
                        self.overlay = Some(Overlay::CommandPalette(pal));
                    }
                    3 => {
                        pal.screen = PaletteScreen::CefrLevel;
                        pal.cursor = self.config.cefr_level as usize;
                        self.overlay = Some(Overlay::CommandPalette(pal));
                    }
                    4 => {
                        self.config.auto_extract = !self.config.auto_extract;
                        self.overlay = Some(Overlay::CommandPalette(pal));
                    }
                    5 => {
                        let meta_gen = self.begin_metadata_refresh();
                        self.set_toast(ToastKind::Info, "Refreshing daemon health & schema...");
                        return vec![Action::RefreshMetadata { meta_gen }];
                    }
                    6 => {
                        self.overlay = Some(Overlay::Help { scroll: 0 });
                    }
                    7 if !self.blocked_wb_saves.is_empty() => {
                        pal.screen = PaletteScreen::PendingSaves;
                        pal.cursor = 0;
                        self.overlay = Some(Overlay::CommandPalette(pal));
                    }
                    _ => {
                        self.overlay = Some(Overlay::Help { scroll: 0 });
                    }
                },
                PaletteScreen::PendingSaves => {
                    self.overlay = Some(Overlay::CommandPalette(pal.clone()));
                    let acts = self.retry_blocked_wb_save_at(pal.cursor);
                    self.overlay = None;
                    if !self.blocked_wb_saves.is_empty() {
                        pal.cursor = pal.cursor.min(self.blocked_wb_saves.len() - 1);
                        self.overlay = Some(Overlay::CommandPalette(pal));
                    }
                    return acts;
                }
                PaletteScreen::ServiceModel => {
                    let mut flat = Vec::new();
                    for svc in &self.services {
                        for m in &svc.models {
                            flat.push((svc.name.clone(), m.clone()));
                        }
                    }
                    if let Some((svc, mdl)) = flat.get(pal.cursor) {
                        self.explicit_service = Some(svc.clone());
                        self.explicit_model = Some(mdl.clone());
                    }
                }
                PaletteScreen::TargetLang => {
                    let chosen = if !pal.custom_lang.trim().is_empty() {
                        match validate_bcp47_lang(&pal.custom_lang) {
                            Ok(valid) => valid,
                            Err(err) => {
                                self.overlay = Some(Overlay::CommandPalette(pal));
                                self.set_toast(ToastKind::Error, err);
                                return Vec::new();
                            }
                        }
                    } else {
                        COMMON_LANGS[pal.cursor].to_string()
                    };
                    self.explicit_target_lang = Some(chosen);
                }
                PaletteScreen::Thinking => {
                    let levels = [
                        None,
                        Some(ThinkingLevel::Minimal),
                        Some(ThinkingLevel::Low),
                        Some(ThinkingLevel::Medium),
                        Some(ThinkingLevel::High),
                    ];
                    self.explicit_thinking = levels[pal.cursor];
                }
                PaletteScreen::CefrLevel => {
                    let level = CefrLevel::ALL[pal.cursor];
                    if self.config.cefr_level != level {
                        self.config.cefr_level = level;
                        let actions = self.cancel_workbench_loads();
                        self.workbench_cache = None;
                        self.workbench_card_context = None;
                        self.workbench_rev = self.workbench_rev.wrapping_add(1);
                        return actions;
                    }
                }
            }
            return Vec::new();
        }
        self.overlay = Some(Overlay::CommandPalette(pal));
        *matched = false;
        Vec::new()
    }

    pub(super) fn current_source_is_untranslatable(&self) -> bool {
        matches!(self.translation_stream, StreamState::Untranslatable(_))
            && self.translated_source_gen == self.source_gen
    }

    pub(super) fn mark_translation_untranslatable(&mut self, message: String) {
        self.translate_prefix = PrefixParser::PassThrough;
        self.translation_text.clear();
        self.translation_rev = self.translation_rev.wrapping_add(1);
        self.latest_snapshot = None;
        self.translate_followup.base_translation = None;
        self.translation_stream = StreamState::Untranslatable(message);
    }

    pub(super) fn handle_translate_interrupt(&mut self) -> bool {
        match self
            .translate_prefix
            .finish(&mut self.translation_text, true)
        {
            PrefixEnd::Rejected(message) => {
                self.mark_translation_untranslatable(message);
                true
            }
            PrefixEnd::Truncated => {
                self.latest_snapshot = None;
                false
            }
            PrefixEnd::Text => false,
        }
    }

    pub(super) fn reject_streamed_translation(&mut self, message: String) -> Vec<Action> {
        let mut actions = Vec::new();
        if let (Some(snapshot), Some(workbench)) = (&self.latest_snapshot, &self.workbench_cache)
            && snapshot.id == workbench.snapshot.id
        {
            actions.extend(self.cancel_workbench_loads());
            self.workbench_cache = None;
            self.workbench_card_context = None;
            if matches!(self.overlay, Some(Overlay::VocabWorkbench)) {
                self.overlay = None;
            }
        }
        self.mark_translation_untranslatable(message);
        actions
    }

    pub fn set_initial_history(&mut self, entries: Vec<HistoryEntry>) {
        self.history = if self.pending_history_ops.is_empty() {
            entries.clone()
        } else {
            self.replay_pending_history_ops(&entries)
        };
        self.acknowledged_history = entries;
        self.history_changed();
        self.clamp_history_overlay_cursor();
    }

    pub(super) fn clamp_history_overlay_cursor(&mut self) {
        if matches!(self.overlay, Some(Overlay::History(_)))
            && let Some(Overlay::History(mut hist)) = self.overlay.take()
        {
            hist.refresh_filter(self);
            let len = hist.filter_cache.as_ref().unwrap().indices.len();
            if len == 0 {
                hist.cursor = 0;
                hist.scroll = 0;
                hist.preview_scroll = 0;
            } else if hist.cursor >= len {
                hist.cursor = len - 1;
            }
            self.overlay = Some(Overlay::History(hist));
        }
    }

    pub(super) fn alloc_history_seq(&mut self) -> u64 {
        self.history_seq += 1;
        self.history_seq
    }

    pub(super) fn apply_history_upsert(
        list: &mut Vec<HistoryEntry>,
        entry: HistoryEntry,
        max_entries: usize,
    ) {
        if max_entries > 0 {
            crate::history::apply_history_upsert(list, entry.clamp_for_storage());
            list.truncate(max_entries);
        }
    }

    pub(super) fn replay_pending_history_ops(&self, base: &[HistoryEntry]) -> Vec<HistoryEntry> {
        let mut entries = base.to_vec();
        for op in &self.pending_history_ops {
            match op {
                PendingHistoryOp::Upsert {
                    entry, max_entries, ..
                } => Self::apply_history_upsert(&mut entries, entry.clone(), *max_entries),
                PendingHistoryOp::Delete { id, .. } => entries.retain(|e| e.id != *id),
                // Clear takes effect only once HistoryCleared confirms disk deletion so an
                // earlier HistorySynced or failed Clear never empties visible history.
                PendingHistoryOp::Clear { .. } => {}
            }
        }
        entries
    }

    pub(super) fn reconcile_translation_snapshots(&mut self, completed: bool) {
        if let Some(ref mut s) = self.latest_snapshot {
            s.translation_text = self.translation_text.clone();
            s.is_partial = false;
            s.is_complete = completed;
            if let Some(ref mut wb) = self.workbench_cache
                && wb.snapshot.id == s.id
            {
                wb.snapshot.translation_text = self.translation_text.clone();
                self.workbench_card_context = None;
                wb.snapshot.is_partial = false;
                wb.snapshot.is_complete = completed;
                self.workbench_rev = self.workbench_rev.wrapping_add(1);
            }
        }
    }

    pub(super) fn upsert_history_in_memory(&mut self, entry: HistoryEntry) {
        Self::apply_history_upsert(&mut self.history, entry, self.config.history_max_entries);
        self.history_changed();
    }

    pub(super) fn history_changed(&mut self) {
        self.history_rev += 1;
    }
}
