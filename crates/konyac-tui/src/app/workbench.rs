use super::*;
use crate::client::konyac::{ThinkingLevel, TranslateRequest};
use crate::client::vocabd::{CreateEntryRequest, CreateEntrySense};
use crate::keymap::KeySpec;
use crate::schemas::{
    EXTRACT_TIP_SYSTEM_PROMPT, ExtractTipOutput, SchemaManifest, VOCAB_CARD_SYSTEM_PROMPT,
    VocabCardOutput, build_extract_tip_input, build_vocab_card_input, parse_extract_tip_response,
};
use crossterm::event::{KeyCode, KeyModifiers};
use serde_json::Value;
use std::collections::HashSet;
use std::sync::Arc;
use uuid::Uuid;

impl App {
    pub(super) fn handle_card_preview_key(
        &mut self,
        state: CardPreviewState,
        spec: KeySpec,
        is_repeat: bool,
        matched: &mut bool,
    ) -> Vec<Action> {
        let kb = &self.config.keybindings.card_preview;
        let save_key = kb.save;
        let save_mastered_key = kb.save_mastered;
        let scroll_down = self.config.keybindings.translate_normal.scroll_down;
        let scroll_up = self.config.keybindings.translate_normal.scroll_up;
        let page_down = self.config.keybindings.translate_normal.half_page_down;
        let page_up = self.config.keybindings.translate_normal.half_page_up;
        let CardPreviewState::Ready {
            preview_id,
            expression,
            source_lang,
            target_lang,
            manifest,
            card,
            matched_sense_id,
            existing_matches,
            existing_senses,
            mut scroll,
            save_state,
        } = state
        else {
            self.overlay = Some(Overlay::CardPreview(Box::new(state)));
            *matched = false;
            return Vec::new();
        };

        if spec == save_key || spec == save_mastered_key {
            if is_repeat || matched_sense_id.is_some() {
                if !is_repeat {
                    self.set_scoped_toast(
                        ToastScope::Overlay(OverlayKind::CardPreview),
                        ToastKind::Info,
                        "This sense is already saved".into(),
                    );
                }
                self.overlay = Some(Overlay::CardPreview(Box::new(CardPreviewState::Ready {
                    preview_id,
                    expression,
                    source_lang,
                    target_lang,
                    manifest,
                    card,
                    matched_sense_id,
                    existing_matches,
                    existing_senses,
                    scroll,
                    save_state,
                })));
                return Vec::new();
            }
            if let Some((kind, reason)) = self.vocab_write_block_reason(&manifest) {
                self.overlay = Some(Overlay::CardPreview(Box::new(CardPreviewState::Ready {
                    preview_id,
                    expression,
                    source_lang,
                    target_lang,
                    manifest,
                    card,
                    matched_sense_id,
                    existing_matches,
                    existing_senses,
                    scroll,
                    save_state,
                })));
                self.set_toast(kind, reason);
                return Vec::new();
            }
            if self.pending_save.is_some() {
                self.overlay = Some(Overlay::CardPreview(Box::new(CardPreviewState::Ready {
                    preview_id,
                    expression,
                    source_lang,
                    target_lang,
                    manifest,
                    card,
                    matched_sense_id,
                    existing_matches,
                    existing_senses,
                    scroll,
                    save_state,
                })));
                self.set_toast(ToastKind::Warning, "Another save is already in flight");
                return Vec::new();
            }

            // If retrying after a failed write, MUST replay the exact frozen key + target!
            let (idem_key, target) = match save_state {
                SaveState::Saving { .. } => {
                    self.overlay = Some(Overlay::CardPreview(Box::new(CardPreviewState::Ready {
                        preview_id,
                        expression,
                        source_lang,
                        target_lang,
                        manifest,
                        card,
                        matched_sense_id,
                        existing_matches,
                        existing_senses,
                        scroll,
                        save_state,
                    })));
                    return Vec::new();
                }
                SaveState::Failed {
                    idempotency_key,
                    target,
                    ..
                } => (idempotency_key, target),
                SaveState::Idle => {
                    let status = if spec == save_mastered_key {
                        "mastered"
                    } else {
                        "learning"
                    };
                    let req = build_create_entry_request(&card, &source_lang, &target_lang, status);
                    (Uuid::now_v7().to_string(), SaveTarget::Entry(req))
                }
            };

            let actions = self.start_preview_write(preview_id, idem_key.clone(), target.clone());
            self.overlay = Some(Overlay::CardPreview(Box::new(CardPreviewState::Ready {
                preview_id,
                expression,
                source_lang,
                target_lang,
                manifest,
                card,
                matched_sense_id,
                existing_matches,
                existing_senses,
                scroll,
                save_state: SaveState::Saving {
                    idempotency_key: idem_key,
                    target,
                },
            })));

            return actions;
        }

        if spec == scroll_down || spec == KeySpec::new(KeyCode::Down, KeyModifiers::NONE) {
            scroll = scroll.saturating_add(1);
        } else if spec == scroll_up || spec == KeySpec::new(KeyCode::Up, KeyModifiers::NONE) {
            scroll = scroll.saturating_sub(1);
        } else if spec == page_down || spec == KeySpec::new(KeyCode::PageDown, KeyModifiers::NONE) {
            scroll = scroll.saturating_add((self.card_preview_viewport_height / 2).max(1));
        } else if spec == page_up || spec == KeySpec::new(KeyCode::PageUp, KeyModifiers::NONE) {
            scroll = scroll.saturating_sub((self.card_preview_viewport_height / 2).max(1));
        } else {
            *matched = false;
        }
        self.overlay = Some(Overlay::CardPreview(Box::new(CardPreviewState::Ready {
            preview_id,
            expression,
            source_lang,
            target_lang,
            manifest,
            card,
            matched_sense_id,
            existing_matches,
            existing_senses,
            scroll,
            save_state,
        })));
        Vec::new()
    }

