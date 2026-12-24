use super::input::{remove_at_grapheme, remove_before_grapheme, remove_word_before_grapheme};
use super::*;
use crate::client::konyac::TranslateRequest;
use crate::client::vocabd::{AttachTipRequest, InitialTipPayload};
use crate::editor_layout::WrappedEditorLayout;
use crate::keymap::KeySpec;
use crate::schemas::{
    FOLLOWUP_SYSTEM_PROMPT, VocabCardOutput, WORD_FOLLOWUP_SYSTEM_PROMPT,
    build_followup_history_borrowed, build_tip_fallback_card_request,
    build_word_followup_history_borrowed,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use unicode_segmentation::UnicodeSegmentation;
use uuid::Uuid;

impl App {
    pub(super) fn handle_followup_normal_key(
        &mut self,
        spec: KeySpec,
        is_repeat: bool,
        matched: &mut bool,
    ) -> Vec<Action> {
        let was_pending_g = self.pending_g;
        self.pending_g = false;
        let help_key = KeySpec::char('?');
        if spec == help_key && self.config.keybindings.followup_alias_available(help_key) {
            if !is_repeat {
                self.overlay = Some(Overlay::Help { scroll: 0 });
            }
            return Vec::new();
        }
        if spec == KeySpec::char('g') && self.config.keybindings.followup_alias_available(spec) {
            if was_pending_g {
                self.followup_session_mut().selected = 0;
                self.followup_session_mut().scroll = 0;
                self.followup_session_mut().follow_tail = false;
            } else {
                self.pending_g = true;
            }
            return Vec::new();
        }
        if spec == KeySpec::char('G') && self.config.keybindings.followup_alias_available(spec) {
            if !self.followup_session().turns.is_empty() {
                self.followup_session_mut().selected = self.followup_session().turns.len() - 1;
            }
            self.followup_session_mut().scroll = self.followup_session().max_scroll;
            self.followup_session_mut().follow_tail = true;
            return Vec::new();
        }
        let kb = &self.config.keybindings.followup_normal;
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
                && self.config.keybindings.followup_alias_available(spec))
        {
            let vh = usize::from(self.followup_session().viewport_height.max(1));
            let scroll = usize::from(self.followup_session().scroll);
            let turn_extends_below = self
                .followup_session()
                .turn_ranges
                .get(self.followup_session().selected)
                .is_some_and(|&(_, end)| end > scroll + vh);
            if turn_extends_below {
                self.followup_session_mut().scroll = self
                    .followup_session()
                    .scroll
                    .saturating_add(1)
                    .min(self.followup_session().max_scroll);
            } else if !self.followup_session().turns.is_empty()
                && self.followup_session().selected + 1 < self.followup_session().turns.len()
            {
                self.followup_session_mut().selected += 1;
                self.ensure_selected_turn_visible();
            } else {
                self.followup_session_mut().scroll = self
                    .followup_session()
                    .scroll
                    .saturating_add(1)
                    .min(self.followup_session().max_scroll);
            }
            self.followup_session_mut().follow_tail =
                self.followup_session().scroll >= self.followup_session().max_scroll;
            return Vec::new();
        }
        if spec == kb.scroll_up
            || (spec == KeySpec::new(KeyCode::Up, KeyModifiers::NONE)
                && self.config.keybindings.followup_alias_available(spec))
        {
            let scroll = usize::from(self.followup_session().scroll);
            let turn_extends_above = self
                .followup_session()
                .turn_ranges
                .get(self.followup_session().selected)
                .is_some_and(|&(start, _)| start < scroll);
            if turn_extends_above {
                self.followup_session_mut().scroll =
                    self.followup_session().scroll.saturating_sub(1);
            } else if self.followup_session().selected > 0 {
                self.followup_session_mut().selected -= 1;
                self.ensure_selected_turn_visible();
            } else {
                self.followup_session_mut().scroll =
                    self.followup_session().scroll.saturating_sub(1);
            }
            self.followup_session_mut().follow_tail = false;
            return Vec::new();
        }
        if spec == KeySpec::char(']') && self.config.keybindings.followup_alias_available(spec) {
            if !self.followup_session().turns.is_empty()
                && self.followup_session().selected + 1 < self.followup_session().turns.len()
            {
                self.followup_session_mut().selected += 1;
                self.ensure_selected_turn_visible();
                self.followup_session_mut().follow_tail =
                    self.followup_session().scroll >= self.followup_session().max_scroll;
            }
            return Vec::new();
        }
        if spec == KeySpec::char('[') && self.config.keybindings.followup_alias_available(spec) {
            if self.followup_session().selected > 0 {
                self.followup_session_mut().selected -= 1;
                self.ensure_selected_turn_visible();
                self.followup_session_mut().follow_tail = false;
            }
            return Vec::new();
        }
        if spec == kb.half_page_down
            || (spec == KeySpec::new(KeyCode::PageDown, KeyModifiers::NONE)
                && self.config.keybindings.followup_alias_available(spec))
        {
            let step = (self.followup_session().viewport_height / 2).max(1);
            self.followup_session_mut().scroll = self
                .followup_session()
                .scroll
                .saturating_add(step)
                .min(self.followup_session().max_scroll);
            self.followup_session_mut().follow_tail =
                self.followup_session().scroll >= self.followup_session().max_scroll;
            return Vec::new();
        }
        if spec == kb.half_page_up
            || (spec == KeySpec::new(KeyCode::PageUp, KeyModifiers::NONE)
                && self.config.keybindings.followup_alias_available(spec))
        {
            let step = (self.followup_session().viewport_height / 2).max(1);
            self.followup_session_mut().scroll =
                self.followup_session().scroll.saturating_sub(step);
            self.followup_session_mut().follow_tail = false;
            return Vec::new();
        }
        if spec == kb.copy_reply {
            if let Some(turn) = self
                .followup_session()
                .turns
                .get(self.followup_session().selected)
                && !turn.answer.is_empty()
            {
                let text = turn.answer.clone();
                let op_id = self.alloc_job_id();
                return vec![Action::WriteClipboard {
                    op_id,
                    text,
                    quit_after: false,
                }];
            }
            return Vec::new();
        }
        if spec == kb.distill_tip {
            if is_repeat {
                return Vec::new();
            }
            return self.trigger_distill_tip();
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

    pub fn ensure_selected_turn_visible(&mut self) {
        let Some(&(start, end)) = self
            .followup_session()
            .turn_ranges
            .get(self.followup_session().selected)
        else {
            return;
        };
        let vh = usize::from(self.followup_session().viewport_height.max(1));
        let scroll = usize::from(self.followup_session().scroll);
        let turn_len = end.saturating_sub(start);
        let next = if turn_len >= vh || start < scroll {
            start
        } else if end > scroll + vh {
            end.saturating_sub(vh)
        } else {
            scroll
        };
        self.followup_session_mut().scroll =
            next.min(usize::from(self.followup_session().max_scroll)) as u16;
    }

    pub(super) fn handle_tip_preview_key(
        &mut self,
        state: TipPreviewState,
        spec: KeySpec,
        raw: KeyEvent,
        is_repeat: bool,
        matched: &mut bool,
    ) -> Vec<Action> {
        let kb = &self.config.keybindings.tip_preview;
        let scroll_down = self.config.keybindings.translate_normal.scroll_down;
        let scroll_up = self.config.keybindings.translate_normal.scroll_up;
        let page_down = self.config.keybindings.translate_normal.half_page_down;
        let page_up = self.config.keybindings.translate_normal.half_page_up;
        let pgdn_key = KeySpec::new(KeyCode::PageDown, KeyModifiers::NONE);
        let pgup_key = KeySpec::new(KeyCode::PageUp, KeyModifiers::NONE);
        let TipPreviewState::Ready {
            preview_id,
            mut tip,
            targets,
            mut selected_target,
            source_text,
            source_lang,
            target_lang,
            manifest,
            mut scroll,
            mut edit_rev,
            mut editing,
            save_state,
        } = state
        else {
            self.overlay = Some(Overlay::TipPreview(Box::new(state)));
            *matched = false;
            return Vec::new();
        };

        let save_tip_key = kb.save;
        let target_locked = !matches!(save_state, SaveState::Idle);
        let total_choices = targets.len();

        macro_rules! restore_tip {
            ($self:ident) => {
                $self.overlay = Some(Overlay::TipPreview(Box::new(TipPreviewState::Ready {
                    preview_id,
                    tip,
                    targets,
                    selected_target,
                    source_text,
                    source_lang,
                    target_lang,
                    manifest,
                    scroll,
                    edit_rev,
                    editing,
                    save_state,
                })));
            };
        }

        if let Some(mut edit) = editing.take() {
            if self.handle_tip_edit_key(&mut edit, spec, raw, is_repeat, matched) {
                tip.kind = edit.kind;
                tip.title = edit.title.trim().to_string();
                tip.content = edit.content.trim().to_string();
                edit_rev = edit_rev.wrapping_add(1);
                scroll = 0;
                editing = None;
            } else {
                editing = Some(edit);
            }
            restore_tip!(self);
            return Vec::new();
        }

        // Check configured save action BEFORE navigation aliases.
        if spec == save_tip_key {
            if is_repeat {
                restore_tip!(self);
                return Vec::new();
            }
            if let Some((kind, reason)) = self.vocab_write_block_reason(&manifest) {
                restore_tip!(self);
                self.set_toast(kind, reason);
                return Vec::new();
            }
            if self.tip_needs_explicit_choice {
                restore_tip!(self);
                self.set_toast(
                    ToastKind::Warning,
                    format!(
                        "Ambiguous homograph match — press ↑/↓ or {}/{} to confirm a target first",
                        scroll_up, scroll_down
                    ),
                );
                return Vec::new();
            }
            if self.pending_save.is_some() {
                restore_tip!(self);
                self.set_toast(ToastKind::Warning, "Another save is already in flight");
                return Vec::new();
            }

            let (idem_key, target, is_retry) = match save_state {
                SaveState::Saving { .. } => {
                    restore_tip!(self);
                    return Vec::new();
                }
                SaveState::Failed {
                    idempotency_key,
                    target,
                    ..
                } => (idempotency_key, target, true),
                SaveState::Idle => {
                    let title_opt = (!tip.title.is_empty()).then(|| tip.title.clone());
                    let target = match targets.get(selected_target) {
                        Some(TipAttachTarget::ExistingEntry { entry_id, .. }) => {
                            SaveTarget::TipAttach {
                                entry_id: entry_id.clone(),
                                req: AttachTipRequest {
                                    sense_id: None,
                                    kind: tip.kind.as_str().to_string(),
                                    title: title_opt,
                                    content: tip.content.clone(),
                                    source: "follow_up".into(),
                                },
                            }
                        }
                        Some(TipAttachTarget::ExistingSense {
                            entry_id, sense_id, ..
                        }) => SaveTarget::TipAttach {
                            entry_id: entry_id.clone(),
                            req: AttachTipRequest {
                                sense_id: Some(sense_id.clone()),
                                kind: tip.kind.as_str().to_string(),
                                title: title_opt,
                                content: tip.content.clone(),
                                source: "follow_up".into(),
                            },
                        },
                        create => {
                            let (lemma, source_lang) = match create {
                                Some(TipAttachTarget::CreateWithFallbackCard {
                                    lemma,
                                    source_lang,
                                }) => (lemma, source_lang),
                                _ => (&tip.target_lemma, &source_lang),
                            };
                            if lemma.trim().is_empty() {
                                restore_tip!(self);
                                self.set_toast(
                                    ToastKind::Warning,
                                    "No target lemma or matched entry selected",
                                );
                                return Vec::new();
                            }
                            SaveTarget::TipFallback(Box::new(TipFallback {
                                lemma: lemma.clone(),
                                source_lang: source_lang.clone(),
                                target_lang: target_lang.clone(),
                                tip: InitialTipPayload {
                                    kind: tip.kind.as_str().to_string(),
                                    title: title_opt,
                                    content: tip.content.clone(),
                                    source: "follow_up".into(),
                                },
                            }))
                        }
                    };
                    (Uuid::now_v7().to_string(), target, false)
                }
            };

            self.overlay = Some(Overlay::TipPreview(Box::new(TipPreviewState::Ready {
                preview_id,
                tip,
                targets,
                selected_target,
                source_text,
                source_lang,
                target_lang,
                manifest,
                scroll,
                edit_rev,
                editing: None,
                save_state: SaveState::Saving {
                    idempotency_key: idem_key.clone(),
                    target: target.clone(),
                },
            })));

            return self.start_preview_write_with_options(preview_id, idem_key, target, is_retry);
        }

        if spec == KeySpec::char('e') && !is_repeat && !target_locked {
            self.text_entry_key = Some(spec);
            editing = Some(Box::new(TipPreviewEditState::from_tip(&tip)));
            restore_tip!(self);
            return Vec::new();
        }

        if spec == page_down || spec == pgdn_key {
            scroll = scroll.saturating_add((self.tip_preview_viewport_height / 2).max(1));
            restore_tip!(self);
            return Vec::new();
        }
        if spec == page_up || spec == pgup_key {
            scroll = scroll.saturating_sub((self.tip_preview_viewport_height / 2).max(1));
            restore_tip!(self);
            return Vec::new();
        }
        if spec == scroll_down || spec == KeySpec::new(KeyCode::Down, KeyModifiers::NONE) {
            if !target_locked && total_choices > 0 {
                selected_target = (selected_target + 1) % total_choices;
                self.tip_needs_explicit_choice = false;
            }
            restore_tip!(self);
            return Vec::new();
        }
        if spec == scroll_up || spec == KeySpec::new(KeyCode::Up, KeyModifiers::NONE) {
            if !target_locked && total_choices > 0 {
                selected_target = (selected_target + total_choices - 1) % total_choices;
                self.tip_needs_explicit_choice = false;
            }
            restore_tip!(self);
            return Vec::new();
        }
        restore_tip!(self);
        *matched = false;
        Vec::new()
    }

    pub(super) fn handle_tip_edit_key(
        &mut self,
        edit: &mut TipPreviewEditState,
        spec: KeySpec,
        raw: KeyEvent,
        is_repeat: bool,
        matched: &mut bool,
    ) -> bool {
        let apply_spec = KeySpec::ctrl('s');
        let alt_enter = KeySpec::new(KeyCode::Enter, KeyModifiers::ALT);
        if (spec == apply_spec || spec == alt_enter) && !is_repeat {
            if edit.content.trim().is_empty() {
                self.set_toast(ToastKind::Warning, "Tip content cannot be empty");
                return false;
            }
            return true;
        }
        if raw.code == KeyCode::BackTab {
            edit.field = edit.field.prev();
            edit.preferred_col = None;
            return false;
        }
        if spec == KeySpec::new(KeyCode::Tab, KeyModifiers::NONE) {
            edit.field = edit.field.next();
            edit.preferred_col = None;
            return false;
        }

        match edit.field {
            TipEditField::Kind => {
                if spec == KeySpec::new(KeyCode::Left, KeyModifiers::NONE)
                    || spec == KeySpec::char('h')
                {
                    edit.kind = edit.kind.prev();
                } else if spec == KeySpec::new(KeyCode::Right, KeyModifiers::NONE)
                    || spec == KeySpec::char('l')
                    || spec == KeySpec::new(KeyCode::Char(' '), KeyModifiers::NONE)
                {
                    edit.kind = edit.kind.next();
                } else if spec == KeySpec::new(KeyCode::Down, KeyModifiers::NONE)
                    || spec == KeySpec::new(KeyCode::Enter, KeyModifiers::NONE)
                {
                    edit.field = TipEditField::Title;
                } else if spec == KeySpec::new(KeyCode::Up, KeyModifiers::NONE) {
                    edit.field = TipEditField::Content;
                } else {
                    *matched = false;
                }
            }
            TipEditField::Title => {
                if spec == KeySpec::new(KeyCode::Down, KeyModifiers::NONE)
                    || spec == KeySpec::new(KeyCode::Enter, KeyModifiers::NONE)
                {
                    edit.field = TipEditField::Content;
                    edit.preferred_col = None;
                } else if spec == KeySpec::new(KeyCode::Up, KeyModifiers::NONE) {
                    edit.field = TipEditField::Kind;
                } else {
                    *matched = edit_single_line(&mut edit.title, &mut edit.title_cursor, spec, raw);
                }
            }
            TipEditField::Content => {
                if spec == KeySpec::new(KeyCode::Enter, KeyModifiers::NONE)
                    || spec == KeySpec::ctrl('j')
                {
                    edit.content_cursor =
                        insert_at_grapheme(&mut edit.content, edit.content_cursor, "\n");
                    edit.preferred_col = None;
                    return false;
                }
                if spec == KeySpec::ctrl('w') {
                    if let Some(next_cur) =
                        remove_word_before_grapheme(&mut edit.content, edit.content_cursor)
                    {
                        edit.content_cursor = next_cur;
                        edit.preferred_col = None;
                    }
                    return false;
                }
                if spec == KeySpec::ctrl('u') {
                    let home = WrappedEditorLayout::line_home(&edit.content, edit.content_cursor);
                    if home < edit.content_cursor {
                        let before: String = edit.content.graphemes(true).take(home).collect();
                        let after: String = edit
                            .content
                            .graphemes(true)
                            .skip(edit.content_cursor)
                            .collect();
                        edit.content = before + &after;
                        edit.content_cursor = home;
                        edit.preferred_col = None;
                    }
                    return false;
                }
                let code = if spec == KeySpec::ctrl('a') {
                    KeyCode::Home
                } else if spec == KeySpec::ctrl('e') {
                    KeyCode::End
                } else {
                    raw.code
                };
                match code {
                    KeyCode::Left => {
                        edit.preferred_col = None;
                        edit.content_cursor = edit.content_cursor.saturating_sub(1);
                    }
                    KeyCode::Right => {
                        edit.preferred_col = None;
                        let max = edit.content.graphemes(true).count();
                        if edit.content_cursor < max {
                            edit.content_cursor += 1;
                        }
                    }
                    KeyCode::Up => {
                        let w = self.tip_edit_content_width.max(1);
                        let (next_idx, next_pref) = WrappedEditorLayout::build(&edit.content, w)
                            .move_vertical(edit.content_cursor, -1, edit.preferred_col);
                        edit.content_cursor = next_idx;
                        edit.preferred_col = Some(next_pref);
                    }
                    KeyCode::Down => {
                        let w = self.tip_edit_content_width.max(1);
                        let (next_idx, next_pref) = WrappedEditorLayout::build(&edit.content, w)
                            .move_vertical(edit.content_cursor, 1, edit.preferred_col);
                        edit.content_cursor = next_idx;
                        edit.preferred_col = Some(next_pref);
                    }
                    KeyCode::Home => {
                        edit.preferred_col = None;
                        edit.content_cursor =
                            WrappedEditorLayout::line_home(&edit.content, edit.content_cursor);
                    }
                    KeyCode::End => {
                        edit.preferred_col = None;
                        edit.content_cursor =
                            WrappedEditorLayout::line_end(&edit.content, edit.content_cursor);
                    }
                    KeyCode::Backspace => {
                        if let Some(next_cur) =
                            remove_before_grapheme(&mut edit.content, edit.content_cursor)
                        {
                            edit.content_cursor = next_cur;
                            edit.preferred_col = None;
                        }
                    }
                    KeyCode::Delete => {
                        if remove_at_grapheme(&mut edit.content, edit.content_cursor) {
                            edit.preferred_col = None;
                        }
                    }
                    KeyCode::Char(c)
                        if !raw.modifiers.intersects(
                            KeyModifiers::CONTROL
                                | KeyModifiers::ALT
                                | KeyModifiers::SUPER
                                | KeyModifiers::HYPER
                                | KeyModifiers::META,
                        ) =>
                    {
                        let mut buf = [0u8; 4];
                        let s = c.encode_utf8(&mut buf);
                        edit.content_cursor =
                            insert_at_grapheme(&mut edit.content, edit.content_cursor, s);
                        edit.preferred_col = None;
                    }
                    _ => {
                        *matched = false;
                    }
                }
            }
        }
        false
    }

    pub(super) fn invalidate_last_followup_render(&mut self) {
        if let Some(last) = self.followup_session_mut().turns.last_mut() {
            last.rev = last.rev.wrapping_add(1);
        }
    }

    pub(super) fn trigger_followup(&mut self) -> Vec<Action> {
        let q = self.followup_session().input.trim().to_string();
        if q.is_empty() {
            self.set_toast(ToastKind::Warning, "Enter a follow-up question");
            return Vec::new();
        }
        if self.word_followup_entry().is_some() && !self.can_ask_about_word() {
            return Vec::new();
        }
        let mut actions = Vec::new();
        if let Some(old) = self.followup_session_mut().active_job.take() {
            actions.push(Action::CancelJob(old));
        }
        let turns = self
            .followup_session()
            .turns
            .iter()
            .filter(|turn| turn.complete)
            .map(|turn| (turn.question.as_str(), turn.answer.as_str()));
        let (history, target_lang, system) = if let Some(entry) = self.word_followup_entry() {
            (
                build_word_followup_history_borrowed(entry, turns),
                Some(entry.target_lang.clone()),
                WORD_FOLLOWUP_SYSTEM_PROMPT,
            )
        } else {
            (
                build_followup_history_borrowed(
                    &self.translated_source,
                    self.translate_followup.base_translation.as_deref(),
                    turns,
                ),
                self.explicit_target_lang.clone(),
                FOLLOWUP_SYSTEM_PROMPT,
            )
        };

        let job_id = self.alloc_job_id();
        self.followup_session_mut().active_job = Some(job_id);
        self.followup_session_mut().input.clear();
        self.followup_session_mut().cursor = 0;
        self.mutate_followup();
        self.followup_session_mut().follow_tail = true;
        self.followup_session_mut().turns.push(FollowupTurn {
            question: q.clone(),
            answer: String::new(),
            complete: false,
            error: None,
            rev: 0,
        });
        self.followup_session_mut().selected = self.followup_session().turns.len() - 1;
        self.set_mode(Mode::Normal);

        let req = TranslateRequest {
            text: q,
            target_lang,
            system: Some(system.into()),
            extra: self.trusted_extra.clone(),
            history: (!history.is_empty()).then_some(history),
            service: self.explicit_service.clone(),
            model: self.explicit_model.clone(),
            thinking: self.explicit_thinking,
            json_schema: None,
            cache_key: None,
            no_cache: false,
        };
        actions.push(Action::StartFollowup { job_id, req });
        actions
    }

    pub(super) fn trigger_distill_tip(&mut self) -> Vec<Action> {
        let Some(turn) = self
            .followup_session()
            .turns
            .get(self.followup_session().selected)
        else {
            self.set_toast(ToastKind::Warning, "No follow-up reply selected");
            return Vec::new();
        };
        if !turn.complete || turn.answer.trim().is_empty() {
            self.set_toast(
                ToastKind::Warning,
                "Wait for the assistant reply to complete before distilling a tip",
            );
            return Vec::new();
        }
        let question = turn.question.clone();
        let reply = turn.answer.clone();

        let mut actions = Vec::new();
        if let Some(old) = self.active_sheet_job.take() {
            actions.push(Action::CancelJob(old));
        }

        let job_id = self.alloc_job_id();
        let preview_id = self.alloc_preview_id();
        self.active_sheet_job = Some(job_id);
        let pinned_manifest = self.schema_manifest.clone();
        let word_entry = self.word_followup_entry().cloned().map(Box::new);
        let (source_text, target_lang) = if let Some(entry) = &word_entry {
            (entry.lemma.clone(), entry.target_lang.clone())
        } else {
            let target = if self.translation_text.trim().is_empty() {
                self.effective_target_lang().to_string()
            } else {
                self.translated_target_lang.clone()
            };
            (self.translated_source.clone(), target)
        };

        self.overlay = Some(Overlay::TipPreview(Box::new(TipPreviewState::Loading {
            preview_id,
            job_id,
            question: question.clone(),
            reply: reply.clone(),
            source_text: source_text.clone(),
            target_lang: target_lang.clone(),
            manifest: pinned_manifest.clone(),
        })));

        actions.push(Action::StartDistillTip {
            job_id,
            word_entry,
            question,
            reply,
            source_text,
            target_lang,
            service: self.explicit_service.clone(),
            model: self.explicit_model.clone(),
            thinking: self.explicit_thinking,
            tip_schema: pinned_manifest.schemas.extract_tip_v1,
        });
        actions
    }

    pub(super) fn start_preview_write(
        &mut self,
        preview_id: u64,
        idem_key: String,
        target: SaveTarget,
    ) -> Vec<Action> {
        self.start_preview_write_with_options(preview_id, idem_key, target, false)
    }

    pub(super) fn start_preview_write_with_options(
        &mut self,
        preview_id: u64,
        idem_key: String,
        target: SaveTarget,
        bypass_cache: bool,
    ) -> Vec<Action> {
        let job_id = self.alloc_job_id();
        let pending = PendingSave {
            job_id,
            preview_id,
            idempotency_key: idem_key.clone(),
            target: target.clone(),
        };
        let action = match target {
            SaveTarget::TipFallback(fallback) => match self.tip_fallback_request(&fallback) {
                Ok(mut req) => {
                    req.no_cache = bypass_cache;
                    Action::GenerateTipFallback { job_id, req }
                }
                Err(error) => {
                    self.apply_save_failure(pending, error);
                    return Vec::new();
                }
            },
            SaveTarget::Entry(req) => Action::SaveEntry {
                job_id,
                idempotency_key: idem_key,
                req,
            },
            SaveTarget::TipAttach { entry_id, req } => Action::SaveTipAttach {
                job_id,
                idempotency_key: idem_key,
                entry_id,
                req,
            },
        };
        self.pending_save = Some(pending);
        vec![action]
    }

    pub(super) fn tip_fallback_request(
        &self,
        fallback: &TipFallback,
    ) -> Result<TranslateRequest, String> {
        if !self.konyac_online {
            return Err(
                "konyac is offline. Connect to generate the fallback card and retry.".into(),
            );
        }
        let service = self
            .effective_service()
            .and_then(|name| self.services.iter().find(|service| service.name == name));
        let model = self.effective_model().filter(|model| {
            service.is_some_and(|service| service.models.iter().any(|name| name == model))
        });
        let (Some(service), Some(model)) = (service, model) else {
            return Err("konyac has no available service and model for the fallback card.".into());
        };
        let target = StructuredTarget {
            target_lang: &fallback.target_lang,
            service: Some(&service.name),
            model: Some(model),
            thinking: self
                .config
                .structured_thinking
                .resolve(self.explicit_thinking),
            cefr: self.config.cefr_level,
        };
        Ok(build_tip_fallback_card_request(
            &fallback.lemma,
            &fallback.source_lang,
            fallback.tip.title.as_deref(),
            &fallback.tip.content,
            &target,
        ))
    }

    pub(super) fn finish_tip_fallback(
        &mut self,
        job_id: u64,
        result: Result<VocabCardOutput, String>,
    ) -> Vec<Action> {
        let Some(pending) = self
            .pending_save
            .take_if(|pending| pending.job_id == job_id)
        else {
            return Vec::new();
        };
        let SaveTarget::TipFallback(fallback) = &pending.target else {
            self.pending_save = Some(pending);
            return Vec::new();
        };
        let Some(Overlay::TipPreview(state)) = &mut self.overlay else {
            return Vec::new();
        };
        let TipPreviewState::Ready {
            preview_id,
            save_state,
            manifest,
            ..
        } = state.as_mut()
        else {
            return Vec::new();
        };
        if *preview_id != pending.preview_id || !matches!(save_state, SaveState::Saving { .. }) {
            return Vec::new();
        }
        let req = match result {
            Ok(card) if normalize_lemma(&card.lemma) == normalize_lemma(&fallback.lemma) => {
                let mut req = build_create_entry_request(
                    &card,
                    &fallback.source_lang,
                    &fallback.target_lang,
                    "learning",
                );
                req.tips.push(fallback.tip.clone());
                req
            }
            Ok(_) => {
                self.apply_save_failure(
                    pending,
                    "Generated card did not match the target lemma".into(),
                );
                return Vec::new();
            }
            Err(error) => {
                self.apply_save_failure(
                    pending,
                    format!("Fallback card generation failed: {error}"),
                );
                return Vec::new();
            }
        };
        let manifest = manifest.clone();
        let target = SaveTarget::Entry(req);
        *save_state = SaveState::Saving {
            idempotency_key: pending.idempotency_key.clone(),
            target: target.clone(),
        };
        // Generation may outlast a metadata refresh. Freeze the request even if the write is blocked.
        if let Some((_, error)) = self.vocab_write_block_reason(&manifest) {
            self.apply_save_failure(PendingSave { target, ..pending }, error);
            return Vec::new();
        }
        self.start_preview_write(pending.preview_id, pending.idempotency_key, target)
    }

    pub(super) fn apply_save_failure(&mut self, pending: PendingSave, error: String) {
        let state = match &mut self.overlay {
            Some(Overlay::CardPreview(state)) => match state.as_mut() {
                CardPreviewState::Ready {
                    preview_id,
                    save_state,
                    ..
                } if *preview_id == pending.preview_id => Some(save_state),
                _ => None,
            },
            Some(Overlay::TipPreview(state)) => match state.as_mut() {
                TipPreviewState::Ready {
                    preview_id,
                    save_state,
                    ..
                } if *preview_id == pending.preview_id => Some(save_state),
                _ => None,
            },
            _ => None,
        };
        if let Some(state @ SaveState::Saving { .. }) = state {
            *state = SaveState::Failed {
                idempotency_key: pending.idempotency_key,
                target: pending.target,
                error,
            };
        } else {
            self.set_global_toast(ToastKind::Error, error);
        }
    }
}
