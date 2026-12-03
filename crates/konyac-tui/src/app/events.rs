use super::*;
use crate::history::{HistoryEntry, now_unix_secs};
use crate::schemas::{ParsedCardResult, SUPPORTED_VOCABD_API_VERSION, core_glosses_overlap};
use std::collections::HashSet;
use uuid::Uuid;

impl App {
    pub fn handle_app_event(&mut self, ev: AppEvent) -> Vec<Action> {
        let actions = self.handle_app_event_inner(ev);
        self.prune_stale_overlay_toast();
        actions
    }

    pub(super) fn handle_app_event_inner(&mut self, ev: AppEvent) -> Vec<Action> {
        match ev {
            AppEvent::Vocab(response) => return self.handle_vocab_response(*response),
            AppEvent::KonyacHealth { meta_gen, result } => {
                if meta_gen != self.meta_gen {
                    return Vec::new();
                }
                self.konyac_meta_gen = meta_gen;
                match result {
                    Ok(health) => {
                        self.konyac_online = true;
                        self.konyac_status_msg = Some(format!("v{}", health.version));
                        self.daemon_default_target_lang = health.target_lang;
                        if self.explicit_target_lang.is_none() && self.translation_text.is_empty() {
                            self.translated_target_lang = self.daemon_default_target_lang.clone();
                        }
                        self.services = health.services;

                        // Reconcile explicit service/model if removed on SIGHUP hot-reload
                        if let Some(ref svc) = self.explicit_service {
                            match self.services.iter().find(|s| &s.name == svc) {
                                None => {
                                    self.set_global_toast(
                                        ToastKind::Warning,
                                        format!(
                                            "Service '{svc}' removed from daemon; falling back to default"
                                        ),
                                    );
                                    self.explicit_service = None;
                                    self.explicit_model = None;
                                }
                                Some(info) => {
                                    if let Some(ref mdl) = self.explicit_model
                                        && !info.models.iter().any(|m| m == mdl)
                                    {
                                        self.set_global_toast(
                                            ToastKind::Warning,
                                            format!(
                                                "Model '{mdl}' removed from '{svc}'; falling back to default"
                                            ),
                                        );
                                        self.explicit_model = None;
                                    }
                                }
                            }
                        }
                    }
                    Err(err) => {
                        self.konyac_online = false;
                        self.konyac_status_msg = Some(err);
                    }
                }
            }
            AppEvent::VocabdSnapshot {
                meta_gen,
                health,
                schema,
            } => {
                if meta_gen != self.meta_gen {
                    return Vec::new();
                }
                self.vocabd_meta_gen = meta_gen;
                match health {
                    Ok(h) => {
                        self.vocabd_online = true;
                        self.vocabd_due_count = Some(h.due_count);
                        self.vocabd_status_msg = None;

                        self.vocab.supported = h.api_version == SUPPORTED_VOCABD_API_VERSION;
                        if !self.vocab.supported {
                            self.vocabd_writable = false;
                            let reason = format!(
                                "Unsupported konyac-vocabd api_version {} (expected {SUPPORTED_VOCABD_API_VERSION})",
                                h.api_version
                            );
                            self.vocab_writes_blocked_reason = Some(reason.clone());
                            self.set_global_toast(ToastKind::Warning, reason);
                            return Vec::new();
                        }

                        self.vocab.apply_health(&h);
                        let mut refresh = self.refresh_vocab_views();
                        match schema {
                            Some(Ok(manifest)) => {
                                if manifest.manifest_etag != h.schema_manifest_etag {
                                    self.vocabd_writable = false;
                                    let reason = "konyac-vocabd manifest ETag mismatch — refresh before saving".to_string();
                                    self.vocab_writes_blocked_reason = Some(reason.clone());
                                    self.set_global_toast(ToastKind::Warning, reason);
                                } else {
                                    self.schema_manifest = manifest;
                                    self.vocabd_writable = true;
                                    self.vocab_writes_blocked_reason = None;
                                    if !self.blocked_wb_saves.is_empty() {
                                        refresh.extend(self.retry_blocked_wb_saves(true));
                                    }
                                }
                            }
                            Some(Err(err)) => {
                                self.vocabd_writable = false;
                                self.vocab_writes_blocked_reason = Some(err.clone());
                                self.set_global_toast(
                                    ToastKind::Warning,
                                    format!("Wordbook schema mismatch (writes disabled): {err}"),
                                );
                            }
                            None => {
                                self.vocabd_writable = false;
                            }
                        }
                        return refresh;
                    }
                    Err(err) => {
                        self.vocabd_online = false;
                        self.vocabd_writable = false;
                        self.vocabd_due_count = None;
                        self.vocabd_status_msg = Some(err);
                    }
                }
            }
            AppEvent::TranslateChunk { job_id, chunk } => {
                if self.active_translate_job() == Some(job_id) {
                    self.translate_prefix
                        .push(&chunk, &mut self.translation_text);
                }
            }
            AppEvent::TranslateUntranslatable { job_id, message } => {
                if self.active_translate_job() == Some(job_id) {
                    return self.reject_streamed_translation(message);
                }
            }
            AppEvent::TranslateDone { job_id } => {
                if self.active_translate_job() == Some(job_id) {
                    if let PrefixEnd::Rejected(message) = self
                        .translate_prefix
                        .finish(&mut self.translation_text, false)
                    {
                        return self.reject_streamed_translation(message);
                    }
                    self.translation_stream = StreamState::Done;
                    self.reconcile_translation_snapshots(true);
                    let mut actions = Vec::new();
                    if !self.translation_text.trim().is_empty() {
                        let entry = HistoryEntry {
                            id: Uuid::now_v7().to_string(),
                            timestamp_secs: now_unix_secs(),
                            source_text: self.translated_source.clone(),
                            translation_text: self.translation_text.clone(),
                            target_lang: self.translated_target_lang.clone(),
                            model: self.effective_model().map(str::to_string),
                            followup_turns: Vec::new(),
                            translation_complete: true,
                        };
                        self.active_history_id = Some(entry.id.clone());
                        self.upsert_history_in_memory(entry.clone());
                        let seq = self.alloc_history_seq();
                        self.pending_history_ops
                            .push_back(PendingHistoryOp::Upsert {
                                seq,
                                entry: entry.clone(),
                                max_entries: self.config.history_max_entries,
                            });
                        actions.push(Action::UpsertHistory {
                            seq,
                            entry,
                            max_entries: self.config.history_max_entries,
                        });
                    }
                    if self.config.auto_extract
                        && self.translated_source_gen == self.source_gen
                        && let Some(snap) = self.latest_snapshot.clone()
                        && !snap.source_text.trim().is_empty()
                        && self
                            .workbench_cache
                            .as_ref()
                            .is_none_or(|w| w.snapshot.id != snap.id)
                    {
                        self.init_workbench_for_snapshot(snap);
                        actions.extend(self.trigger_workbench_index());
                    }
                    return actions;
                }
            }
            AppEvent::TranslateError { job_id, error } => {
                if self.active_translate_job() == Some(job_id) {
                    if !self.handle_translate_interrupt() {
                        self.translation_stream = StreamState::Error(error.clone());
                        self.reconcile_translation_snapshots(false);
                        // Result card renders the full error body only when empty and visible;
                        // surface a global toast otherwise so mid-stream/background errors stay visible.
                        if !self.translation_text.is_empty()
                            || self.view != View::Translate
                            || self.overlay.is_some()
                        {
                            self.set_global_toast(ToastKind::Error, error);
                        }
                    } else {
                        self.set_global_toast(ToastKind::Error, error);
                    }
                }
            }
            AppEvent::FollowupChunk { job_id, chunk } => {
                if self.followup_session().active_job == Some(job_id)
                    && let Some(turn) = self.followup_session_mut().turns.last_mut()
                {
                    turn.answer.push_str(&chunk);
                    self.invalidate_last_followup_render();
                }
            }
            AppEvent::FollowupDone { job_id } => {
                if self.followup_session().active_job == Some(job_id) {
                    self.followup_session_mut().active_job = None;
                    if let Some(turn) = self.followup_session_mut().turns.last_mut() {
                        turn.complete = true;
                        self.invalidate_last_followup_render();
                    }
                    if self.followup_origin == FollowupOrigin::Translate
                        && !self.translation_text.trim().is_empty()
                    {
                        let turns: Vec<(String, String)> = self
                            .followup_session()
                            .turns
                            .iter()
                            .filter(|t| t.complete && !t.answer.trim().is_empty())
                            .map(|t| (t.question.clone(), t.answer.clone()))
                            .collect();
                        let id = self
                            .active_history_id
                            .get_or_insert_with(|| Uuid::now_v7().to_string())
                            .clone();
                        let entry = HistoryEntry {
                            id,
                            timestamp_secs: now_unix_secs(),
                            source_text: self.translated_source.clone(),
                            translation_text: self
                                .followup_session()
                                .base_translation
                                .clone()
                                .unwrap_or_else(|| self.translation_text.clone()),
                            target_lang: self.translated_target_lang.clone(),
                            model: self.effective_model().map(str::to_string),
                            followup_turns: turns,
                            translation_complete: self.translation_stream == StreamState::Done,
                        };
                        self.upsert_history_in_memory(entry.clone());
                        let seq = self.alloc_history_seq();
                        self.pending_history_ops
                            .push_back(PendingHistoryOp::Upsert {
                                seq,
                                entry: entry.clone(),
                                max_entries: self.config.history_max_entries,
                            });
                        return vec![Action::UpsertHistory {
                            seq,
                            entry,
                            max_entries: self.config.history_max_entries,
                        }];
                    }
                }
            }
            AppEvent::FollowupError { job_id, error } => {
                if self.followup_session().active_job == Some(job_id) {
                    self.followup_session_mut().active_job = None;
                    let attached_inline =
                        if let Some(turn) = self.followup_session_mut().turns.last_mut() {
                            turn.error = Some(error.clone());
                            self.invalidate_last_followup_render();
                            true
                        } else {
                            false
                        };
                    if !attached_inline || self.view != View::Followup || self.overlay.is_some() {
                        self.set_global_toast(ToastKind::Error, error);
                    }
                }
            }
            AppEvent::WorkbenchIndexLoaded {
                job_id,
                snapshot_id,
                result,
            } => {
                let Some(wb) = self.workbench_cache.as_mut().filter(|wb| {
                    wb.snapshot.id == snapshot_id && wb.active_page_job == Some(job_id)
                }) else {
                    return Vec::new();
                };
                wb.active_page_job = None;
                let page = match result {
                    Ok(page) => page,
                    Err(err) => {
                        wb.page_status = WorkbenchPageStatus::Error(err.clone());
                        if matches!(self.overlay, Some(Overlay::VocabWorkbench))
                            && !wb.rows.is_empty()
                        {
                            self.set_toast(
                                ToastKind::Error,
                                format!("Vocab extraction failed: {err}"),
                            );
                        }
                        return Vec::new();
                    }
                };
                wb.completed_initial_fetch = true;
                wb.page_status = WorkbenchPageStatus::Idle;
                wb.source_lang = Some(page.source_lang.clone());
                wb.skipped_invalid += page.skipped_invalid;
                let mut shown: HashSet<_> = wb
                    .shown_lemmas
                    .iter()
                    .map(|lemma| normalize_lemma(lemma))
                    .collect();
                let shown_before = shown.len();
                let match_gen = self.next_job_id;
                self.next_job_id += 1;
                let mut lookup_rows = Vec::new();
                for item in page.items {
                    let norm = normalize_lemma(&item.lemma);
                    if !shown.insert(norm.clone()) {
                        continue;
                    }
                    wb.shown_lemmas.push(item.lemma.clone());
                    let row_id = self.next_job_id;
                    self.next_job_id += 1;
                    lookup_rows.push((row_id, item.lemma.clone()));
                    wb.push_row(WorkbenchRow {
                        row_id,
                        lemma: item.lemma,
                        preview_gloss: item.gloss,
                        kind: item.kind,
                        cefr: item.cefr,
                        source_lang: page.source_lang.clone(),
                        selected: false,
                        card_state: CardLoadState::Idle,
                        stored_card: None,
                        matched_sense_id: None,
                        existing_senses: Vec::new(),
                        match_state: MatchLookupState::Checking,
                        match_gen: Some(match_gen),
                        save_state: RowSaveState::Idle,
                    });
                }
                wb.has_more = page.has_more && shown.len() > shown_before;
                self.workbench_rev = self.workbench_rev.wrapping_add(1);
                let mut actions = Vec::new();
                if !lookup_rows.is_empty() {
                    actions.push(Action::MatchWorkbenchRows {
                        snapshot_id,
                        match_gen,
                        source_lang: page.source_lang,
                        rows: lookup_rows,
                    });
                }
                if wb.rows.is_empty() && matches!(self.overlay, Some(Overlay::VocabWorkbench)) {
                    self.set_toast(
                        ToastKind::Info,
                        "No unfamiliar vocabulary found in source text",
                    );
                }
                actions.extend(self.ensure_prefetch_window());
                return actions;
            }
            AppEvent::WorkbenchCardLoaded {
                job_id,
                snapshot_id,
                row_id,
                result,
            } => {
                let Some(wb) = self
                    .workbench_cache
                    .as_mut()
                    .filter(|wb| wb.snapshot.id == snapshot_id)
                else {
                    return Vec::new();
                };
                let is_focused_row = wb.rows.get(wb.cursor).is_some_and(|r| r.row_id == row_id);
                let Some(row) = wb
                    .row_by_id_mut(row_id)
                    .filter(|row| matches!(row.card_state, CardLoadState::Loading { job_id: active } if active == job_id))
                else {
                    return Vec::new();
                };
                let pending = self.pending_save_after_load.remove(&(snapshot_id, row_id));
                if is_focused_row {
                    self.workbench_rev = self.workbench_rev.wrapping_add(1);
                }
                let mut actions = Vec::new();
                match result {
                    Ok(ParsedCardResult {
                        card,
                        mut matched_sense_id,
                    }) => {
                        if matched_sense_id.is_none() {
                            matched_sense_id = row
                                .existing_senses
                                .iter()
                                .find(|(_, _, saved)| core_glosses_overlap(saved, &card.gloss))
                                .map(|(id, _, _)| id.clone());
                        }
                        if let Some(sense_id) = matched_sense_id {
                            row.matched_sense_id = Some(sense_id);
                            row.selected = false;
                            if let MatchLookupState::InWordbook { status, .. } = &row.match_state {
                                row.match_state = MatchLookupState::Covered {
                                    status: status.clone(),
                                };
                            }
                            row.card_state = CardLoadState::Ready(
                                row.stored_card.take().unwrap_or_else(|| Box::new(card)),
                            );
                            if pending.is_some()
                                && matches!(self.overlay, Some(Overlay::VocabWorkbench))
                            {
                                self.set_scoped_toast(
                                    ToastScope::Overlay(OverlayKind::VocabWorkbench),
                                    ToastKind::Info,
                                    "This sense is already saved".into(),
                                );
                            }
                        } else {
                            row.card_state = CardLoadState::Ready(Box::new(card));
                            if let Some((manifest, status)) = pending {
                                actions.extend(self.enqueue_workbench_save_with_manifest(
                                    snapshot_id,
                                    vec![row_id],
                                    &status,
                                    Some(manifest),
                                    ToastScope::Overlay(OverlayKind::VocabWorkbench),
                                ));
                            }
                        }
                    }
                    Err(error) => {
                        row.card_state = CardLoadState::Failed {
                            error: error.clone(),
                        };
                        let inline_visible =
                            matches!(self.overlay, Some(Overlay::VocabWorkbench)) && is_focused_row;
                        if !inline_visible
                            && (pending.is_some()
                                || matches!(self.overlay, Some(Overlay::VocabWorkbench)))
                        {
                            self.set_scoped_toast(
                                ToastScope::Overlay(OverlayKind::VocabWorkbench),
                                ToastKind::Error,
                                format!("Vocabulary card failed: {error}"),
                            );
                        }
                    }
                }
                actions.extend(self.ensure_prefetch_window());
                return actions;
            }
            AppEvent::WorkbenchMatchesLoaded {
                snapshot_id,
                match_gen,
                results,
            } => {
                let Some(wb) = self
                    .workbench_cache
                    .as_mut()
                    .filter(|wb| wb.snapshot.id == snapshot_id)
                else {
                    return Vec::new();
                };
                let focused_row_id = wb.rows.get(wb.cursor).map(|row| row.row_id);
                let mut pending_rows = Vec::new();
                for (row_id, result) in results {
                    let Some(row) = wb
                        .row_by_id_mut(row_id)
                        .filter(|row| row.match_gen == Some(match_gen))
                    else {
                        continue;
                    };
                    row.match_gen = None;
                    if matches!(row.save_state, RowSaveState::Saved { .. }) {
                        continue;
                    }
                    if focused_row_id == Some(row_id) {
                        self.workbench_rev = self.workbench_rev.wrapping_add(1);
                    }
                    row.match_state = match result {
                        Ok(Some(entry)) => {
                            row.existing_senses = entry.sense_summaries();
                            let stored_card = entry.to_card(row.kind.clone()).map(Box::new);
                            if let Some((id, _, _)) =
                                row.existing_senses.iter().find(|(_, _, gloss)| {
                                    core_glosses_overlap(gloss, &row.preview_gloss)
                                })
                                && let Some(card) = stored_card
                            {
                                row.card_state = CardLoadState::Ready(card);
                                row.matched_sense_id = Some(id.clone());
                                row.stored_card = None;
                                row.selected = false;
                                self.pending_save_after_load.remove(&(snapshot_id, row_id));
                                MatchLookupState::Covered {
                                    status: entry.status,
                                }
                            } else {
                                row.stored_card = stored_card;
                                MatchLookupState::InWordbook {
                                    entry_id: entry.id,
                                    status: entry.status,
                                }
                            }
                        }
                        Ok(None) => MatchLookupState::New,
                        Err(()) => MatchLookupState::Unavailable,
                    };
                    if self
                        .pending_save_after_load
                        .contains_key(&(snapshot_id, row_id))
                    {
                        pending_rows.push(row_id);
                    }
                }
                let mut actions = Vec::new();
                actions.extend(
                    pending_rows
                        .into_iter()
                        .filter_map(|row_id| self.fetch_workbench_card(row_id)),
                );
                actions.extend(self.ensure_prefetch_window());
                return actions;
            }
            AppEvent::WorkbenchRowSaved {
                job_id,
                snapshot_id,
                row_id,
                result,
            } => {
                let Some(in_flight) = self.in_flight_wb_save.take_if(|s| s.job_id == job_id) else {
                    return Vec::new();
                };
                match result {
                    Ok(saved) => {
                        self.blocked_wb_saves
                            .retain(|b| !(b.snapshot_id == snapshot_id && b.row_id == row_id));
                        let msg = if saved.merged {
                            format!("Merged into '{}' ({})", saved.lemma, saved.status)
                        } else {
                            format!("Saved '{}' ({})", saved.lemma, saved.status)
                        };
                        self.set_global_toast(ToastKind::Success, msg);
                        if let Some(ref mut wb) = self.workbench_cache
                            && wb.snapshot.id == snapshot_id
                            && let Some(row) = wb.row_by_id_mut(row_id)
                        {
                            row.save_state = RowSaveState::Saved {
                                merged: saved.merged,
                                status: saved.status.clone(),
                            };
                            row.match_state = MatchLookupState::Covered {
                                status: saved.status,
                            };
                        }
                    }
                    Err(err) => {
                        let err_msg = err.to_string();
                        let inline_visible = matches!(self.overlay, Some(Overlay::VocabWorkbench))
                            && self.workbench_cache.as_ref().is_some_and(|wb| {
                                wb.snapshot.id == snapshot_id
                                    && wb.rows.get(wb.cursor).is_some_and(|r| {
                                        r.row_id == row_id
                                            && matches!(r.card_state, CardLoadState::Ready(_))
                                    })
                            });
                        if !inline_visible {
                            self.set_global_toast(ToastKind::Error, err_msg.clone());
                        }
                        self.record_blocked_wb_save(
                            snapshot_id,
                            row_id,
                            in_flight.manifest,
                            in_flight.frozen,
                            err_msg,
                            false,
                        );
                    }
                }
                return self.kick_save_queue(ToastScope::Global);
            }
            AppEvent::HistoryLoaded { result } => match result {
                Ok(entries) => self.set_initial_history(entries),
                Err(error) => self.set_global_toast(
                    ToastKind::Warning,
                    format!("Failed to read translation history: {error}"),
                ),
            },
            AppEvent::HistorySynced { seq, entries } => {
                self.acknowledged_history = entries;
                while self
                    .pending_history_ops
                    .front()
                    .is_some_and(|op| op.seq() <= seq)
                {
                    self.pending_history_ops.pop_front();
                }
                self.history = self.replay_pending_history_ops(&self.acknowledged_history);
                self.history_changed();
                self.clamp_history_overlay_cursor();
            }
            AppEvent::HistoryCleared { seq } => {
                self.acknowledged_history.clear();
                while self
                    .pending_history_ops
                    .front()
                    .is_some_and(|op| op.seq() <= seq)
                {
                    self.pending_history_ops.pop_front();
                }
                let had_newer_ops = !self.pending_history_ops.is_empty();
                self.history = self.replay_pending_history_ops(&self.acknowledged_history);
                self.history_changed();
                self.clamp_history_overlay_cursor();
                if !had_newer_ops {
                    self.active_history_id = None;
                    if let Some(Overlay::History(ref mut h)) = self.overlay {
                        h.cursor = 0;
                        h.scroll = 0;
                        h.preview_scroll = 0;
                        h.cancel_clear();
                    }
                    self.set_global_toast(ToastKind::Info, "Cleared translation history");
                }
            }
            AppEvent::HistoryError { seq, error } => {
                self.pending_history_ops.retain(|op| op.seq() != seq);
                self.history = self.replay_pending_history_ops(&self.acknowledged_history);
                self.history_changed();
                self.clamp_history_overlay_cursor();
                self.set_global_toast(ToastKind::Error, error);
            }
            AppEvent::CardPreviewLoaded { job_id, result } => {
                if self.active_sheet_job == Some(job_id)
                    && matches!(&self.overlay, Some(Overlay::CardPreview(s)) if matches!(s.as_ref(), CardPreviewState::Loading { .. }))
                    && let Some(Overlay::CardPreview(box_state)) = self.overlay.take()
                    && let CardPreviewState::Loading {
                        preview_id,
                        expression,
                        target_lang,
                        manifest,
                        ..
                    } = *box_state
                {
                    self.active_sheet_job = None;
                    match result {
                        Ok(CardPreviewResult {
                            parsed,
                            matches: existing_matches,
                            existing_senses,
                            source_lang,
                        }) => {
                            let crate::schemas::ParsedCardResult {
                                card,
                                matched_sense_id,
                            } = parsed;
                            self.overlay =
                                Some(Overlay::CardPreview(Box::new(CardPreviewState::Ready {
                                    preview_id,
                                    expression,
                                    source_lang,
                                    target_lang,
                                    manifest,
                                    card,
                                    matched_sense_id,
                                    existing_matches,
                                    existing_senses,
                                    scroll: 0,
                                    save_state: SaveState::Idle,
                                })));
                        }
                        Err(err) => {
                            self.overlay =
                                Some(Overlay::CardPreview(Box::new(CardPreviewState::Error {
                                    preview_id,
                                    error: err,
                                })));
                        }
                    }
                }
            }
            AppEvent::TipDistilled { job_id, result } => {
                if self.active_sheet_job == Some(job_id)
                    && matches!(&self.overlay, Some(Overlay::TipPreview(s)) if matches!(s.as_ref(), TipPreviewState::Loading { .. }))
                    && let Some(Overlay::TipPreview(box_state)) = self.overlay.take()
                    && let TipPreviewState::Loading {
                        preview_id,
                        source_text,
                        target_lang,
                        manifest,
                        ..
                    } = *box_state
                {
                    self.active_sheet_job = None;
                    match result {
                        Ok((tip, targets, source_lang, match_lookup_failed)) => {
                            let matching_existing: Vec<usize> = targets
                                .iter()
                                .enumerate()
                                .filter_map(|(idx, t)| match t {
                                    TipAttachTarget::ExistingEntry {
                                        lemma,
                                        source_lang: entry_lang,
                                        ..
                                    } => {
                                        let lemma_match = !tip.target_lemma.is_empty()
                                            && normalize_lemma(lemma)
                                                == normalize_lemma(&tip.target_lemma);
                                        let lang_match = source_lang == "und"
                                            || entry_lang.is_empty()
                                            || entry_lang.eq_ignore_ascii_case(&source_lang);
                                        (lemma_match && lang_match).then_some(idx)
                                    }
                                    _ => None,
                                })
                                .collect();
                            let existing_total = targets
                                .iter()
                                .filter(|t| matches!(t, TipAttachTarget::ExistingEntry { .. }))
                                .count();
                            let ambiguous_und = source_lang == "und"
                                && (match_lookup_failed
                                    || matching_existing.len() > 1
                                    || existing_total >= 20);
                            let exact_idx = if ambiguous_und {
                                None
                            } else {
                                matching_existing.into_iter().next()
                            };
                            let origin_target = self.word_followup_entry().and_then(|entry| targets.iter().position(|target| {
                                matches!(target, TipAttachTarget::ExistingEntry { entry_id, .. } if *entry_id == entry.id)
                            }));
                            self.tip_needs_explicit_choice =
                                origin_target.is_none() && ambiguous_und;
                            let create_idx = targets
                                .iter()
                                .position(|t| {
                                    matches!(t, TipAttachTarget::CreateWithFallbackCard { .. })
                                })
                                .unwrap_or(0);
                            let selected_target = origin_target.or(exact_idx).unwrap_or(create_idx);
                            self.overlay =
                                Some(Overlay::TipPreview(Box::new(TipPreviewState::Ready {
                                    preview_id,
                                    tip,
                                    targets,
                                    selected_target,
                                    source_text,
                                    source_lang,
                                    target_lang,
                                    manifest,
                                    scroll: 0,
                                    edit_rev: 0,
                                    editing: None,
                                    save_state: SaveState::Idle,
                                })));
                        }
                        Err(err) => {
                            self.overlay =
                                Some(Overlay::TipPreview(Box::new(TipPreviewState::Error {
                                    preview_id,
                                    error: err,
                                })));
                        }
                    }
                }
            }
            AppEvent::TipFallbackGenerated { job_id, result } => {
                return self.finish_tip_fallback(job_id, result);
            }
            AppEvent::EntrySaved { job_id, result } => {
                let Some(pending) = self.pending_save.take_if(|p| p.job_id == job_id) else {
                    return Vec::new();
                };
                match result {
                    Ok(saved) => {
                        let msg = if saved.merged {
                            format!("Merged into '{}' ({})", saved.lemma, saved.status)
                        } else {
                            format!("Saved '{}' ({})", saved.lemma, saved.status)
                        };
                        self.set_global_toast(ToastKind::Success, msg);
                        if self.overlay.as_ref().and_then(Overlay::preview_id)
                            == Some(pending.preview_id)
                        {
                            self.overlay = None;
                        }
                        return self.refresh_vocab_views();
                    }
                    Err(err) => {
                        self.apply_save_failure(pending, err.to_string());
                    }
                }
            }
            AppEvent::TipSaved { job_id, result } => {
                let Some(pending) = self.pending_save.take_if(|p| p.job_id == job_id) else {
                    return Vec::new();
                };
                match result {
                    Ok(saved) => {
                        self.set_global_toast(
                            ToastKind::Success,
                            format!("Tip attached to entry {}", saved.entry_id),
                        );
                        if self.overlay.as_ref().and_then(Overlay::preview_id)
                            == Some(pending.preview_id)
                        {
                            self.overlay = None;
                        }
                        if matches!(&self.followup_origin, FollowupOrigin::Wordbook { entry_id, .. } if entry_id == &saved.entry_id)
                        {
                            self.vocab.select_after_refresh = Some(saved.entry_id);
                        }
                        return self.refresh_vocab_views();
                    }
                    Err(err) => {
                        self.apply_save_failure(pending, err.to_string());
                    }
                }
            }
            AppEvent::ClipboardWritten {
                op_id,
                quit_after,
                result,
            } => match result {
                Ok(()) => {
                    if quit_after {
                        if self.pending_copy_quit_op == Some(op_id) {
                            self.pending_copy_quit_op = None;
                            let exported = self.pending_copy_quit_text.take().unwrap_or_default();
                            if self.has_pending_save() {
                                self.set_global_toast(
                                    ToastKind::Warning,
                                    "Copied to clipboard, but save is still in progress — wait before quitting",
                                );
                                return Vec::new();
                            }
                            if let Some(path) = self.output_file.clone() {
                                return vec![Action::WriteOutputAndQuit {
                                    path,
                                    text: exported,
                                }];
                            }
                            return vec![Action::Quit];
                        }
                    } else {
                        self.set_global_toast(ToastKind::Success, "Copied to clipboard");
                    }
                }
                Err(err) => {
                    if quit_after && self.pending_copy_quit_op == Some(op_id) {
                        self.pending_copy_quit_op = None;
                        self.pending_copy_quit_text = None;
                    }
                    self.set_global_toast(ToastKind::Error, format!("Copy failed: {err}"));
                }
            },
        }
        Vec::new()
    }
}
