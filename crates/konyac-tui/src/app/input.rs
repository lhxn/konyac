use super::*;
use crate::client::vocabd::{EntryStatus, ReviewRating};
use crate::editor_layout::WrappedEditorLayout;
use crate::keymap::KeySpec;
use crate::ui::state::{HitMap, ReviewClickAction, contains as rect_contains};
use crate::vocab::{Mutation, Request as VocabRequest, ReviewUiState, VocabModal};
use crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use unicode_segmentation::UnicodeSegmentation;

fn insert_tip_edit_text(edit: &mut TipPreviewEditState, text: &str) {
    match edit.field {
        TipEditField::Kind => {}
        TipEditField::Title => {
            let line = text.replace(['\r', '\n', '\t'], " ");
            edit.title_cursor = insert_at_grapheme(&mut edit.title, edit.title_cursor, &line);
        }
        TipEditField::Content => {
            let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
            edit.content_cursor =
                insert_at_grapheme(&mut edit.content, edit.content_cursor, &normalized);
            edit.preferred_col = None;
        }
    }
}

impl App {
    pub(super) fn insert_modal_text(&mut self, text: &str) -> bool {
        if let Some(Overlay::Vocab(modal)) = &mut self.overlay {
            if self.vocab.pending_mutation.is_none() && self.vocab.retry_mutation.is_none() {
                if let Some(form) = modal.form_mut() {
                    form.fields[form.selected].insert(text);
                } else if let Some(edit) = modal.tip_editor_mut() {
                    insert_tip_edit_text(edit, text);
                }
            }
            return true;
        }
        if let Some(Overlay::TipPreview(state)) = &mut self.overlay
            && let TipPreviewState::Ready {
                editing: Some(edit),
                ..
            } = state.as_mut()
        {
            insert_tip_edit_text(edit, text);
            return true;
        }
        let (value, cursor, separator) = match &mut self.overlay {
            Some(Overlay::ManualPhrase { input, cursor }) => (input, cursor, " "),
            Some(Overlay::History(hist)) if hist.filter_active => {
                hist.reset_selection();
                (&mut hist.filter, &mut hist.filter_cursor, " ")
            }
            Some(Overlay::CommandPalette(pal)) if pal.screen == PaletteScreen::TargetLang => {
                (&mut pal.custom_lang, &mut pal.custom_lang_cursor, "")
            }
            _ => return false,
        };
        let line = text.replace(['\r', '\n', '\t'], separator);
        *cursor = insert_at_grapheme(value, *cursor, &line);
        true
    }

    pub fn handle_paste(&mut self, pasted: String) -> Vec<Action> {
        if self.insert_vocab_text(&pasted) || self.insert_modal_text(&pasted) {
            return Vec::new();
        }
        if self.overlay.is_some() || self.mode != Mode::Insert {
            return Vec::new();
        }
        match self.view {
            View::Translate => {
                self.source_cursor =
                    insert_at_grapheme(&mut self.source_text, self.source_cursor, &pasted);
                self.mutate_source()
            }
            _ => {
                let session = self.followup_session_mut();
                session.cursor = insert_at_grapheme(&mut session.input, session.cursor, &pasted);
                self.mutate_followup();
                Vec::new()
            }
        }
    }

    /// Inserts pure text events (e.g. Kitty `CSI 0;;...u` or multi-codepoint IME commit)
    /// strictly into active text input fields, never triggering shortcuts or submitting.
    pub fn handle_text_input(&mut self, text: String) -> Vec<Action> {
        let single: String = text
            .chars()
            .filter(|c| !c.is_control() || *c == '\n' || *c == '\t')
            .collect();
        if single.is_empty() {
            return Vec::new();
        }
        if self.insert_vocab_text(&single) || self.insert_modal_text(&single) {
            return Vec::new();
        }
        if self.overlay.is_some() || self.mode != Mode::Insert {
            return Vec::new();
        }
        match self.view {
            View::Translate => {
                self.source_cursor =
                    insert_at_grapheme(&mut self.source_text, self.source_cursor, &single);
                self.mutate_source()
            }
            _ => {
                let session = self.followup_session_mut();
                session.cursor = insert_at_grapheme(&mut session.input, session.cursor, &single);
                self.mutate_followup();
                Vec::new()
            }
        }
    }

    pub fn handle_key(&mut self, event: KeyEvent) -> Vec<Action> {
        self.handle_key_with_fallback(event, None)
    }

    pub fn handle_key_with_fallback(
        &mut self,
        event: KeyEvent,
        fallback: Option<KeyEvent>,
    ) -> Vec<Action> {
        let mut matched = false;
        let actions = self.handle_key_inner(event, &mut matched);
        let actions = if !matched && let Some(fb) = fallback {
            self.handle_key_inner(fb, &mut matched)
        } else {
            actions
        };
        self.prune_stale_overlay_toast();
        actions
    }