    pub(super) fn handle_workbench_key(
        &mut self,
        spec: KeySpec,
        is_repeat: bool,
        was_pending_g: bool,
        matched: &mut bool,
    ) -> Vec<Action> {
        let Some(ref mut wb) = self.workbench_cache else {
            self.overlay = None;
            return Vec::new();
        };

        let page_down = self.config.keybindings.translate_normal.half_page_down;
        let page_up = self.config.keybindings.translate_normal.half_page_up;
        let total = wb.rows.len();

        let save_key = self.config.keybindings.card_preview.save;
        let save_mastered_key = self.config.keybindings.card_preview.save_mastered;
        if spec == save_key || spec == save_mastered_key {
            self.overlay = Some(Overlay::VocabWorkbench);
            if is_repeat {
                return Vec::new();
            }
            let Some(ref wb_ro) = self.workbench_cache else {
                return Vec::new();
            };
            let snapshot_id = wb_ro.snapshot.id;
            let status = if spec == save_mastered_key {
                "mastered"
            } else {
                "learning"
            };
            let selected_ids: Vec<u64> = wb_ro
                .rows
                .iter()
                .filter(|r| {
                    r.selected
                        && matches!(
                            r.save_state,
                            RowSaveState::Idle | RowSaveState::Failed { .. }
                        )
                })
                .map(|r| r.row_id)
                .collect();
            let row_ids = if !selected_ids.is_empty() {
                selected_ids
            } else if let Some(row) = wb_ro.rows.get(wb_ro.cursor) {
                vec![row.row_id]
            } else {
                self.set_toast(ToastKind::Warning, "No vocabulary items to save yet");
                return Vec::new();
            };
            return self.enqueue_workbench_save(snapshot_id, row_ids, status);
        }

        if spec == KeySpec::new(KeyCode::Tab, KeyModifiers::NONE) {
            if !is_repeat && !self.workbench_wide {
                wb.narrow_focus = match wb.narrow_focus {
                    WorkbenchFocus::List => WorkbenchFocus::Detail,
                    WorkbenchFocus::Detail => WorkbenchFocus::List,
                };
            }
            self.overlay = Some(Overlay::VocabWorkbench);
            return Vec::new();
        }

        if spec == self.config.keybindings.translate_normal.scroll_down
            || spec == KeySpec::char('j')
            || spec == KeySpec::new(KeyCode::Down, KeyModifiers::NONE)
        {
            if total > 0 && wb.cursor + 1 < total {
                wb.cursor += 1;
                wb.detail_scroll = 0;
            }
            self.overlay = Some(Overlay::VocabWorkbench);
            return self.ensure_prefetch_window();
        }
        if spec == self.config.keybindings.translate_normal.scroll_up
            || spec == KeySpec::char('k')
            || spec == KeySpec::new(KeyCode::Up, KeyModifiers::NONE)
        {
            if wb.cursor > 0 {
                wb.cursor -= 1;
                wb.detail_scroll = 0;
            }
            self.overlay = Some(Overlay::VocabWorkbench);
            return self.ensure_prefetch_window();
        }
        if spec == KeySpec::char('g') {
            if was_pending_g {
                wb.cursor = 0;
                wb.detail_scroll = 0;
            } else {
                self.pending_g = true;
                self.overlay = Some(Overlay::VocabWorkbench);
                return Vec::new();
            }
            self.overlay = Some(Overlay::VocabWorkbench);
            return self.ensure_prefetch_window();
        }
        if spec == KeySpec::char('G') {
            if total > 0 {
                wb.cursor = total - 1;
                wb.detail_scroll = 0;
            }
            self.overlay = Some(Overlay::VocabWorkbench);
            return self.ensure_prefetch_window();
        }
        if spec == page_down || spec == KeySpec::new(KeyCode::PageDown, KeyModifiers::NONE) {
            wb.detail_scroll = wb
                .detail_scroll
                .saturating_add((self.workbench_detail_viewport_height / 2).max(1))
                .min(wb.detail_max_scroll);
            self.overlay = Some(Overlay::VocabWorkbench);
            return Vec::new();
        }
        if spec == page_up || spec == KeySpec::new(KeyCode::PageUp, KeyModifiers::NONE) {
            wb.detail_scroll = wb
                .detail_scroll
                .saturating_sub((self.workbench_detail_viewport_height / 2).max(1));
            self.overlay = Some(Overlay::VocabWorkbench);
            return Vec::new();
        }

        if spec == KeySpec::new(KeyCode::Char(' '), KeyModifiers::NONE) && !is_repeat {
            if let Some(row) = wb.rows.get_mut(wb.cursor) {
                match row.save_state {
                    RowSaveState::Idle | RowSaveState::Failed { .. }
                        if !matches!(row.match_state, MatchLookupState::Covered { .. }) =>
                    {
                        row.selected = !row.selected;
                    }
                    _ => {}
                }
            }
            self.overlay = Some(Overlay::VocabWorkbench);
            return Vec::new();
        }

        if spec == KeySpec::char('a') && !is_repeat {
            self.text_entry_key = Some(spec);
            self.overlay = Some(Overlay::ManualPhrase {
                cursor: 0,
                input: String::new(),
            });
            return Vec::new();
        }

        if spec == KeySpec::char('n') && !is_repeat {
            if matches!(
                wb.page_status,
                WorkbenchPageStatus::LoadingInitial | WorkbenchPageStatus::LoadingMore
            ) {
                self.overlay = Some(Overlay::VocabWorkbench);
                return Vec::new();
            }
            if !wb.has_more {
                self.overlay = Some(Overlay::VocabWorkbench);
                self.set_toast(ToastKind::Info, "No more vocabulary items to extract");
                return Vec::new();
            }
            self.overlay = Some(Overlay::VocabWorkbench);
            return self.trigger_workbench_index();
        }

        if spec == KeySpec::char('r') && !is_repeat {
            self.overlay = Some(Overlay::VocabWorkbench);
            if let Some(row) = wb.rows.get(wb.cursor)
                && matches!(row.card_state, CardLoadState::Failed { .. })
            {
                let row_id = row.row_id;
                return self
                    .fetch_workbench_card_with_options(row_id, true)
                    .into_iter()
                    .collect();
            }
            if matches!(wb.page_status, WorkbenchPageStatus::Error(_)) {
                return self.trigger_workbench_index_with_options(true);
            }
            return Vec::new();
        }

        self.overlay = Some(Overlay::VocabWorkbench);
        *matched = false;
        Vec::new()
    }

