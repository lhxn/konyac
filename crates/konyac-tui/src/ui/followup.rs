use crate::app::{App, FollowupTurn, Mode};
use crate::editor_layout::WrappedEditorLayout;
use crate::markdown::{render_markdown, wrap_plain_text};
use crate::ui::state::{EditorLayoutCache, FollowupTurnCache, UiState};
use crate::ui::theme::Theme;
use crate::ui::widgets::empty::render_empty_state;
use crate::ui::widgets::panel::{card_block, card_h_pad, pad_card_inner, render_scrollbar};
use crate::ui::{anchored_viewport_skip, icons_for, truncate_to_width};
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::Paragraph;

fn ensure_followup_layout<'a>(
    app: &App,
    ui: &'a mut UiState,
    width: u16,
) -> &'a WrappedEditorLayout {
    let session = app.followup_session();
    let invalid = !matches!(
        &ui.followup_editor_cache,
        Some(c) if c.width == width && c.revision == session.draft_gen
    );
    if invalid {
        ui.followup_editor_cache = Some(EditorLayoutCache {
            width,
            revision: session.draft_gen,
            layout: WrappedEditorLayout::build(&session.input, width),
        });
    }
    &ui.followup_editor_cache.as_ref().unwrap().layout
}

pub fn render_followup(frame: &mut Frame, area: Rect, app: &App, ui: &mut UiState, theme: &Theme) {
    if area.width == 0 || area.height == 0 {
        return;
    }

    let in_focused = app.mode == Mode::Insert && app.overlay.is_none();
    let res_focused = app.mode == Mode::Normal && app.overlay.is_none();

    let card_inner_w = area.width.saturating_sub(2);
    let h_pad = card_h_pad(card_inner_w);
    let inner_w = card_inner_w.saturating_sub(h_pad * 2).max(1);
    ui.metrics.input_inner_width = inner_w;
    let desired_in_rows = ensure_followup_layout(app, ui, inner_w)
        .visual_rows()
        .clamp(1, 3) as u16;
    let v_pad_total: u16 = if area.height >= 14 { 2 } else { 0 };
    let ask_card_h = (desired_in_rows + 2 + v_pad_total).min(area.height.saturating_sub(5).max(3));

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),          // 1-row context strip
            Constraint::Min(3),             // conversation card
            Constraint::Length(ask_card_h), // ask follow-up card
        ])
        .split(area);

    ui.hit_map.followup_turns = Some(chunks[1]);
    ui.hit_map.followup_input = Some(chunks[2]);

    render_context_strip(frame, chunks[0], app, theme);
    render_turns_card(frame, chunks[1], app, ui, res_focused, theme);
    render_ask_card(frame, chunks[2], app, ui, in_focused, theme);
}

fn render_context_strip(frame: &mut Frame, area: Rect, app: &App, theme: &Theme) {
    let icons = icons_for(app);
    let src = if app.translated_source.trim().is_empty() {
        "(empty)".to_string()
    } else {
        app.translated_source
            .lines()
            .next()
            .unwrap_or("")
            .to_string()
    };
    let trans = app
        .followup_session()
        .base_translation
        .as_deref()
        .unwrap_or(&app.translation_text)
        .lines()
        .next()
        .unwrap_or("");
    let summary = if let Some(entry) = app.word_followup_entry() {
        let gloss = entry
            .senses
            .iter()
            .map(|sense| sense.gloss.as_str())
            .collect::<Vec<_>>()
            .join("; ");
        format!(
            "{} ({} {} {}) · {gloss}",
            entry.lemma, entry.source_lang, icons.arrow, entry.target_lang
        )
    } else if trans.trim().is_empty() {
        src
    } else {
        format!("{src} {} {trans}", icons.arrow)
    };
    let head = format!(" {}Context", icons.context);
    let sep = " · ";
    let head_w = unicode_width::UnicodeWidthStr::width(head.as_str());
    let sep_w = unicode_width::UnicodeWidthStr::width(sep);
    let avail = usize::from(area.width);
    let line = if head_w + sep_w < avail {
        let clipped = truncate_to_width(&summary, avail - head_w - sep_w);
        Line::from(vec![
            Span::styled(head, Style::default().fg(theme.accent)),
            Span::styled(sep, Style::default().fg(theme.text_dim)),
            Span::styled(clipped, Style::default().fg(theme.text_secondary)),
        ])
    } else {
        Line::styled(
            truncate_to_width(&head, avail),
            Style::default().fg(theme.accent),
        )
    };
    frame.render_widget(Paragraph::new(line), area);
}