    pub(super) fn handle_key_inner(&mut self, event: KeyEvent, matched: &mut bool) -> Vec<Action> {
        *matched = true;
        let Some(spec) = KeySpec::from_event(event) else {
            *matched = false;
            return Vec::new();
        };
        let is_repeat = event.kind == KeyEventKind::Repeat;
        if is_repeat && self.text_entry_key == Some(spec) {
            return Vec::new();
        }
        if !is_repeat {
            self.text_entry_key = None;
        }

        // Global Esc layered priority (NEVER quits)
        let vocab_view = matches!(self.view, View::Wordbook | View::Review);
        let escape = KeySpec::new(KeyCode::Esc, KeyModifiers::NONE);
        let back = if vocab_view {
            escape
        } else {
            self.config.keybindings.global.back
        };
        if spec == back || (spec == escape && self.followup_origin != FollowupOrigin::Translate) {
            if is_repeat {
                return Vec::new();
            }
            self.pending_g = false;
            return self.handle_escape();
        }

        if self.pending_copy_quit_op.is_some() {
            // Cancel pending quit-after-copy if user actively presses another key
            self.pending_copy_quit_op = None;
        }

        if self.overlay.is_some() {
            return self.handle_overlay_key(spec, event, is_repeat, matched);
        }

        if self.mode == Mode::Insert {
            self.pending_g = false;
            return self.handle_insert_key(spec, event, is_repeat, matched);
        }

        match self.view {
            View::Translate => self.handle_translate_normal_key(spec, is_repeat, matched),
            View::Followup => self.handle_followup_normal_key(spec, is_repeat, matched),
            View::Wordbook | View::Review => self.handle_vocab_key(spec, event, is_repeat, matched),
        }
    }

    pub(super) fn vocab_action(request: VocabRequest) -> Action {
        Action::Vocab(Box::new(request))
    }

    pub(super) fn switch_primary_view(&mut self, forward: bool) -> Vec<Action> {
        let next = match (self.view, forward) {
            (View::Translate, true) | (View::Review, false) => View::Wordbook,
            (View::Wordbook, true) | (View::Translate, false) => View::Review,
            (View::Review, true) | (View::Wordbook, false) => View::Translate,
            (View::Followup, _) => return Vec::new(),
        };
        self.switch_to_primary_view(next)
    }

    pub fn switch_to_primary_view(&mut self, next: View) -> Vec<Action> {
        if self.view == next || next == View::Followup || self.view == View::Followup {
            return Vec::new();
        }
        if self.view == View::Review && matches!(self.vocab.review, ReviewUiState::Submitting(_)) {
            self.set_toast(
                ToastKind::Warning,
                "Rating in progress — wait before switching",
            );
            return Vec::new();
        }
        if self.mode == Mode::Insert {
            self.set_mode(Mode::Normal);
        }
        self.pending_g = false;
        self.view = next;
        if matches!(next, View::Wordbook | View::Review) && !self.vocab.visited {
            self.vocab.visited = true;
            return self.refresh_vocab_views();
        }
        Vec::new()
    }