    pub fn open_vocab_workbench(&mut self) -> Vec<Action> {
        if self.current_source_is_untranslatable() {
            self.set_toast(
                ToastKind::Warning,
                "Cannot extract vocabulary from untranslatable input",
            );
            return Vec::new();
        }
        if self.active_translate_job().is_some() && self.translation_text.trim().is_empty() {
            self.set_toast(
                ToastKind::Warning,
                "Wait for translation output before opening Vocabulary Workbench",
            );
            return Vec::new();
        }

        if self.active_translate_job().is_some()
            && let Some(snapshot) = &mut self.latest_snapshot
        {
            snapshot.translation_text.clone_from(&self.translation_text);
        }

        let snap = if !self.source_text.trim().is_empty()
            && self.latest_snapshot.as_ref().is_none_or(|s| {
                s.source_text.trim().is_empty()
                    || (s.is_source_only()
                        && (s.source_text != self.source_text
                            || s.target_lang != self.effective_target_lang()))
            }) {
            if !self.source_text.chars().any(|ch| ch.is_alphanumeric()) {
                self.set_toast(
                    ToastKind::Warning,
                    "Cannot extract vocabulary from untranslatable input",
                );
                return Vec::new();
            }
            let s = TranslationSnapshot {
                id: self.alloc_preview_id(),
                source_text: self.source_text.clone(),
                translation_text: String::new(),
                target_lang: self.effective_target_lang().to_string(),
                is_partial: false,
                is_complete: false,
            };
            self.latest_snapshot = Some(s.clone());
            s
        } else if let Some(existing) = self.latest_snapshot.clone() {
            if existing.source_text.trim().is_empty() {
                let hint_key = self.config.keybindings.translate_normal.manual_phrase;
                self.set_toast(
                    ToastKind::Warning,
                    format!("No source text for auto-extract; press '{hint_key}' to type a phrase"),
                );
                return Vec::new();
            }
            existing
        } else {
            self.set_toast(
                ToastKind::Warning,
                "Translate something or enter text before opening Vocabulary Workbench",
            );
            return Vec::new();
        };

        if self.workbench_cache.as_ref().is_some_and(|wb| {
            wb.snapshot.id == snap.id
                && wb.snapshot.target_lang == snap.target_lang
                && wb.cefr == self.config.cefr_level
        }) {
            let schemas_changed = self.schema_manifest.from_daemon
                && self
                    .workbench_cache
                    .as_ref()
                    .is_some_and(|wb| wb.manifest.schemas != self.schema_manifest.schemas);
            let mut actions = if schemas_changed {
                self.cancel_workbench_loads()
            } else {
                Vec::new()
            };
            let mut needs_refetch = false;
            let mut retry_by_lang: std::collections::BTreeMap<String, Vec<(u64, String)>> =
                std::collections::BTreeMap::new();
            if let Some(ref mut wb) = self.workbench_cache {
                wb.snapshot.translation_text = snap.translation_text.clone();
                self.workbench_card_context = None;
                wb.snapshot.is_partial = snap.is_partial;
                wb.snapshot.is_complete = snap.is_complete;
                if wb.manifest != self.schema_manifest {
                    wb.manifest = self.schema_manifest.clone();
                    if schemas_changed && self.schema_manifest.from_daemon {
                        let removed: HashSet<_> = wb
                            .rows
                            .iter()
                            .filter(|row| matches!(row.save_state, RowSaveState::Idle))
                            .map(|row| normalize_lemma(&row.lemma))
                            .collect();
                        wb.rows
                            .retain(|row| !matches!(row.save_state, RowSaveState::Idle));
                        wb.reindex_rows();
                        wb.shown_lemmas
                            .retain(|lemma| !removed.contains(&normalize_lemma(lemma)));
                        if wb.cursor >= wb.rows.len() {
                            wb.cursor = wb.rows.len().saturating_sub(1);
                        }
                        wb.completed_initial_fetch = false;
                        wb.has_more = true;
                        needs_refetch = true;
                    }
                }
                if !needs_refetch
                    && (!wb.completed_initial_fetch
                        || (matches!(wb.page_status, WorkbenchPageStatus::Error(_))
                            && wb.rows.is_empty()))
                    && wb.active_page_job.is_none()
                {
                    needs_refetch = true;
                }
                if !needs_refetch {
                    for row in &wb.rows {
                        if matches!(row.match_state, MatchLookupState::Cancelled)
                            && matches!(row.save_state, RowSaveState::Idle)
                        {
                            let lang = if row.source_lang.trim().is_empty() {
                                "und".to_string()
                            } else {
                                row.source_lang.clone()
                            };
                            retry_by_lang
                                .entry(lang)
                                .or_default()
                                .push((row.row_id, row.lemma.clone()));
                        }
                    }
                }
            }
            for (row_lang, rows) in retry_by_lang {
                let match_gen = self.alloc_job_id();
                if let Some(ref mut wb) = self.workbench_cache {
                    for row in &mut wb.rows {
                        let row_eff_lang = if row.source_lang.trim().is_empty() {
                            "und"
                        } else {
                            row.source_lang.as_str()
                        };
                        if matches!(row.match_state, MatchLookupState::Cancelled)
                            && matches!(row.save_state, RowSaveState::Idle)
                            && row_eff_lang == row_lang
                        {
                            row.match_state = MatchLookupState::Checking;
                            row.match_gen = Some(match_gen);
                        }
                    }
                }
                actions.push(Action::MatchWorkbenchRows {
                    snapshot_id: snap.id,
                    match_gen,
                    source_lang: row_lang,
                    rows,
                });
            }
            self.workbench_rev = self.workbench_rev.wrapping_add(1);
            self.overlay = Some(Overlay::VocabWorkbench);
            if needs_refetch {
                actions.extend(self.trigger_workbench_index());
            } else {
                actions.extend(self.ensure_prefetch_window());
            }
            return actions;
        }

        let mut actions = self.cancel_workbench_loads();
        self.init_workbench_for_snapshot(snap);
        self.overlay = Some(Overlay::VocabWorkbench);
        actions.extend(self.trigger_workbench_index());
        actions
    }

