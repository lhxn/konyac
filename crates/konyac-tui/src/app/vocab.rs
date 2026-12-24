use super::input::scroll_vocab_card;
use super::*;
use crate::client::vocabd::{EntryDetail, EntryStatus, ReviewRating};
use crate::keymap::KeySpec;
use crate::schemas::EntryKind;
use crate::vocab::{
    self, Mutation, Request as VocabRequest, Response as VocabResponse, ReviewUiState, VocabModal,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

impl App {
    pub(super) fn refresh_vocab_views(&mut self) -> Vec<Action> {
        if !self.vocab.visited || !self.vocab.supported {
            return Vec::new();
        }
        let mut actions = vec![
            Self::vocab_action(self.vocab.load_entries()),
            Self::vocab_action(self.vocab.load_due()),
        ];
        actions.extend(self.vocab.load_detail().map(Self::vocab_action));
        actions
    }

    pub fn run_vocab_search(&mut self) -> Vec<Action> {
        self.vocab.search_deadline = None;
        if self.vocab.supported {
            vec![Self::vocab_action(self.vocab.load_entries())]
        } else {
            Vec::new()
        }
    }

    pub(super) fn refresh_vocab_health(&mut self) -> Action {
        Action::RefreshMetadata {
            meta_gen: self.begin_metadata_refresh(),
        }
    }

    pub(super) fn start_vocab_mutation(&mut self, mutation: Mutation) -> Vec<Action> {
        if self.has_pending_save() {
            self.set_toast(ToastKind::Warning, "Wait for the current save to finish");
            return Vec::new();
        }
        if let Some((kind, message)) = self.vocab_write_block_reason(&self.schema_manifest) {
            self.set_toast(kind, message);
            return Vec::new();
        }
        self.vocab.pending_mutation = Some(mutation.clone());
        vec![Self::vocab_action(VocabRequest::Mutate(mutation))]
    }

    pub(super) fn handle_vocab_modal_key(
        &mut self,
        mut modal: VocabModal,
        spec: KeySpec,
        raw: KeyEvent,
        repeat: bool,
        matched: &mut bool,
    ) -> Vec<Action> {
        if self.vocab.pending_mutation.is_some() {
            self.overlay = Some(Overlay::Vocab(Box::new(modal)));
            return Vec::new();
        }
        let enter = KeySpec::new(KeyCode::Enter, KeyModifiers::NONE);
        if let Some(retry) = self.vocab.retry_mutation.clone() {
            self.overlay = Some(Overlay::Vocab(Box::new(modal)));
            return if spec == enter && !repeat {
                self.start_vocab_mutation(retry)
            } else {
                Vec::new()
            };
        }

        if let VocabModal::TipForm { form, .. } = &mut modal {
            let submit = self.handle_tip_edit_key(form, spec, raw, repeat, matched);
            if submit {
                let result = modal.mutation();
                self.overlay = Some(Overlay::Vocab(Box::new(modal)));
                return match result {
                    Ok(mutation) => self.start_vocab_mutation(mutation),
                    Err(error) => {
                        self.set_toast(ToastKind::Warning, error);
                        Vec::new()
                    }
                };
            }
            self.overlay = Some(Overlay::Vocab(Box::new(modal)));
            return Vec::new();
        }

        if spec == enter {
            self.overlay = Some(Overlay::Vocab(Box::new(modal.clone())));
            if repeat {
                return Vec::new();
            }
            return match modal.mutation() {
                Ok(mutation) => self.start_vocab_mutation(mutation),
                Err(error) => {
                    self.set_toast(ToastKind::Warning, error);
                    Vec::new()
                }
            };
        }
        if let VocabModal::ConfirmDeleteSense { entry, selected } = &mut modal {
            match spec {
                s if s == KeySpec::char('j')
                    || s == KeySpec::new(KeyCode::Down, KeyModifiers::NONE) =>
                {
                    *selected = (*selected + 1).min(entry.senses.len() - 1);
                }
                s if s == KeySpec::char('k')
                    || s == KeySpec::new(KeyCode::Up, KeyModifiers::NONE) =>
                {
                    *selected = selected.saturating_sub(1);
                }
                _ => {}
            }
        } else if let Some(form) = modal.form_mut() {
            match (spec.code, spec.modifiers) {
                (KeyCode::Tab | KeyCode::Down, KeyModifiers::NONE) => {
                    form.selected = (form.selected + 1) % form.fields.len()
                }
                (KeyCode::Tab, KeyModifiers::SHIFT) | (KeyCode::Up, KeyModifiers::NONE) => {
                    form.selected = (form.selected + form.fields.len() - 1) % form.fields.len();
                }
                _ => {
                    form.fields[form.selected].edit(spec, raw);
                }
            }
        }
        self.overlay = Some(Overlay::Vocab(Box::new(modal)));
        Vec::new()
    }

    pub(super) fn insert_vocab_text(&mut self, text: &str) -> bool {
        if !matches!(self.view, View::Wordbook | View::Review) || self.overlay.is_some() {
            return false;
        }
        if self.view == View::Wordbook && self.vocab.search_focused {
            self.vocab.search.insert(text);
            self.vocab.search_changed();
            return true;
        }
        false
    }

    pub(super) fn handle_vocab_key(
        &mut self,
        spec: KeySpec,
        raw: KeyEvent,
        repeat: bool,
        matched: &mut bool,
    ) -> Vec<Action> {
        if self.view == View::Wordbook && self.vocab.search_focused {
            if spec == KeySpec::new(KeyCode::Enter, KeyModifiers::NONE) {
                if !repeat {
                    self.vocab.search_focused = false;
                }
            } else {
                let previous = self.vocab.search.value.clone();
                if self.vocab.search.edit(spec, raw) && previous != self.vocab.search.value {
                    self.vocab.search_changed();
                }
            }
            return Vec::new();
        }
        if matches!(
            (spec.code, spec.modifiers),
            (KeyCode::Tab, KeyModifiers::NONE | KeyModifiers::SHIFT)
        ) {
            self.pending_g = false;
            if repeat {
                return Vec::new();
            }
            return self.switch_primary_view(spec.modifiers == KeyModifiers::NONE);
        }
        let was_g = std::mem::take(&mut self.pending_g);
        let key = match (spec.code, spec.modifiers) {
            (KeyCode::Char(c), KeyModifiers::NONE) => c,
            (KeyCode::Enter, KeyModifiers::NONE) => '\n',
            (KeyCode::Up, KeyModifiers::NONE) => 'k',
            (KeyCode::Down, KeyModifiers::NONE) => 'j',
            (KeyCode::PageUp, KeyModifiers::NONE) | (KeyCode::Char('u'), KeyModifiers::CONTROL) => {
                '\x15'
            }
            (KeyCode::PageDown, KeyModifiers::NONE)
            | (KeyCode::Char('d'), KeyModifiers::CONTROL) => '\x04',
            _ => {
                *matched = false;
                return Vec::new();
            }
        };

        match key {
            'j' | 'k' | 'G' | 'g' | '\x15' | '\x04' => {
                let jump = key != 'g' || was_g;
                self.pending_g = !jump;
                if jump && self.view == View::Wordbook {
                    if key == '\x15' || key == '\x04' {
                        scroll_vocab_card(
                            &mut self.vocab.detail_scroll,
                            self.vocab.detail_max_scroll,
                            self.vocab.detail_height,
                            key,
                        );
                    } else {
                        let last = self.vocab.entries.len().saturating_sub(1);
                        let selected = match key {
                            'j' => (self.vocab.selected + 1).min(last),
                            'k' => self.vocab.selected.saturating_sub(1),
                            'G' => last,
                            _ => 0,
                        };
                        if self.vocab.selected != selected {
                            self.vocab.selected = selected;
                            return self
                                .vocab
                                .load_detail()
                                .map(Self::vocab_action)
                                .into_iter()
                                .collect();
                        }
                    }
                } else if jump
                    && self.view == View::Review
                    && matches!(self.vocab.review, ReviewUiState::Revealed)
                {
                    scroll_vocab_card(
                        &mut self.vocab.review_scroll,
                        self.vocab.review_max_scroll,
                        self.vocab.review_height,
                        key,
                    );
                }
                return Vec::new();
            }
            '{' | '}' if self.view == View::Wordbook => {
                if let Some(entry) = &self.vocab.selected_detail
                    && !entry.tips.is_empty()
                {
                    let len = entry.tips.len();
                    let step = if key == '}' { 1 } else { len - 1 };
                    self.vocab.selected_tip_index = (self.vocab.selected_tip_index + step) % len;
                }
                return Vec::new();
            }
            _ if repeat => return Vec::new(),
            '?' => self.overlay = Some(Overlay::Help { scroll: 0 }),
            ':' => self.open_command_palette(),
            'q' => {
                if self.has_pending_save() {
                    self.set_toast(
                        ToastKind::Warning,
                        "Save in progress — wait before quitting",
                    );
                } else {
                    return vec![Action::Quit];
                }
            }
            'r' => return vec![self.refresh_vocab_health()],
            'l' | 'L' => {
                if self.vocab.cycle_language(key == 'l') {
                    return self.refresh_vocab_views();
                }
                self.set_toast(
                    ToastKind::Warning,
                    "Finish the current review before changing languages",
                );
            }
            'm' | 'S' => {
                if matches!(self.vocab.review, ReviewUiState::FailedRetry(..))
                    && self.view == View::Review
                {
                    self.set_toast(ToastKind::Warning, "Retry the current rating first");
                } else if let Some(entry) = self.current_vocab_entry() {
                    let status = if key == 'm' {
                        EntryStatus::Mastered
                    } else {
                        EntryStatus::Suspended
                    };
                    return self.start_vocab_mutation(Mutation::toggle_status(entry, status));
                }
            }
            'f' if self.view == View::Wordbook
                || matches!(self.vocab.review, ReviewUiState::Revealed) =>
            {
                if let Some(entry) = self.current_vocab_entry().cloned() {
                    self.open_word_followup(entry);
                }
            }
            _ if self.view == View::Wordbook => {
                return self.handle_wordbook_key(key, spec, matched);
            }
            _ => {
                let request = match key {
                    ' ' | '\n' if matches!(self.vocab.review, ReviewUiState::Hidden) => {
                        self.vocab.review = ReviewUiState::Revealed;
                        None
                    }
                    '\n' | 'R' if matches!(self.vocab.review, ReviewUiState::FailedRetry(..)) => {
                        if self.has_pending_save() || (self.vocabd_online && !self.vocabd_writable)
                        {
                            self.set_toast(
                                ToastKind::Warning,
                                "Wait for pending saves or refresh the vocabd handshake",
                            );
                            return Vec::new();
                        }
                        self.vocab.retry_rating()
                    }
                    '1'..='4' if matches!(self.vocab.review, ReviewUiState::Revealed) => {
                        if self.has_pending_save() {
                            self.set_toast(
                                ToastKind::Warning,
                                "Wait for the current save to finish",
                            );
                            return Vec::new();
                        }
                        if let Some((kind, message)) =
                            self.vocab_write_block_reason(&self.schema_manifest)
                        {
                            self.set_toast(kind, message);
                            return Vec::new();
                        }
                        self.vocab.rate(
                            [
                                ReviewRating::Again,
                                ReviewRating::Hard,
                                ReviewRating::Good,
                                ReviewRating::Easy,
                            ][key as usize - '1' as usize],
                        )
                    }
                    _ => {
                        *matched = false;
                        None
                    }
                };
                return request.map(Self::vocab_action).into_iter().collect();
            }
        }
        Vec::new()
    }

    pub(super) fn handle_wordbook_key(
        &mut self,
        key: char,
        spec: KeySpec,
        matched: &mut bool,
    ) -> Vec<Action> {
        match key {
            '/' => {
                self.vocab.search_focused = true;
                self.text_entry_key = Some(spec);
            }
            'n' | ']' | 'p' | '[' => {
                return self
                    .vocab
                    .change_page(matches!(key, 'n' | ']'))
                    .map(Self::vocab_action)
                    .into_iter()
                    .collect();
            }
            's' | 'K' => {
                if key == 's' {
                    use EntryStatus::*;
                    self.vocab.status =
                        vocab::cycle(self.vocab.status, [Learning, Mastered, Suspended]);
                } else {
                    use EntryKind::*;
                    self.vocab.kind = vocab::cycle(
                        self.vocab.kind.take(),
                        [Word, PhrasalVerb, Idiom, Collocation, Term],
                    );
                }
                self.vocab.reset_page();
                return self.run_vocab_search();
            }
            'd' | 'D' | 'e' | 't' | 'T' | 'x' => {
                let Some(entry) = self.vocab.selected_detail.clone() else {
                    return Vec::new();
                };
                let tip = entry.tips.get(self.vocab.selected_tip_index).cloned();
                let modal = match key {
                    'd' => Some(VocabModal::ConfirmDeleteEntry { entry }),
                    'D' if entry.senses.len() > 1 => {
                        Some(VocabModal::ConfirmDeleteSense { entry, selected: 0 })
                    }
                    'D' => {
                        self.set_toast(
                            ToastKind::Warning,
                            "Cannot delete the last sense; press d to delete the entry",
                        );
                        None
                    }
                    'e' => Some(VocabModal::edit_entry(entry)),
                    't' => Some(VocabModal::tip_form(entry, None)),
                    'T' => tip.map(|tip| VocabModal::tip_form(entry, Some(tip))),
                    'x' => tip.map(|tip| VocabModal::ConfirmDeleteTip { entry, tip }),
                    _ => unreachable!(),
                };
                if let Some(modal) = modal {
                    self.overlay = Some(Overlay::Vocab(Box::new(modal)));
                    self.text_entry_key = Some(spec);
                }
            }
            _ => *matched = false,
        }
        Vec::new()
    }

    pub(super) fn current_vocab_entry(&self) -> Option<&EntryDetail> {
        if self.view == View::Review {
            self.vocab.due.as_ref().map(|card| &card.entry)
        } else {
            self.vocab.selected_detail.as_ref()
        }
    }

    pub(super) fn can_ask_about_word(&mut self) -> bool {
        let problem = if !self.konyac_online {
            Some("konyac is offline — word follow-up is unavailable")
        } else if !self.services.iter().any(|service| {
            Some(service.name.as_str()) == self.effective_service()
                && service
                    .models
                    .iter()
                    .any(|model| Some(model.as_str()) == self.effective_model())
        }) {
            Some("Configure a konyac service and model to ask about this word")
        } else {
            None
        };
        if let Some(problem) = problem {
            self.set_toast(ToastKind::Warning, problem);
        }
        problem.is_none()
    }

    pub(super) fn open_word_followup(&mut self, entry: EntryDetail) {
        if !self.can_ask_about_word() {
            return;
        }
        if self
            .word_followup
            .entry
            .as_ref()
            .is_none_or(|previous| previous.id != entry.id)
        {
            self.word_followup.session = FollowupSession::default();
        }
        self.followup_origin = if self.view == View::Review {
            FollowupOrigin::Review {
                entry_id: entry.id.clone(),
                lemma: entry.lemma.clone(),
            }
        } else {
            FollowupOrigin::Wordbook {
                entry_id: entry.id.clone(),
                lemma: entry.lemma.clone(),
            }
        };
        self.word_followup.entry = Some(entry);
        self.view = View::Followup;
        self.set_mode(if self.word_followup.session.turns.is_empty() {
            Mode::Insert
        } else {
            Mode::Normal
        });
    }

    pub(super) fn handle_vocab_response(&mut self, response: VocabResponse) -> Vec<Action> {
        match response {
            VocabResponse::Entries(generation, result) if generation == self.vocab.entries_gen => {
                self.vocab.entries_loading = false;
                match result {
                    Ok(list) => {
                        return self
                            .vocab
                            .apply_entries(list)
                            .map(Self::vocab_action)
                            .into_iter()
                            .collect();
                    }
                    Err(error) => self.set_global_toast(ToastKind::Error, error.to_string()),
                }
            }
            VocabResponse::Detail(generation, result) if generation == self.vocab.detail_gen => {
                match result {
                    Ok(detail) => {
                        if self
                            .word_followup
                            .entry
                            .as_ref()
                            .is_some_and(|entry| entry.id == detail.id)
                        {
                            self.word_followup.entry = Some((*detail).clone());
                        }
                        self.vocab.apply_detail(*detail);
                    }
                    Err(error) => {
                        self.vocab.clear_detail();
                        self.set_global_toast(ToastKind::Error, error.to_string());
                    }
                }
            }
            VocabResponse::Due(generation, result) if generation == self.vocab.due_gen => {
                self.vocab.due_loading = false;
                match result {
                    Ok(due) => self.vocab.apply_due(due),
                    Err(error) => self.set_global_toast(ToastKind::Error, error.to_string()),
                }
            }
            VocabResponse::Mutated(result) => {
                let Some(mutation) = self.vocab.pending_mutation.take() else {
                    return Vec::new();
                };
                match result {
                    Ok(()) => {
                        self.set_global_toast(ToastKind::Success, "Wordbook updated");
                    }
                    Err(error)
                        if matches!(mutation, Mutation::AddTip { .. })
                            && vocab::retryable(&error) =>
                    {
                        self.vocab.retry_mutation = Some(mutation);
                        self.set_global_toast(
                            ToastKind::Error,
                            format!("{error} · Enter to retry"),
                        );
                        return Vec::new();
                    }
                    Err(error) => self.set_global_toast(ToastKind::Error, error.to_string()),
                }
                if matches!(self.overlay, Some(Overlay::Vocab(_))) {
                    self.overlay = None;
                }
                self.vocab.retry_mutation = None;
                self.vocab.clear_detail();
                return vec![self.refresh_vocab_health()];
            }
            VocabResponse::Rated(key, result) => {
                let ReviewUiState::Submitting(flight) = &self.vocab.review else {
                    return Vec::new();
                };
                if flight.key != key {
                    return Vec::new();
                }
                match result {
                    Ok(()) => {
                        self.vocab.clear_review();
                        self.set_global_toast(ToastKind::Success, "Review saved");
                    }
                    Err(error) if vocab::conflict_or_missing(&error) => {
                        self.vocab.clear_review();
                        self.set_global_toast(
                            ToastKind::Warning,
                            format!("{error} · Refreshing reviews"),
                        );
                    }
                    Err(error) if vocab::retryable(&error) => {
                        self.vocab.review =
                            ReviewUiState::FailedRetry(flight.clone(), error.to_string());
                        return Vec::new();
                    }
                    Err(error) => {
                        self.vocab.review = ReviewUiState::Revealed;
                        self.set_global_toast(ToastKind::Error, error.to_string());
                        return Vec::new();
                    }
                }
                return vec![self.refresh_vocab_health()];
            }
            _ => {}
        }
        Vec::new()
    }
}