    pub fn handle_mouse(&mut self, mouse: MouseEvent, hit_map: &HitMap) -> Vec<Action> {
        let col = mouse.column;
        let row = mouse.row;
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                self.pending_copy_quit_op = None;
                self.pending_copy_quit_text = None;
                self.pending_g = false;

                if self.overlay.is_some() {
                    if hit_map
                        .overlay_rect
                        .is_some_and(|r| !rect_contains(r, col, row))
                    {
                        return self.handle_escape();
                    }
                    if hit_map
                        .overlay_input
                        .is_some_and(|r| rect_contains(r, col, row))
                        && let Some(Overlay::History(hist)) = &mut self.overlay
                        && !hist.confirm_clear
                    {
                        hist.filter_active = true;
                        return Vec::new();
                    }
                    if let Some(list_hit) = hit_map.overlay_list
                        && let Some(target_idx) = list_hit.hit_row(col, row)
                    {
                        match &mut self.overlay {
                            Some(Overlay::VocabWorkbench) => {
                                if let Some(ref mut wb) = self.workbench_cache
                                    && target_idx < wb.rows.len()
                                {
                                    let on_checkbox = col < list_hit.rect.x.saturating_add(5);
                                    let same_row = target_idx == wb.cursor;
                                    wb.cursor = target_idx;
                                    wb.detail_scroll = 0;
                                    if on_checkbox || same_row {
                                        wb.rows[target_idx].selected =
                                            !wb.rows[target_idx].selected;
                                    }
                                    return self.ensure_prefetch_window();
                                }
                            }
                            Some(Overlay::History(_)) => {
                                let (restore_entry, filtered_len) = {
                                    let Some(Overlay::History(hist)) = &self.overlay else {
                                        unreachable!()
                                    };
                                    let indices = hist.matching_indices(self);
                                    let restore = if !hist.filter_active
                                        && target_idx == hist.cursor
                                        && let Some(&real_idx) = indices.get(target_idx)
                                    {
                                        self.history.get(real_idx).cloned()
                                    } else {
                                        None
                                    };
                                    (restore, indices.len())
                                };
                                if let Some(entry) = restore_entry {
                                    return self.restore_history_entry(entry);
                                }
                                if let Some(Overlay::History(hist)) = &mut self.overlay
                                    && target_idx < filtered_len
                                    && !hist.filter_active
                                {
                                    hist.cursor = target_idx;
                                    hist.preview_scroll = 0;
                                }
                            }
                            Some(Overlay::CommandPalette(pal)) => {
                                let already_selected = if pal.screen == PaletteScreen::TargetLang {
                                    target_idx < COMMON_LANGS.len() && pal.cursor == target_idx
                                } else {
                                    pal.cursor == target_idx
                                };
                                if already_selected {
                                    let enter_ev =
                                        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
                                    let enter_spec =
                                        KeySpec::new(KeyCode::Enter, KeyModifiers::NONE);
                                    let Some(Overlay::CommandPalette(owned_pal)) =
                                        self.overlay.take()
                                    else {
                                        unreachable!()
                                    };
                                    let mut matched = true;
                                    return self.handle_palette_key(
                                        owned_pal,
                                        enter_spec,
                                        enter_ev,
                                        false,
                                        &mut matched,
                                    );
                                } else if pal.screen == PaletteScreen::TargetLang {
                                    if target_idx < COMMON_LANGS.len() {
                                        pal.cursor = target_idx;
                                    }
                                } else {
                                    pal.cursor = target_idx;
                                }
                            }
                            Some(Overlay::TipPreview(state)) => {
                                if let TipPreviewState::Ready {
                                    targets,
                                    selected_target,
                                    save_state: SaveState::Idle,
                                    editing: None,
                                    ..
                                } = state.as_mut()
                                    && target_idx < targets.len()
                                {
                                    *selected_target = target_idx;
                                    self.tip_needs_explicit_choice = false;
                                }
                            }
                            Some(Overlay::Vocab(modal)) => {
                                if self.vocab.pending_mutation.is_none()
                                    && self.vocab.retry_mutation.is_none()
                                    && let VocabModal::ConfirmDeleteSense { entry, selected } =
                                        modal.as_mut()
                                    && target_idx < entry.senses.len()
                                {
                                    *selected = target_idx;
                                }
                            }
                            _ => {}
                        }
                    }
                    return Vec::new();
                }

                for &(rect, view) in &hit_map.tabs {
                    if rect_contains(rect, col, row) {
                        return self.switch_to_primary_view(view);
                    }
                }
                if let Some(back_rect) = hit_map.followup_back
                    && rect_contains(back_rect, col, row)
                    && self.view == View::Followup
                {
                    if self.mode == Mode::Insert {
                        self.set_mode(Mode::Normal);
                    }
                    return self.handle_escape();
                }

                match self.view {
                    View::Translate => {
                        if let Some(r) = hit_map.translate_source
                            && rect_contains(r, col, row)
                        {
                            self.set_mode(Mode::Insert);
                        } else if let Some(r) = hit_map.translate_workbench_strip
                            && rect_contains(r, col, row)
                        {
                            self.set_mode(Mode::Normal);
                            return self.open_vocab_workbench();
                        } else if let Some(r) = hit_map.translate_output
                            && rect_contains(r, col, row)
                        {
                            self.set_mode(Mode::Normal);
                        }
                    }
                    View::Followup => {
                        if let Some(r) = hit_map.followup_input
                            && rect_contains(r, col, row)
                        {
                            self.set_mode(Mode::Insert);
                        } else if let Some(r) = hit_map.followup_turns
                            && rect_contains(r, col, row)
                        {
                            self.set_mode(Mode::Normal);
                            if let Some(body) = hit_map.followup_turns_body
                                && rect_contains(body, col, row)
                            {
                                let doc_row = usize::from(hit_map.followup_scroll)
                                    + usize::from(row.saturating_sub(body.y));
                                if let Some(idx) =
                                    self.followup_session().turn_ranges.iter().position(
                                        |&(start, end)| doc_row >= start && doc_row <= end,
                                    )
                                {
                                    self.followup_session_mut().selected = idx;
                                }
                            }
                        }
                    }
                    View::Wordbook => {
                        if let Some(r) = hit_map.wordbook_search
                            && rect_contains(r, col, row)
                        {
                            self.vocab.search_focused = true;
                        } else if let Some(list_hit) = hit_map.wordbook_list
                            && let Some(target_idx) = list_hit.hit_row(col, row)
                            && target_idx < self.vocab.entries.len()
                        {
                            self.vocab.search_focused = false;
                            if self.vocab.selected != target_idx {
                                self.vocab.selected = target_idx;
                                return self
                                    .vocab
                                    .load_detail()
                                    .map(Self::vocab_action)
                                    .into_iter()
                                    .collect();
                            }
                        } else if let Some(r) = hit_map.wordbook_detail
                            && rect_contains(r, col, row)
                        {
                            self.vocab.search_focused = false;
                        }
                    }
                    View::Review => {
                        for &(rect, action) in &hit_map.review_actions {
                            if rect_contains(rect, col, row) {
                                return match action {
                                    ReviewClickAction::Reveal
                                        if matches!(self.vocab.review, ReviewUiState::Hidden)
                                            && self.vocab.due.is_some() =>
                                    {
                                        self.vocab.review = ReviewUiState::Revealed;
                                        Vec::new()
                                    }
                                    ReviewClickAction::Master | ReviewClickAction::Suspend => {
                                        if matches!(
                                            self.vocab.review,
                                            ReviewUiState::FailedRetry(..)
                                        ) {
                                            self.set_toast(
                                                ToastKind::Warning,
                                                "Retry the current rating first",
                                            );
                                            Vec::new()
                                        } else if let Some(entry) = self.current_vocab_entry() {
                                            let status = if action == ReviewClickAction::Master {
                                                EntryStatus::Mastered
                                            } else {
                                                EntryStatus::Suspended
                                            };
                                            self.start_vocab_mutation(Mutation::toggle_status(
                                                entry, status,
                                            ))
                                        } else {
                                            Vec::new()
                                        }
                                    }
                                    ReviewClickAction::Retry
                                        if matches!(
                                            self.vocab.review,
                                            ReviewUiState::FailedRetry(..)
                                        ) =>
                                    {
                                        if self.has_pending_save()
                                            || (self.vocabd_online && !self.vocabd_writable)
                                        {
                                            self.set_toast(
                                                ToastKind::Warning,
                                                "Wait for pending saves or refresh the vocabd handshake",
                                            );
                                            Vec::new()
                                        } else {
                                            self.vocab
                                                .retry_rating()
                                                .map(Self::vocab_action)
                                                .into_iter()
                                                .collect()
                                        }
                                    }
                                    _ => Vec::new(),
                                };
                            }
                        }
                        if matches!(self.vocab.review, ReviewUiState::Hidden)
                            && self.vocab.due.is_some()
                            && hit_map
                                .review_card
                                .is_some_and(|r| rect_contains(r, col, row))
                        {
                            self.vocab.review = ReviewUiState::Revealed;
                        } else if matches!(self.vocab.review, ReviewUiState::Revealed) {
                            for &(rect, rating_num) in &hit_map.review_ratings {
                                if rect_contains(rect, col, row) {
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
                                    let rating = match rating_num {
                                        1 => ReviewRating::Again,
                                        2 => ReviewRating::Hard,
                                        3 => ReviewRating::Good,
                                        4 => ReviewRating::Easy,
                                        _ => continue,
                                    };
                                    return self
                                        .vocab
                                        .rate(rating)
                                        .map(Self::vocab_action)
                                        .into_iter()
                                        .collect();
                                }
                            }
                        }
                    }
                }
                Vec::new()
            }
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                let down = matches!(mouse.kind, MouseEventKind::ScrollDown);
                let delta = 3u16;
                if self.overlay.is_some() {
                    let over_list = hit_map
                        .overlay_list
                        .is_some_and(|l| rect_contains(l.rect, col, row));
                    let over_scroll = hit_map
                        .overlay_scroll
                        .is_some_and(|r| rect_contains(r, col, row));
                    match &mut self.overlay {
                        Some(Overlay::Help { scroll }) => {
                            *scroll = if down {
                                scroll.saturating_add(delta).min(self.help_max_scroll)
                            } else {
                                scroll.saturating_sub(delta)
                            };
                        }
                        Some(Overlay::CardPreview(state)) => {
                            if let CardPreviewState::Ready { scroll, .. } = state.as_mut() {
                                *scroll = if down {
                                    scroll.saturating_add(delta)
                                } else {
                                    scroll.saturating_sub(delta)
                                };
                            }
                        }
                        Some(Overlay::TipPreview(state)) => {
                            if let TipPreviewState::Ready {
                                scroll,
                                editing: None,
                                ..
                            } = state.as_mut()
                            {
                                *scroll = if down {
                                    scroll.saturating_add(delta)
                                } else {
                                    scroll.saturating_sub(delta)
                                };
                            }
                        }
                        Some(Overlay::VocabWorkbench) => {
                            if over_list && !over_scroll {
                                if let Some(ref mut wb) = self.workbench_cache
                                    && !wb.rows.is_empty()
                                {
                                    let next = if down {
                                        (wb.cursor + 1).min(wb.rows.len() - 1)
                                    } else {
                                        wb.cursor.saturating_sub(1)
                                    };
                                    if next != wb.cursor {
                                        wb.cursor = next;
                                        wb.detail_scroll = 0;
                                        return self.ensure_prefetch_window();
                                    }
                                }
                            } else if let Some(ref mut wb) = self.workbench_cache {
                                wb.detail_scroll = if down {
                                    wb.detail_scroll
                                        .saturating_add(delta)
                                        .min(wb.detail_max_scroll)
                                } else {
                                    wb.detail_scroll.saturating_sub(delta)
                                };
                            }
                        }
                        Some(Overlay::History(_)) => {
                            if over_list && !over_scroll {
                                let len = {
                                    let Some(Overlay::History(hist)) = &self.overlay else {
                                        unreachable!()
                                    };
                                    hist.matching_indices(self).len()
                                };
                                if let Some(Overlay::History(hist)) = &mut self.overlay
                                    && len > 0
                                {
                                    let next = if down {
                                        (hist.cursor + 1).min(len - 1)
                                    } else {
                                        hist.cursor.saturating_sub(1)
                                    };
                                    if next != hist.cursor {
                                        hist.cursor = next;
                                        hist.preview_scroll = 0;
                                    }
                                }
                            } else if let Some(Overlay::History(hist)) = &mut self.overlay {
                                hist.preview_scroll = if down {
                                    hist.preview_scroll
                                        .saturating_add(delta)
                                        .min(hist.preview_max_scroll)
                                } else {
                                    hist.preview_scroll.saturating_sub(delta)
                                };
                            }
                        }
                        _ => {}
                    }
                    return Vec::new();
                }