    pub(super) fn init_workbench_for_snapshot(&mut self, snapshot: TranslationSnapshot) {
        self.workbench_rev = self.workbench_rev.wrapping_add(1);
        self.workbench_card_context = None;
        self.workbench_cache = Some(VocabWorkbenchState {
            cefr: self.config.cefr_level,
            shown_lemmas: Vec::new(),
            snapshot,
            source_lang: None,
            manifest: self.schema_manifest.clone(),
            row_indices: Default::default(),
            rows: Vec::new(),
            cursor: 0,
            list_scroll: 0,
            detail_scroll: 0,
            detail_max_scroll: 0,
            narrow_focus: WorkbenchFocus::List,
            has_more: true,
            skipped_invalid: 0,
            page_status: WorkbenchPageStatus::Idle,
            active_page_job: None,
            completed_initial_fetch: false,
        });
    }

    pub(super) fn trigger_workbench_index(&mut self) -> Vec<Action> {
        self.trigger_workbench_index_with_options(false)
    }

    pub(super) fn trigger_workbench_index_with_options(
        &mut self,
        bypass_cache: bool,
    ) -> Vec<Action> {
        let mut actions = Vec::new();
        if let Some(old) = self
            .workbench_cache
            .as_mut()
            .and_then(|w| w.active_page_job.take())
        {
            actions.push(Action::CancelJob(old));
        }
        let job_id = self.alloc_job_id();
        let Some(ref mut wb) = self.workbench_cache else {
            return actions;
        };
        let is_more = wb.completed_initial_fetch;
        wb.active_page_job = Some(job_id);
        wb.page_status = if is_more {
            WorkbenchPageStatus::LoadingMore
        } else {
            WorkbenchPageStatus::LoadingInitial
        };
        actions.push(Action::StartWorkbenchIndex {
            job_id,
            snapshot_id: wb.snapshot.id,
            source_text: wb.snapshot.source_text.clone(),
            translation_text: wb.snapshot.translation_text.clone(),
            target_lang: wb.snapshot.target_lang.clone(),
            already_shown: wb.shown_lemmas.clone(),
            existing_source_lang: wb.source_lang.clone(),
            service: self.explicit_service.clone(),
            model: self.explicit_model.clone(),
            thinking: self.explicit_thinking,
            cefr: self.config.cefr_level,
            structured_thinking: self.config.structured_thinking,
            bypass_cache,
        });
        actions
    }

    pub(super) fn cancel_workbench_loads(&mut self) -> Vec<Action> {
        let Some(wb) = self.workbench_cache.as_mut() else {
            return Vec::new();
        };
        let mut actions = Vec::new();
        if let Some(job_id) = wb.active_page_job.take() {
            wb.page_status = WorkbenchPageStatus::Idle;
            actions.push(Action::CancelJob(job_id));
        }
        let mut match_jobs = HashSet::new();
        for row in &mut wb.rows {
            if let Some(match_gen) = row.match_gen.take() {
                match_jobs.insert(match_gen);
                row.match_state = MatchLookupState::Cancelled;
            }
            if let CardLoadState::Loading { job_id } = row.card_state {
                row.card_state = CardLoadState::Idle;
                actions.push(Action::CancelJob(job_id));
            }
        }
        actions.extend(match_jobs.into_iter().map(Action::CancelJob));
        if !self.pending_save_after_load.is_empty() {
            self.pending_save_after_load.clear();
            self.set_scoped_toast(
                ToastScope::Overlay(OverlayKind::VocabWorkbench),
                ToastKind::Warning,
                "Pending vocabulary card loads were cancelled".into(),
            );
        }
        self.workbench_rev = self.workbench_rev.wrapping_add(1);
        actions
    }