fn render_turns_card(
    frame: &mut Frame,
    card_area: Rect,
    app: &App,
    ui: &mut UiState,
    res_focused: bool,
    theme: &Theme,
) {
    let icons = icons_for(app);
    let title = Line::from(Span::styled(
        format!(" {}Thread ", icons.thread),
        theme.title_style(res_focused),
    ));
    let block = card_block(title, res_focused, theme, icons);
    let inner = block.inner(card_area);
    frame.render_widget(block, card_area);

    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let area = pad_card_inner(inner);
    if area.width == 0 || area.height == 0 {
        return;
    }
    ui.hit_map.followup_turns_body = Some(area);

    let for_word = app.word_followup_entry().is_some();
    let session = app.followup_session();
    ui.metrics.followup_for_word = for_word;
    ui.metrics.followup_viewport_height = area.height.max(1);
    if session.turns.is_empty() {
        ui.followup_render_cache.turns.clear();
        ui.followup_render_cache.turn_ranges.clear();
        ui.metrics.followup_turn_ranges.clear();
        ui.metrics.followup_max_scroll = 0;
        render_empty_state(
            frame,
            area,
            "Ask about grammar, vocabulary nuances, mnemonics, or alternative phrasings...".into(),
            theme.text_muted,
        );
        return;
    }

    let tick = app.spinner_tick;
    let key = (for_word, area.width, theme.key);
    if ui.followup_render_cache.key != Some(key) {
        ui.followup_render_cache.turns.clear();
        ui.followup_render_cache.turn_ranges.clear();
        ui.followup_render_cache.key = Some(key);
    }

    let cache_turns = &mut ui.followup_render_cache.turns;
    cache_turns.truncate(session.turns.len());
    let mut dirty_from = cache_turns.len();
    for (idx, turn) in session.turns.iter().enumerate() {
        if idx >= cache_turns.len() || cache_turns[idx].rev != turn.rev {
            dirty_from = idx;
            break;
        }
    }
    if dirty_from < session.turns.len() {
        cache_turns.truncate(dirty_from);
        ui.followup_render_cache.turn_ranges.truncate(dirty_from);
    }
    let mut total_lines = ui
        .followup_render_cache
        .turn_ranges
        .last()
        .map_or(0, |&(_, end)| end + 1);
    for turn in &session.turns[cache_turns.len()..] {
        let text = render_turn_body(turn, area.width, theme);
        let end = total_lines + text.lines.len();
        ui.followup_render_cache
            .turn_ranges
            .push((total_lines, end));
        cache_turns.push(FollowupTurnCache {
            rev: turn.rev,
            text,
        });
        total_lines = end + 1;
    }
    ui.metrics.followup_turn_ranges = ui.followup_render_cache.turn_ranges.clone();

    let max_scroll = total_lines
        .saturating_sub(usize::from(area.height))
        .min(usize::from(u16::MAX)) as u16;
    ui.metrics.followup_max_scroll = max_scroll;
    let scroll = if session.follow_tail && session.active_job.is_some() {
        max_scroll
    } else {
        session.scroll.min(max_scroll)
    };
    ui.hit_map.followup_scroll = scroll;

    let top = usize::from(scroll);
    let bottom = (top + usize::from(area.height)).min(total_lines);
    let ranges = &ui.followup_render_cache.turn_ranges;
    let first = ranges.partition_point(|&(_, end)| end < top);
    let mut visible = Vec::with_capacity(bottom.saturating_sub(top));
    for (idx, &(start, end)) in ranges.iter().enumerate().skip(first) {
        if start >= bottom {
            break;
        }
        let selected = idx == session.selected;
        let turn = &session.turns[idx];
        for row in top.max(start)..bottom.min(end + 1) {
            if row == end {
                visible.push(Line::default());
                continue;
            }
            let ascii = icons.mode == crate::config::IconMode::Ascii;
            let bar = match (selected, row == start, res_focused) {
                (false, _, _) => Span::raw("  "),
                (true, true, true) => Span::styled(
                    if ascii { "> " } else { "▎ " },
                    Style::default()
                        .fg(theme.accent)
                        .add_modifier(Modifier::BOLD),
                ),
                (true, true, false) => Span::styled(
                    if ascii { "> " } else { "▎ " },
                    Style::default().fg(theme.text_muted),
                ),
                (true, false, _) => Span::styled(
                    if ascii { "| " } else { "│ " },
                    Style::default().fg(theme.text_muted),
                ),
            };
            let mut line = ui.followup_render_cache.turns[idx].text.lines[row - start].clone();
            if row + 1 == end && !turn.complete && turn.error.is_none() {
                line = Line::styled(
                    format!("{} streaming…", icons.spinner(tick)),
                    Style::default().fg(theme.text_muted),
                );
            }
            line.spans.insert(0, bar);
            visible.push(line);
        }
    }
    frame.render_widget(Paragraph::new(visible), area);
    render_scrollbar(
        frame,
        card_area,
        total_lines,
        area.height as usize,
        scroll,
        theme,
        icons,
    );
}