                match self.view {
                    View::Translate => {
                        if hit_map
                            .translate_source
                            .is_some_and(|r| rect_contains(r, col, row))
                        {
                            self.source_scroll = if down {
                                self.source_scroll
                                    .saturating_add(delta)
                                    .min(self.source_max_scroll)
                            } else {
                                self.source_scroll.saturating_sub(delta)
                            };
                        } else if hit_map
                            .translate_output
                            .is_none_or(|r| rect_contains(r, col, row))
                        {
                            self.output_scroll = if down {
                                self.output_scroll
                                    .saturating_add(delta)
                                    .min(self.output_max_scroll)
                            } else {
                                self.output_scroll.saturating_sub(delta)
                            };
                        }
                    }
                    View::Followup => {
                        if hit_map
                            .followup_turns
                            .is_none_or(|r| rect_contains(r, col, row))
                        {
                            let session = self.followup_session_mut();
                            session.scroll = if down {
                                session.scroll.saturating_add(delta).min(session.max_scroll)
                            } else {
                                session.scroll.saturating_sub(delta)
                            };
                            session.follow_tail = session.scroll >= session.max_scroll;
                        }
                    }
                    View::Wordbook => {
                        if hit_map
                            .wordbook_list
                            .is_some_and(|l| rect_contains(l.rect, col, row))
                        {
                            if !self.vocab.entries.is_empty() {
                                let next = if down {
                                    (self.vocab.selected + 1).min(self.vocab.entries.len() - 1)
                                } else {
                                    self.vocab.selected.saturating_sub(1)
                                };
                                if next != self.vocab.selected {
                                    self.vocab.selected = next;
                                    return self
                                        .vocab
                                        .load_detail()
                                        .map(Self::vocab_action)
                                        .into_iter()
                                        .collect();
                                }
                            }
                        } else {
                            self.vocab.detail_scroll = if down {
                                self.vocab
                                    .detail_scroll
                                    .saturating_add(delta)
                                    .min(self.vocab.detail_max_scroll)
                            } else {
                                self.vocab.detail_scroll.saturating_sub(delta)
                            };
                        }
                    }
                    View::Review => {
                        if matches!(self.vocab.review, ReviewUiState::Revealed) {
                            self.vocab.review_scroll = if down {
                                self.vocab
                                    .review_scroll
                                    .saturating_add(delta)
                                    .min(self.vocab.review_max_scroll)
                            } else {
                                self.vocab.review_scroll.saturating_sub(delta)
                            };
                        }
                    }
                }
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    pub(super) fn handle_escape(&mut self) -> Vec<Action> {
        if let Some(Overlay::Vocab(_)) = &self.overlay {
            if self.vocab.pending_mutation.is_none() {
                self.overlay = None;
                self.vocab.retry_mutation = None;
            }
            return Vec::new();
        }
        if self.overlay.is_none() && matches!(self.view, View::Wordbook | View::Review) {
            if self.view == View::Wordbook
                && (self.vocab.search_focused || !self.vocab.search.value.is_empty())
            {
                self.vocab.search_focused = false;
                if !self.vocab.search.value.is_empty() {
                    self.vocab.search = Default::default();
                    self.vocab.reset_page();
                    return self.run_vocab_search();
                }
            }
            return Vec::new();
        }
        self.pending_copy_quit_op = None;
        self.pending_copy_quit_text = None;
        match &mut self.overlay {
            Some(Overlay::History(hist)) if hist.filter_active => {
                hist.filter_active = false;
                return Vec::new();
            }
            Some(Overlay::History(hist)) if hist.confirm_clear => {
                hist.cancel_clear();
                return Vec::new();
            }
            Some(Overlay::History(hist)) if !hist.filter.is_empty() => {
                hist.filter.clear();
                hist.filter_cursor = 0;
                hist.reset_selection();
                return Vec::new();
            }
            Some(Overlay::CommandPalette(pal)) if pal.screen != PaletteScreen::Root => {
                pal.screen = PaletteScreen::Root;
                let last = if self.blocked_wb_saves.is_empty() {
                    6
                } else {
                    7
                };
                pal.cursor = pal.root_cursor.min(last);
                pal.custom_lang.clear();
                pal.custom_lang_cursor = 0;
                return Vec::new();
            }
            Some(Overlay::TipPreview(state))
                if matches!(
                    state.as_ref(),
                    TipPreviewState::Ready {
                        editing: Some(_),
                        ..
                    }
                ) =>
            {
                if let TipPreviewState::Ready { editing, .. } = state.as_mut() {
                    *editing = None;
                }
                return Vec::new();
            }
            Some(_) => return self.close_active_overlay(),
            None => {}
        }
        if self.view == View::Followup
            && let Some(job_id) = self.followup_session_mut().active_job.take()
        {
            if let Some(last) = self.followup_session_mut().turns.last_mut()
                && !last.complete
            {
                last.error = Some("Cancelled".into());
                self.invalidate_last_followup_render();
            }
            return vec![Action::CancelJob(job_id)];
        }
        if self.followup_origin != FollowupOrigin::Translate && self.view == View::Followup {
            if self.mode == Mode::Insert {
                self.set_mode(Mode::Normal);
            } else {
                self.view = match self.followup_origin {
                    FollowupOrigin::Wordbook { .. } => View::Wordbook,
                    FollowupOrigin::Review { .. } => View::Review,
                    FollowupOrigin::Translate => unreachable!(),
                };
                self.followup_origin = FollowupOrigin::Translate;
                self.pending_g = false;
            }
            return Vec::new();
        }
        if let Some(action) = self.cancel_active_translation() {
            return vec![action];
        }
        let actions = self.cancel_workbench_loads();
        if !actions.is_empty() {
            return actions;
        }
        if self.mode == Mode::Insert {
            self.set_mode(Mode::Normal);
        } else if self.view == View::Followup {
            self.view = View::Translate;
        }
        Vec::new()
    }