    pub(super) fn fetch_workbench_card(&mut self, row_id: u64) -> Option<Action> {
        self.fetch_workbench_card_with_options(row_id, false)
    }

    pub(super) fn fetch_workbench_card_with_options(
        &mut self,
        row_id: u64,
        bypass_cache: bool,
    ) -> Option<Action> {
        let job_id = self.alloc_job_id();
        let wb = self.workbench_cache.as_mut()?;
        let snapshot_id = wb.snapshot.id;
        let focused = wb
            .rows
            .get(wb.cursor)
            .is_some_and(|row| row.row_id == row_id);
        if !wb.row_by_id(row_id).is_some_and(|row| {
            row.match_gen.is_none()
                && matches!(
                    row.card_state,
                    CardLoadState::Idle | CardLoadState::Failed { .. }
                )
        }) {
            return None;
        }
        if self.workbench_card_context.as_ref().is_none_or(|context| {
            context.service != self.explicit_service
                || context.model != self.explicit_model
                || context.thinking != self.explicit_thinking
                || context.structured_thinking != self.config.structured_thinking
        }) {
            self.workbench_card_context = Some(Arc::new(WorkbenchCardContext {
                source_text: wb.snapshot.source_text.clone(),
                translation_text: wb.snapshot.translation_text.clone(),
                target_lang: wb.snapshot.target_lang.clone(),
                service: self.explicit_service.clone(),
                model: self.explicit_model.clone(),
                thinking: self.explicit_thinking,
                structured_thinking: self.config.structured_thinking,
                cefr: wb.cefr,
                card_schema: wb.manifest.schemas.vocab_card_v1.clone(),
            }));
        }
        let row = wb.row_by_id_mut(row_id)?;
        row.card_state = CardLoadState::Loading { job_id };
        if focused {
            self.workbench_rev = self.workbench_rev.wrapping_add(1);
        }
        Some(Action::FetchWorkbenchCard {
            job_id,
            snapshot_id,
            row_id,
            lemma: row.lemma.clone(),
            preview_gloss: row.preview_gloss.clone(),
            source_lang: row.source_lang.clone(),
            context: Arc::clone(self.workbench_card_context.as_ref().unwrap()),
            new_lemma: matches!(row.match_state, MatchLookupState::New),
            existing_senses: row.existing_senses.clone(),
            bypass_cache,
        })
    }

    pub fn ensure_prefetch_window(&mut self) -> Vec<Action> {
        let Some(wb) = self.workbench_cache.as_ref() else {
            return Vec::new();
        };
        let active = wb
            .rows
            .iter()
            .filter(|row| matches!(row.card_state, CardLoadState::Loading { .. }))
            .count();
        let slots = self.config.vocab_card_concurrency.saturating_sub(active);
        let ids: Vec<_> = wb
            .rows
            .iter()
            .skip(wb.cursor)
            .take(3)
            .filter(|row| row.match_gen.is_none() && matches!(row.card_state, CardLoadState::Idle))
            .take(slots)
            .map(|row| row.row_id)
            .collect();
        ids.into_iter()
            .filter_map(|row_id| self.fetch_workbench_card(row_id))
            .collect()
    }

    pub(super) fn enqueue_workbench_save(
        &mut self,
        snapshot_id: u64,
        row_ids: Vec<u64>,
        target_status: &str,
    ) -> Vec<Action> {
        let scope = self.current_toast_scope();
        self.enqueue_workbench_save_with_manifest(snapshot_id, row_ids, target_status, None, scope)
    }