fn render_turn_body(turn: &FollowupTurn, width: u16, theme: &Theme) -> Text<'static> {
    let q_style = Style::default()
        .fg(theme.accent)
        .add_modifier(Modifier::BOLD);
    let mut lines: Vec<Line<'static>> =
        wrap_plain_text(&turn.question, width.saturating_sub(5).max(1))
            .into_iter()
            .enumerate()
            .map(|(idx, part)| {
                let prefix = if idx == 0 { "Q: " } else { "   " };
                Line::from(vec![
                    Span::styled(prefix, q_style),
                    Span::styled(part, q_style),
                ])
            })
            .collect();
    if lines.is_empty() {
        lines.push(Line::from(Span::styled("Q: ", q_style)));
    }
    let answer = render_markdown(&turn.answer, width.saturating_sub(5).max(1), theme.accent);
    for (idx, mut line) in answer.lines.into_iter().enumerate() {
        let prefix = if idx == 0 {
            Span::styled(
                "A: ",
                Style::default()
                    .fg(theme.insert_bg)
                    .add_modifier(Modifier::BOLD),
            )
        } else {
            Span::raw("   ")
        };
        line.spans.insert(0, prefix);
        lines.push(line);
    }
    if let Some(error) = &turn.error {
        lines.push(Line::styled(
            format!("[Error: {error}]"),
            Style::default().fg(theme.error),
        ));
    } else if !turn.complete {
        lines.push(Line::default());
    }
    Text::from(lines)
}

fn render_ask_card(
    frame: &mut Frame,
    card_area: Rect,
    app: &App,
    ui: &mut UiState,
    focused: bool,
    theme: &Theme,
) {
    let icons = icons_for(app);
    let title = Line::from(Span::styled(
        format!(" {}Ask ", icons.ask),
        theme.title_style(focused),
    ));
    let block = card_block(title, focused, theme, icons);
    let inner = block.inner(card_area);
    frame.render_widget(block, card_area);

    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let in_area = pad_card_inner(inner);
    if in_area.width == 0 || in_area.height == 0 {
        return;
    }

    let cursor = app.followup_session().cursor;
    let empty = app.followup_session().input.is_empty();
    let hint = empty.then(|| {
        if focused {
            format!(
                "Type follow-up question... ({} send)",
                app.config.keybindings.insert.submit
            )
        } else {
            format!(
                "Press '{}' to ask a follow-up question...",
                app.config.keybindings.followup_normal.enter_insert
            )
        }
    });
    let _ = ensure_followup_layout(app, ui, in_area.width);
    let layout = &ui.followup_editor_cache.as_ref().unwrap().layout;
    let (cursor_row, cursor_col) = if focused {
        layout.cursor_pos(cursor)
    } else {
        (0, 0)
    };
    let mut skip = 0usize;
    if let Some(hint) = hint {
        frame.render_widget(
            Paragraph::new(Span::styled(
                truncate_to_width(&hint, in_area.width as usize),
                Style::default().fg(theme.text_muted),
            )),
            in_area,
        );
    } else {
        let visible = in_area.height as usize;
        skip = anchored_viewport_skip(layout.visual_rows(), visible, cursor_row, focused);
        let lines: Vec<Line> = layout
            .lines()
            .iter()
            .skip(skip)
            .take(visible)
            .map(|line| Line::from(line.as_str()))
            .collect();
        frame.render_widget(Paragraph::new(lines), in_area);
    }

    if focused {
        let visible_row = cursor_row.saturating_sub(skip);
        if visible_row < in_area.height as usize {
            let cx = in_area.x + cursor_col.min(in_area.width.saturating_sub(1) as usize) as u16;
            let cy = in_area.y + visible_row as u16;
            frame.set_cursor_position(Position { x: cx, y: cy });
        }
    }
}