    pub(super) fn cancel_active_translation(&mut self) -> Option<Action> {
        let job_id = self.active_translate_job()?;
        if !self.handle_translate_interrupt() {
            self.translation_stream = StreamState::Cancelled;
            self.reconcile_translation_snapshots(false);
        }
        Some(Action::CancelJob(job_id))
    }

    pub(super) fn close_active_overlay(&mut self) -> Vec<Action> {
        let preview_id = self.overlay.as_ref().and_then(Overlay::preview_id);
        if let Some(pending) = self.pending_save.take_if(|pending| {
            Some(pending.preview_id) == preview_id
                && matches!(pending.target, SaveTarget::TipFallback(_))
        }) {
            self.overlay = None;
            self.tip_needs_explicit_choice = false;
            return vec![Action::CancelJob(pending.job_id)];
        }
        if matches!(
            &self.overlay,
            Some(Overlay::CardPreview(s)) if matches!(s.as_ref(), CardPreviewState::Ready { save_state: SaveState::Saving { .. }, .. })
        ) || matches!(
            &self.overlay,
            Some(Overlay::TipPreview(s)) if matches!(s.as_ref(), TipPreviewState::Ready { save_state: SaveState::Saving { .. }, .. })
        ) {
            self.set_toast(
                ToastKind::Warning,
                "Save in progress — wait for result before closing",
            );
            return Vec::new();
        }
        let mut actions = Vec::new();
        if let Some(overlay) = self.overlay.take() {
            if matches!(overlay, Overlay::VocabWorkbench) {
                actions.extend(self.cancel_workbench_loads());
            }
            self.tip_needs_explicit_choice = false;
            if let Some(job_id) = self.active_sheet_job.take() {
                actions.push(Action::CancelJob(job_id));
            }
        }
        actions
    }