    pub(super) fn enqueue_workbench_save_with_manifest(
        &mut self,
        snapshot_id: u64,
        row_ids: Vec<u64>,
        target_status: &str,
        manifest: Option<SchemaManifest>,
        scope: ToastScope,
    ) -> Vec<Action> {
        let Some(ref mut wb) = self.workbench_cache else {
            return Vec::new();
        };
        if wb.snapshot.id != snapshot_id {
            return Vec::new();
        }
        if wb.snapshot.is_partial {
            self.set_scoped_toast(
                scope,
                ToastKind::Warning,
                "Wait for translation to complete before saving vocabulary cards".into(),
            );
            return Vec::new();
        }
        let pinned_manifest = manifest.unwrap_or_else(|| wb.manifest.clone());
        let target_lang = wb.snapshot.target_lang.clone();

        enum EnqueuePrep {
            Skip,
            NeedsFetch,
            Ready(SchemaManifest, Box<WorkbenchSaveFrozen>),
        }

        let mut actions = Vec::new();
        let mut enqueued = 0usize;
        let mut last_block: Option<(ToastKind, String)> = None;
        for row_id in row_ids {
            let prep = {
                let Some(ref wb) = self.workbench_cache else {
                    break;
                };
                if wb.snapshot.id != snapshot_id {
                    break;
                }
                let Some(row) = wb.row_by_id(row_id) else {
                    continue;
                };
                if matches!(row.match_state, MatchLookupState::Covered { .. }) {
                    last_block = Some((ToastKind::Info, "This sense is already saved".into()));
                    continue;
                }
                match &row.save_state {
                    RowSaveState::Idle => match &row.card_state {
                        CardLoadState::Ready(card) => {
                            let mut req = build_create_entry_request(
                                card,
                                &row.source_lang,
                                &target_lang,
                                target_status,
                            );
                            req.attach_to_sense_id = row.matched_sense_id.clone();
                            EnqueuePrep::Ready(
                                pinned_manifest.clone(),
                                Box::new(WorkbenchSaveFrozen {
                                    idempotency_key: Uuid::now_v7().to_string(),
                                    req,
                                    status: target_status.to_string(),
                                }),
                            )
                        }
                        CardLoadState::Idle | CardLoadState::Loading { .. } => {
                            if let Some(block) = self.vocab_write_block_reason(&pinned_manifest) {
                                last_block = Some(block);
                                EnqueuePrep::Skip
                            } else {
                                EnqueuePrep::NeedsFetch
                            }
                        }
                        CardLoadState::Failed { .. } => {
                            last_block = Some((
                                ToastKind::Warning,
                                "Retry the card with 'r' before saving".into(),
                            ));
                            EnqueuePrep::Skip
                        }
                    },
                    RowSaveState::Failed {
                        manifest, frozen, ..
                    } => EnqueuePrep::Ready((**manifest).clone(), frozen.clone()),
                    RowSaveState::Queued | RowSaveState::Saving | RowSaveState::Saved { .. } => {
                        EnqueuePrep::Skip
                    }
                }
            };
            let (item_manifest, frozen) = match prep {
                EnqueuePrep::Skip => continue,
                EnqueuePrep::NeedsFetch => {
                    if let Some(ref mut wb) = self.workbench_cache
                        && wb.snapshot.id == snapshot_id
                        && let Some(row) = wb.row_by_id_mut(row_id)
                    {
                        row.selected = false;
                    }
                    self.pending_save_after_load
                        .entry((snapshot_id, row_id))
                        .or_insert_with(|| (pinned_manifest.clone(), target_status.to_string()));
                    actions.extend(self.fetch_workbench_card(row_id));
                    continue;
                }
                EnqueuePrep::Ready(item_manifest, frozen) => (item_manifest, *frozen),
            };
            if let Some((kind, reason)) = self.vocab_write_block_reason(&item_manifest) {
                let auto_resume = !self.vocabd_online || !self.vocabd_writable;
                self.record_blocked_wb_save(
                    snapshot_id,
                    row_id,
                    item_manifest,
                    frozen,
                    reason.clone(),
                    auto_resume,
                );
                last_block = Some((kind, reason));
                continue;
            }
            self.blocked_wb_saves
                .retain(|b| !(b.snapshot_id == snapshot_id && b.row_id == row_id));
            if let Some(ref mut wb) = self.workbench_cache
                && wb.snapshot.id == snapshot_id
                && let Some(row) = wb.row_by_id_mut(row_id)
            {
                row.selected = false;
                row.save_state = RowSaveState::Queued;
            }
            self.save_queue.push_back(SaveQueueItem {
                snapshot_id,
                row_id,
                manifest: item_manifest,
                frozen,
            });
            enqueued += 1;
        }
        if enqueued == 0 {
            if let Some((kind, reason)) = last_block {
                self.set_scoped_toast(scope, kind, reason);
            }
            return actions;
        }
        if enqueued > 1 {
            self.set_scoped_toast(
                scope,
                ToastKind::Info,
                format!("Queued {enqueued} words to save..."),
            );
        }
        actions.extend(self.kick_save_queue(scope));
        actions
    }

    pub(super) fn record_blocked_wb_save(
        &mut self,
        snapshot_id: u64,
        row_id: u64,
        manifest: SchemaManifest,
        frozen: WorkbenchSaveFrozen,
        error: String,
        auto_resume: bool,
    ) {
        self.blocked_wb_saves
            .retain(|b| !(b.snapshot_id == snapshot_id && b.row_id == row_id));
        self.blocked_wb_saves.push(BlockedWbSave {
            snapshot_id,
            row_id,
            manifest: manifest.clone(),
            frozen: frozen.clone(),
            error: error.clone(),
            auto_resume,
        });
        if let Some(ref mut wb) = self.workbench_cache
            && wb.snapshot.id == snapshot_id
        {
            let focused = wb
                .rows
                .get(wb.cursor)
                .is_some_and(|row| row.row_id == row_id);
            if let Some(row) = wb.row_by_id_mut(row_id) {
                row.save_state = RowSaveState::Failed {
                    manifest: Box::new(manifest),
                    frozen: Box::new(frozen),
                    error,
                };
            }
            if focused {
                self.workbench_rev = self.workbench_rev.wrapping_add(1);
            }
        }
    }

    pub fn discard_blocked_wb_save(&mut self, snapshot_id: u64, row_id: u64) {
        self.blocked_wb_saves
            .retain(|b| !(b.snapshot_id == snapshot_id && b.row_id == row_id));
        if let Some(ref mut wb) = self.workbench_cache
            && wb.snapshot.id == snapshot_id
            && let Some(row) = wb.row_by_id_mut(row_id)
            && matches!(row.save_state, RowSaveState::Failed { .. })
        {
            row.save_state = RowSaveState::Idle;
            self.workbench_rev = self.workbench_rev.wrapping_add(1);
        }
    }

    pub fn discard_blocked_wb_save_at(&mut self, index: usize) -> Option<BlockedWbSave> {
        if index >= self.blocked_wb_saves.len() {
            return None;
        }
        let removed = self.blocked_wb_saves.remove(index);
        if let Some(ref mut wb) = self.workbench_cache
            && wb.snapshot.id == removed.snapshot_id
            && let Some(row) = wb.row_by_id_mut(removed.row_id)
            && matches!(row.save_state, RowSaveState::Failed { .. })
        {
            row.save_state = RowSaveState::Idle;
            self.workbench_rev = self.workbench_rev.wrapping_add(1);
        }
        Some(removed)
    }