    pub(super) fn handle_insert_key(
        &mut self,
        spec: KeySpec,
        raw: KeyEvent,
        is_repeat: bool,
        matched: &mut bool,
    ) -> Vec<Action> {
        let kb = &self.config.keybindings.insert;
        if spec == kb.submit {
            if is_repeat {
                return Vec::new();
            }
            return match self.view {
                View::Translate => self.trigger_translation(),
                _ => self.trigger_followup(),
            };
        }
        let ctrl_j = KeySpec::ctrl('j');
        if spec == kb.newline
            || (spec == ctrl_j && self.config.keybindings.insert_alias_available(ctrl_j))
        {
            return match self.view {
                View::Translate => {
                    self.source_cursor =
                        insert_at_grapheme(&mut self.source_text, self.source_cursor, "\n");
                    self.mutate_source()
                }
                _ => {
                    let session = self.followup_session_mut();
                    session.cursor = insert_at_grapheme(&mut session.input, session.cursor, "\n");
                    self.mutate_followup();
                    Vec::new()
                }
            };
        }

        if spec == KeySpec::ctrl('u') && self.config.keybindings.insert_alias_available(spec) {
            return match self.view {
                View::Translate => {
                    if !self.source_text.is_empty() {
                        self.source_text.clear();
                        self.source_cursor = 0;
                        return self.mutate_source();
                    }
                    self.preferred_cursor_col = None;
                    Vec::new()
                }
                _ => {
                    if !self.followup_session().input.is_empty() {
                        self.followup_session_mut().input.clear();
                        self.followup_session_mut().cursor = 0;
                        self.mutate_followup();
                    }
                    Vec::new()
                }
            };
        }

        if spec == KeySpec::ctrl('w') && self.config.keybindings.insert_alias_available(spec) {
            return match self.view {
                View::Translate => {
                    if let Some(next_cur) =
                        remove_word_before_grapheme(&mut self.source_text, self.source_cursor)
                    {
                        self.source_cursor = next_cur;
                        return self.mutate_source();
                    }
                    Vec::new()
                }
                _ => {
                    let session = self.followup_session_mut();
                    if let Some(next_cur) =
                        remove_word_before_grapheme(&mut session.input, session.cursor)
                    {
                        self.followup_session_mut().cursor = next_cur;
                        self.mutate_followup();
                    }
                    Vec::new()
                }
            };
        }

        let code = if spec == KeySpec::ctrl('a')
            && self.config.keybindings.insert_alias_available(spec)
        {
            KeyCode::Home
        } else if spec == KeySpec::ctrl('e') && self.config.keybindings.insert_alias_available(spec)
        {
            KeyCode::End
        } else {
            raw.code
        };
        match code {
            KeyCode::Left => {
                self.preferred_cursor_col = None;
                match self.view {
                    View::Translate => self.source_cursor = self.source_cursor.saturating_sub(1),
                    _ => {
                        self.followup_session_mut().cursor =
                            self.followup_session().cursor.saturating_sub(1)
                    }
                }
                Vec::new()
            }
            KeyCode::Right => {
                self.preferred_cursor_col = None;
                match self.view {
                    View::Translate => {
                        let max = self.source_text.graphemes(true).count();
                        if self.source_cursor < max {
                            self.source_cursor += 1;
                        }
                    }
                    _ => {
                        let max = self.followup_session().input.graphemes(true).count();
                        if self.followup_session().cursor < max {
                            self.followup_session_mut().cursor += 1;
                        }
                    }
                }
                Vec::new()
            }
            KeyCode::Up => {
                let w = self.input_inner_width.max(1);
                let cur = match self.view {
                    View::Translate => self.source_cursor,
                    _ => self.followup_session().cursor,
                };
                let pref = self.preferred_cursor_col;
                let (next_idx, next_pref) = match self.view {
                    View::Translate => self.source_editor_layout(w).move_vertical(cur, -1, pref),
                    _ => self.followup_editor_layout(w).move_vertical(cur, -1, pref),
                };
                match self.view {
                    View::Translate => self.source_cursor = next_idx,
                    _ => self.followup_session_mut().cursor = next_idx,
                }
                self.preferred_cursor_col = Some(next_pref);
                Vec::new()
            }
            KeyCode::Down => {
                let w = self.input_inner_width.max(1);
                let cur = match self.view {
                    View::Translate => self.source_cursor,
                    _ => self.followup_session().cursor,
                };
                let pref = self.preferred_cursor_col;
                let (next_idx, next_pref) = match self.view {
                    View::Translate => self.source_editor_layout(w).move_vertical(cur, 1, pref),
                    _ => self.followup_editor_layout(w).move_vertical(cur, 1, pref),
                };
                match self.view {
                    View::Translate => self.source_cursor = next_idx,
                    _ => self.followup_session_mut().cursor = next_idx,
                }
                self.preferred_cursor_col = Some(next_pref);
                Vec::new()
            }
            KeyCode::Home => {
                self.preferred_cursor_col = None;
                match self.view {
                    View::Translate => {
                        self.source_cursor =
                            WrappedEditorLayout::line_home(&self.source_text, self.source_cursor);
                    }
                    _ => {
                        self.followup_session_mut().cursor = WrappedEditorLayout::line_home(
                            &self.followup_session().input,
                            self.followup_session().cursor,
                        );
                    }
                }
                Vec::new()
            }
            KeyCode::End => {
                self.preferred_cursor_col = None;
                match self.view {
                    View::Translate => {
                        self.source_cursor =
                            WrappedEditorLayout::line_end(&self.source_text, self.source_cursor);
                    }
                    _ => {
                        self.followup_session_mut().cursor = WrappedEditorLayout::line_end(
                            &self.followup_session().input,
                            self.followup_session().cursor,
                        );
                    }
                }
                Vec::new()
            }
            KeyCode::Backspace => match self.view {
                View::Translate => {
                    if let Some(next_cur) =
                        remove_before_grapheme(&mut self.source_text, self.source_cursor)
                    {
                        self.source_cursor = next_cur;
                        return self.mutate_source();
                    }
                    Vec::new()
                }
                _ => {
                    let session = self.followup_session_mut();
                    if let Some(next_cur) =
                        remove_before_grapheme(&mut session.input, session.cursor)
                    {
                        self.followup_session_mut().cursor = next_cur;
                        self.mutate_followup();
                    }
                    Vec::new()
                }
            },
            KeyCode::Delete => match self.view {
                View::Translate => {
                    if remove_at_grapheme(&mut self.source_text, self.source_cursor) {
                        return self.mutate_source();
                    }
                    Vec::new()
                }
                _ => {
                    let session = self.followup_session_mut();
                    if remove_at_grapheme(&mut session.input, session.cursor) {
                        self.mutate_followup();
                    }
                    Vec::new()
                }
            },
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
                match self.view {
                    View::Translate => {
                        self.source_cursor =
                            insert_at_grapheme(&mut self.source_text, self.source_cursor, s);
                        self.mutate_source()
                    }
                    _ => {
                        let session = self.followup_session_mut();
                        session.cursor = insert_at_grapheme(&mut session.input, session.cursor, s);
                        self.mutate_followup();
                        Vec::new()
                    }
                }
            }
            _ => {
                *matched = false;
                Vec::new()
            }
        }
    }

    pub(super) fn handle_overlay_key(
        &mut self,
        spec: KeySpec,
        raw: KeyEvent,
        is_repeat: bool,
        matched: &mut bool,
    ) -> Vec<Action> {
        let enter_spec = KeySpec::new(KeyCode::Enter, KeyModifiers::NONE);
        let was_pending_g = self.pending_g;
        self.pending_g = false;
        if matches!(self.overlay, Some(Overlay::Help { .. })) && spec == KeySpec::char('?') {
            return if is_repeat {
                Vec::new()
            } else {
                self.close_active_overlay()
            };
        }
        let Some(ov) = self.overlay.take() else {
            *matched = false;
            return Vec::new();
        };
        let prev_dispatch = self.dispatching_overlay.replace(ov.kind());
        let actions = match ov {
            Overlay::ManualPhrase {
                mut input,
                mut cursor,
            } => {
                if spec == enter_spec {
                    if is_repeat {
                        self.overlay = Some(Overlay::ManualPhrase { input, cursor });
                        self.dispatching_overlay = prev_dispatch;
                        return Vec::new();
                    }
                    let trimmed = input.trim().to_string();
                    if trimmed.is_empty() {
                        self.overlay = Some(Overlay::ManualPhrase { input, cursor });
                        self.set_toast(ToastKind::Warning, "Enter a word or phrase to preview");
                        self.dispatching_overlay = prev_dispatch;
                        return Vec::new();
                    }
                    let acts = self.start_card_preview(trimmed);
                    self.dispatching_overlay = prev_dispatch;
                    return acts;
                }
                *matched = edit_single_line(&mut input, &mut cursor, spec, raw);
                self.overlay = Some(Overlay::ManualPhrase { input, cursor });
                Vec::new()
            }
            Overlay::VocabWorkbench => {
                self.handle_workbench_key(spec, is_repeat, was_pending_g, matched)
            }
            Overlay::History(hist) => {
                let actions =
                    self.handle_history_key(hist, spec, raw, is_repeat, was_pending_g, matched);
                if *matched
                    && spec != KeySpec::char('D')
                    && let Some(Overlay::History(hist)) = &mut self.overlay
                {
                    hist.cancel_clear();
                }
                actions
            }
            Overlay::CardPreview(box_state) => {
                self.handle_card_preview_key(*box_state, spec, is_repeat, matched)
            }
            Overlay::TipPreview(box_state) => {
                self.handle_tip_preview_key(*box_state, spec, raw, is_repeat, matched)
            }
            Overlay::CommandPalette(pal) => {
                self.handle_palette_key(pal, spec, raw, is_repeat, matched)
            }
            Overlay::Help { mut scroll } => {
                let max_scroll = self.help_max_scroll;
                scroll = scroll.min(max_scroll);
                if spec == KeySpec::char('g') {
                    if was_pending_g {
                        scroll = 0;
                    } else {
                        self.pending_g = true;
                    }
                } else if spec == KeySpec::char('G') {
                    scroll = max_scroll;
                } else if spec == self.config.keybindings.translate_normal.scroll_down
                    || spec == KeySpec::new(KeyCode::Down, KeyModifiers::NONE)
                {
                    scroll = scroll.saturating_add(1).min(max_scroll);
                } else if spec == self.config.keybindings.translate_normal.scroll_up
                    || spec == KeySpec::new(KeyCode::Up, KeyModifiers::NONE)
                {
                    scroll = scroll.saturating_sub(1);
                } else if spec == self.config.keybindings.translate_normal.half_page_down
                    || spec == KeySpec::new(KeyCode::PageDown, KeyModifiers::NONE)
                {
                    scroll = scroll
                        .saturating_add((self.help_viewport_height / 2).max(1))
                        .min(max_scroll);
                } else if spec == self.config.keybindings.translate_normal.half_page_up
                    || spec == KeySpec::new(KeyCode::PageUp, KeyModifiers::NONE)
                {
                    scroll = scroll.saturating_sub((self.help_viewport_height / 2).max(1));
                } else {
                    *matched = false;
                }
                self.overlay = Some(Overlay::Help { scroll });
                Vec::new()
            }
            Overlay::Vocab(modal) => {
                self.handle_vocab_modal_key(*modal, spec, raw, is_repeat, matched)
            }
        };
        self.dispatching_overlay = prev_dispatch;
        actions
    }
}