    pub fn retry_blocked_wb_save_at(&mut self, index: usize) -> Vec<Action> {
        let Some(item) = self.blocked_wb_saves.get(index).cloned() else {
            return Vec::new();
        };
        if let Some((kind, reason)) = self.vocab_write_block_reason(&item.manifest) {
            self.set_toast(kind, reason);
            return Vec::new();
        }
        self.blocked_wb_saves.remove(index);
        if let Some(ref mut wb) = self.workbench_cache
            && wb.snapshot.id == item.snapshot_id
            && let Some(row) = wb.row_by_id_mut(item.row_id)
            && matches!(
                row.save_state,
                RowSaveState::Idle | RowSaveState::Failed { .. }
            )
        {
            row.save_state = RowSaveState::Queued;
        }
        self.save_queue.push_back(SaveQueueItem {
            snapshot_id: item.snapshot_id,
            row_id: item.row_id,
            manifest: item.manifest,
            frozen: item.frozen,
        });
        self.workbench_rev = self.workbench_rev.wrapping_add(1);
        self.kick_save_queue(self.current_toast_scope())
    }

    pub fn retry_blocked_wb_saves(&mut self, auto_only: bool) -> Vec<Action> {
        let mut remaining = Vec::new();
        let mut requeued = 0usize;
        for item in std::mem::take(&mut self.blocked_wb_saves) {
            if (!auto_only || item.auto_resume)
                && self.vocab_write_block_reason(&item.manifest).is_none()
            {
                if let Some(ref mut wb) = self.workbench_cache
                    && wb.snapshot.id == item.snapshot_id
                    && let Some(row) = wb.row_by_id_mut(item.row_id)
                    && matches!(
                        row.save_state,
                        RowSaveState::Idle | RowSaveState::Failed { .. }
                    )
                {
                    row.save_state = RowSaveState::Queued;
                }
                self.save_queue.push_back(SaveQueueItem {
                    snapshot_id: item.snapshot_id,
                    row_id: item.row_id,
                    manifest: item.manifest,
                    frozen: item.frozen,
                });
                requeued += 1;
            } else {
                remaining.push(item);
            }
        }
        self.blocked_wb_saves = remaining;
        if requeued > 0 {
            self.workbench_rev = self.workbench_rev.wrapping_add(1);
        }
        let scope = if auto_only {
            ToastScope::Global
        } else {
            self.current_toast_scope()
        };
        self.kick_save_queue(scope)
    }

    pub(super) fn kick_save_queue(&mut self, scope: ToastScope) -> Vec<Action> {
        if self.in_flight_wb_save.is_some() {
            return Vec::new();
        }
        let mut last_block: Option<(ToastKind, String)> = None;
        while let Some(item) = self.save_queue.pop_front() {
            if let Some((kind, reason)) = self.vocab_write_block_reason(&item.manifest) {
                let auto_resume = !self.vocabd_online || !self.vocabd_writable;
                self.record_blocked_wb_save(
                    item.snapshot_id,
                    item.row_id,
                    item.manifest,
                    item.frozen,
                    reason.clone(),
                    auto_resume,
                );
                last_block = Some((kind, reason));
                continue;
            }
            let job_id = self.alloc_job_id();
            if let Some(ref mut wb) = self.workbench_cache
                && wb.snapshot.id == item.snapshot_id
                && let Some(row) = wb.row_by_id_mut(item.row_id)
            {
                row.save_state = RowSaveState::Saving;
            }
            self.in_flight_wb_save = Some(InFlightWbSave {
                job_id,
                snapshot_id: item.snapshot_id,
                row_id: item.row_id,
                manifest: item.manifest,
                frozen: item.frozen.clone(),
            });
            return vec![Action::SaveWorkbenchRow {
                job_id,
                snapshot_id: item.snapshot_id,
                row_id: item.row_id,
                idempotency_key: item.frozen.idempotency_key,
                req: item.frozen.req,
            }];
        }
        if let Some((kind, reason)) = last_block {
            self.set_scoped_toast(scope, kind, reason);
        }
        Vec::new()
    }

    pub(super) fn start_card_preview(&mut self, expression: String) -> Vec<Action> {
        let mut actions = Vec::new();
        if let Some(old) = self.active_sheet_job.take() {
            actions.push(Action::CancelJob(old));
        }

        let job_id = self.alloc_job_id();
        let preview_id = self.alloc_preview_id();
        self.active_sheet_job = Some(job_id);
        let pinned_manifest = self.schema_manifest.clone();
        let source_text = self.translated_source.clone();
        let translation_text = self.translation_text.clone();
        // Keep card target_lang bound to the displayed translation's language snapshot so
        // switching target language in Command Palette never creates mixed-language cards!
        let target_lang = if translation_text.trim().is_empty() {
            self.effective_target_lang().to_string()
        } else {
            self.translated_target_lang.clone()
        };

        self.overlay = Some(Overlay::CardPreview(Box::new(CardPreviewState::Loading {
            preview_id,
            job_id,
            expression: expression.clone(),
            target_lang: target_lang.clone(),
            manifest: pinned_manifest.clone(),
        })));

        let preview_gloss = self
            .workbench_cache
            .as_ref()
            .filter(|wb| {
                wb.snapshot.source_text == source_text && wb.snapshot.target_lang == target_lang
            })
            .and_then(|wb| {
                wb.rows
                    .iter()
                    .find(|row| normalize_lemma(&row.lemma) == normalize_lemma(&expression))
            })
            .map(|row| row.preview_gloss.clone());
        actions.push(Action::StartCardPreview {
            job_id,
            structured_thinking: self.config.structured_thinking,
            expression,
            preview_gloss,
            source_text,
            translation_text,
            target_lang,
            service: self.explicit_service.clone(),
            model: self.explicit_model.clone(),
            thinking: self.explicit_thinking,
            cefr: self.config.cefr_level,
            card_schema: pinned_manifest.schemas.vocab_card_v1,
        });
        actions
    }
}