pub(super) fn scroll_vocab_card(scroll: &mut u16, max: u16, height: u16, key: char) {
    let step = (height / 2).max(1);
    *scroll = match key {
        'g' => 0,
        'G' => max,
        'j' => scroll.saturating_add(1).min(max),
        'k' => scroll.saturating_sub(1),
        '\x15' => scroll.saturating_sub(step),
        '\x04' => scroll.saturating_add(step).min(max),
        _ => *scroll,
    };
}

pub(crate) fn edit_single_line(
    value: &mut String,
    cursor: &mut usize,
    spec: KeySpec,
    raw: KeyEvent,
) -> bool {
    match (spec.code, spec.modifiers) {
        (KeyCode::Home, KeyModifiers::NONE) | (KeyCode::Char('a'), KeyModifiers::CONTROL) => {
            *cursor = 0;
        }
        (KeyCode::End, KeyModifiers::NONE) | (KeyCode::Char('e'), KeyModifiers::CONTROL) => {
            *cursor = value.graphemes(true).count();
        }
        (KeyCode::Left, KeyModifiers::NONE) => *cursor = cursor.saturating_sub(1),
        (KeyCode::Right, KeyModifiers::NONE) => {
            *cursor = (*cursor + 1).min(value.graphemes(true).count());
        }
        (KeyCode::Char('u'), KeyModifiers::CONTROL) => {
            value.clear();
            *cursor = 0;
        }
        (KeyCode::Char('w'), KeyModifiers::CONTROL) => {
            *cursor = remove_word_before_grapheme(value, *cursor).unwrap_or(*cursor);
        }
        (KeyCode::Backspace, KeyModifiers::NONE) => {
            *cursor = remove_before_grapheme(value, *cursor).unwrap_or(*cursor);
        }
        (KeyCode::Delete, KeyModifiers::NONE) => {
            remove_at_grapheme(value, *cursor);
        }
        _ => {
            let KeyCode::Char(c) = raw.code else {
                return false;
            };
            if !(raw.modifiers - KeyModifiers::SHIFT).is_empty() {
                return false;
            }
            *cursor = insert_at_grapheme(value, *cursor, c.encode_utf8(&mut [0; 4]));
        }
    }
    true
}