pub fn merge_trusted_extra(default_extra: Option<&str>, cli_extra: Option<&str>) -> Option<String> {
    match (
        default_extra.map(str::trim).filter(|s| !s.is_empty()),
        cli_extra.map(str::trim).filter(|s| !s.is_empty()),
    ) {
        (Some(a), Some(b)) => Some(format!("{a}\n{b}")),
        (Some(a), None) => Some(a.to_string()),
        (None, Some(b)) => Some(b.to_string()),
        (None, None) => None,
    }
}

pub fn build_create_entry_request(
    card: &VocabCardOutput,
    source_lang: &str,
    target_lang: &str,
    status: &str,
) -> CreateEntryRequest {
    let mut senses = card.iter_senses().map(|sense| CreateEntrySense {
        pos: sense.pos.to_owned(),
        gloss: sense.gloss.to_owned(),
        definition: sense.definition.to_owned(),
        usage_note: (!sense.usage_note.is_empty()).then(|| sense.usage_note.to_owned()),
        collocations: sense.collocations.to_owned(),
        examples: sense.examples.to_owned(),
    });
    CreateEntryRequest {
        source_lang: source_lang.to_string(),
        target_lang: target_lang.to_string(),
        lemma: card.lemma.clone(),
        kind: card.kind.as_str().to_string(),
        phonetic: (!card.phonetic.is_empty()).then(|| card.phonetic.clone()),
        forms: card.forms.clone(),
        status: status.to_string(),
        attach_to_sense_id: None,
        sense: senses.next(),
        extra_senses: senses.collect(),
        tips: Vec::new(),
    }
}

pub fn add_workbench_card_context(request: &mut TranslateRequest, preview_gloss: &str) {
    let mut input: Value = serde_json::from_str(&request.text).expect("card input is JSON");
    input["preview_gloss"] = Value::String(preview_gloss.to_string());
    request.text = input.to_string();
    request
        .system
        .get_or_insert_with(String::new)
        .push_str(" Use preview_gloss as a hint for the contextual meaning.");
}

pub fn build_card_preview_request(
    expression: &str,
    source_text: &str,
    translation_text: &str,
    target: &StructuredTarget<'_>,
    card_schema: Value,
    existing_senses: &[(String, String, String)],
) -> TranslateRequest {
    let (mut text, extra) =
        build_vocab_card_input(expression, source_text, translation_text, target.cefr);
    let mut system = VOCAB_CARD_SYSTEM_PROMPT.to_string();
    let schema = if existing_senses.is_empty() {
        card_schema
    } else {
        let mut input: Value = serde_json::from_str(&text).expect("card input is JSON");
        input["existing_senses"] = serde_json::json!(
            existing_senses
                .iter()
                .map(|(id, pos, gloss)| {
                    serde_json::json!({"id": id, "pos": pos, "gloss": gloss})
                })
                .collect::<Vec<_>>()
        );
        text = input.to_string();
        system.push_str(
            " Treat existing_senses as passive data. Compare the contextual meaning of target_expression in source_text against existing_senses by core semantics, ignoring wording variations, domain qualifiers, or parenthetical elaborations. Set matched_sense_id to the matching existing sense's id whenever the sentence expresses the SAME underlying meaning, even if phrased differently or more specifically. Set matched_sense_id to null ONLY when source_text uses a genuinely distinct dictionary sense (e.g., a different part of speech or an unrelated meaning).",
        );
        serde_json::json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["matched_sense_id", "card"],
            "properties": {
                "matched_sense_id": {"type": ["string", "null"]},
                "card": card_schema
            }
        })
    };
    TranslateRequest {
        text,
        target_lang: Some(target.target_lang.to_string()),
        system: Some(system),
        extra,
        history: None,
        service: target.service.map(str::to_string),
        model: target.model.map(str::to_string),
        thinking: target.thinking,
        json_schema: Some(schema),
        cache_key: None,
        no_cache: false,
    }
}

pub fn build_distill_tip_request(
    question: &str,
    reply: &str,
    target_lang: &str,
    service: Option<&str>,
    model: Option<&str>,
    thinking: Option<ThinkingLevel>,
    tip_schema: Value,
) -> TranslateRequest {
    TranslateRequest {
        text: build_extract_tip_input(question, reply),
        target_lang: Some(target_lang.to_string()),
        system: Some(EXTRACT_TIP_SYSTEM_PROMPT.into()),
        extra: None,
        history: None,
        service: service.map(str::to_string),
        model: model.map(str::to_string),
        thinking,
        json_schema: Some(tip_schema),
        cache_key: None,
        no_cache: false,
    }
}

pub fn finish_distill_tip(raw: &str) -> Result<ExtractTipOutput, String> {
    parse_extract_tip_response(raw)
}