fn grapheme_byte_offset(s: &str, grapheme_idx: usize) -> usize {
    s.grapheme_indices(true)
        .nth(grapheme_idx)
        .map(|(byte_idx, _)| byte_idx)
        .unwrap_or(s.len())
}

pub(crate) fn insert_at_grapheme(s: &mut String, cursor: usize, text: &str) -> usize {
    let byte_idx = grapheme_byte_offset(s, cursor);
    s.insert_str(byte_idx, text);
    let end_byte = byte_idx + text.len();
    s.grapheme_indices(true)
        .take_while(|&(idx, _)| idx < end_byte)
        .count()
}

pub(super) fn remove_before_grapheme(s: &mut String, cursor: usize) -> Option<usize> {
    if cursor == 0 {
        return None;
    }
    let start = grapheme_byte_offset(s, cursor - 1);
    let end = grapheme_byte_offset(s, cursor);
    if start < end {
        s.replace_range(start..end, "");
        return Some(cursor - 1);
    }
    None
}

pub(super) fn remove_at_grapheme(s: &mut String, cursor: usize) -> bool {
    let start = grapheme_byte_offset(s, cursor);
    let end = grapheme_byte_offset(s, cursor + 1);
    if start < end {
        s.replace_range(start..end, "");
        return true;
    }
    false
}

pub(super) fn remove_word_before_grapheme(s: &mut String, cursor: usize) -> Option<usize> {
    if cursor == 0 {
        return None;
    }
    let graphemes: Vec<&str> = s.graphemes(true).collect();
    let mut new_cur = cursor.min(graphemes.len());
    while new_cur > 0 && graphemes[new_cur - 1].chars().all(char::is_whitespace) {
        new_cur -= 1;
    }
    while new_cur > 0 && !graphemes[new_cur - 1].chars().all(char::is_whitespace) {
        new_cur -= 1;
    }
    let start = grapheme_byte_offset(s, new_cur);
    let end = grapheme_byte_offset(s, cursor);
    if start < end {
        s.replace_range(start..end, "");
        return Some(new_cur);
    }
    None
}
