use crate::app::{App, HistoryFocus, HistoryOverlayState};
use crate::history::{HistoryEntry, format_relative_time, now_unix_secs};
use crate::markdown::{render_markdown, wrap_plain_text};
use crate::ui::hints::modal_hints_for;
use crate::ui::icons::IconSet;
use crate::ui::icons_for;
use crate::ui::state::{DetailRenderCache, ListHitArea, UiState};
use crate::ui::theme::Theme;
use crate::ui::truncate_to_width;
use crate::ui::visible_cached_lines;
use crate::ui::widgets::empty::render_empty_state;
use crate::ui::widgets::input::render_single_line_input;
use crate::ui::widgets::modal::{render_modal_bottom, render_modal_frame};
use crate::ui::widgets::panel::{render_divider, render_scrollbar};
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::Paragraph;
use unicode_width::UnicodeWidthStr;

pub fn render(
    frame: &mut Frame,
    area: Rect,
    hist: &HistoryOverlayState,
    app: &App,
    ui: &mut UiState,
    theme: &Theme,
) {
    let icons = icons_for(app);
    let filtered = hist.matching_indices(app);
    let total_all = app.history.len();
    let title = if hist.filter.trim().is_empty() {
        format!(" {}Translation History ({total_all}) ", icons.history)
    } else {
        format!(
            " {}Translation History ({}/{total_all}) ",
            icons.history,
            filtered.len()
        )
    };
    let (popup, body_all, hint_area) = render_modal_frame(
        frame,
        area,
        88,
        84,
        40,
        12,
        &title,
        theme.accent,
        icons,
        theme,
    );
    ui.hit_map.overlay_rect = Some(popup);

    let wide = body_all.width >= 72;
    ui.metrics.history_wide = wide;
    let mut hints = Vec::new();
    if !wide && !hist.filter_active && !hist.confirm_clear {
        hints.push(("Tab".into(), "Pane"));
    }
    hints.extend(modal_hints_for(app, icons.spinner(app.spinner_tick)));
    render_modal_bottom(frame, app, hint_area, &hints, theme);

    if body_all.height < 3 {
        return;
    }
    let (search_area, search_div, body) = if body_all.height >= 5 {
        let vsplit = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Min(1),
            ])
            .split(body_all);
        (vsplit[0], Some(vsplit[1]), vsplit[2])
    } else {
        let vsplit = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(1), Constraint::Min(1)])
            .split(body_all);
        (vsplit[0], None, vsplit[1])
    };
    if let Some(div) = search_div {
        render_divider(frame, div, theme, icons);
    }

    if !hist.confirm_clear {
        ui.hit_map.overlay_input = Some(search_area);
    }
    if hist.filter_active {
        render_single_line_input(
            frame,
            search_area,
            Span::styled(
                format!("{}Filter: ", icons.search),
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD),
            ),
            &hist.filter,
            hist.filter_cursor,
            theme,
        );
    } else {
        let search_line = if hist.confirm_clear {
            Line::from(Span::styled(
                format!(
                    "{}Press D again to confirm clearing all history",
                    icons.warn
                ),
                Style::default()
                    .fg(theme.warning)
                    .add_modifier(Modifier::BOLD),
            ))
        } else if !hist.filter.is_empty() {
            Line::from(vec![
                Span::styled(
                    format!("{}Filter: ", icons.search),
                    Style::default().fg(theme.accent),
                ),
                Span::raw(hist.filter.clone()),
            ])
        } else {
            Line::from(Span::styled(
                format!("{}No active filter", icons.search),
                Style::default().fg(theme.text_muted),
            ))
        };
        frame.render_widget(Paragraph::new(search_line), search_area);
    }

    if filtered.is_empty() {
        let msg = if app.history.is_empty() {
            "No saved translations yet. Complete a translation to record history."
        } else {
            "No history entries match your search filter."
        };
        render_empty_state(frame, body, msg.into(), theme.text_muted);
        return;
    }

    let cursor = hist.cursor.min(filtered.len() - 1);
    if wide {
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Percentage(42),
                Constraint::Length(3),
                Constraint::Min(1),
            ])
            .split(body);
        render_history_list(
            frame,
            cols[0],
            hist.scroll,
            cursor,
            &filtered,
            &app.history,
            ui,
            theme,
            icons,
        );
        let sep_lines: Vec<Line<'static>> = (0..cols[1].height)
            .map(|_| {
                Line::from(Span::styled(
                    format!(" {} ", icons.sep),
                    Style::default().fg(theme.divider),
                ))
            })
            .collect();
        frame.render_widget(Paragraph::new(sep_lines), cols[1]);
        ui.metrics.history_preview_viewport_height = cols[2].height;
        render_history_preview(
            frame, cols[2], popup, hist, cursor, &filtered, app, ui, icons, theme,
        );
    } else {
        match hist.narrow_focus {
            HistoryFocus::List => render_history_list(
                frame,
                body,
                hist.scroll,
                cursor,
                &filtered,
                &app.history,
                ui,
                theme,
                icons,
            ),
            HistoryFocus::Preview => {
                ui.metrics.history_preview_viewport_height = body.height;
                render_history_preview(
                    frame, body, popup, hist, cursor, &filtered, app, ui, icons, theme,
                );
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn render_history_list(
    frame: &mut Frame,
    area: Rect,
    hist_scroll: u16,
    cursor: usize,
    filtered: &[usize],
    history: &[HistoryEntry],
    ui: &mut UiState,
    theme: &Theme,
    icons: IconSet,
) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    let vh = area.height as usize;
    let mut scroll = hist_scroll;
    if (cursor as u16) < scroll {
        scroll = cursor as u16;
    } else if cursor as u16 >= scroll.saturating_add(area.height) {
        scroll = (cursor as u16 + 1).saturating_sub(area.height);
    }
    scroll = scroll.min(filtered.len().saturating_sub(vh) as u16);
    ui.metrics.history_list_scroll = scroll;

    let now = now_unix_secs();
    let w = area.width as usize;
    let mut lines = Vec::with_capacity(vh.min(filtered.len()));
    let top = usize::from(scroll);

    for (pos, &real_idx) in filtered.iter().enumerate().skip(top).take(vh) {
        let entry = &history[real_idx];
        let is_cur = pos == cursor;
        let mark = if is_cur {
            if icons.mode == crate::config::IconMode::Ascii {
                icons.caret
            } else {
                crate::ui::widgets::tabs::bar_glyph(icons)
            }
        } else {
            " "
        };
        let rel = format_relative_time(now, entry.timestamp_secs);
        let fu_tag = if entry.followup_turns.is_empty() {
            String::new()
        } else {
            format!(" · {}fu", entry.followup_turns.len())
        };
        let right_meta = format!("  {}{fu_tag} · {rel}", entry.target_lang);
        let src_preview = if entry.source_text.trim().is_empty() {
            "(empty)".to_string()
        } else {
            entry
                .source_text
                .lines()
                .next()
                .unwrap_or("")
                .trim()
                .to_string()
        };
        let prefix = format!("{mark} ");
        let budget = w.saturating_sub(prefix.width() + right_meta.width());
        let mid = truncate_to_width(&src_preview, budget);
        let pad = w.saturating_sub(prefix.width() + mid.width() + right_meta.width());

        let (prefix_style, style) = if is_cur {
            (
                Style::default()
                    .fg(theme.accent)
                    .bg(theme.selection_bg)
                    .add_modifier(Modifier::BOLD),
                theme.selection_style(),
            )
        } else {
            (Style::default(), Style::default())
        };
        let meta_style = if is_cur {
            Style::default()
                .fg(theme.text_secondary)
                .bg(theme.selection_bg)
        } else {
            Style::default().fg(theme.text_muted)
        };
        lines.push(Line::from(vec![
            Span::styled(prefix, prefix_style),
            Span::styled(mid, style),
            Span::styled(" ".repeat(pad), style),
            Span::styled(right_meta, meta_style),
        ]));
    }

    let rendered_rows = lines.len();
    frame.render_widget(Paragraph::new(lines), area);
    ui.hit_map.overlay_list = Some(ListHitArea {
        rect: area,
        first_row: top,
        row_count: rendered_rows,
    });
}

fn build_history_preview_text(entry: &HistoryEntry, width: u16, theme: &Theme) -> Text<'static> {
    let mut lines: Vec<Line<'static>> = Vec::new();
    let meta = if let Some(ref m) = entry.model {
        format!(
            "{} · {} ({})",
            entry.target_lang,
            m.rsplit('/').next().unwrap_or(m),
            format_relative_time(now_unix_secs(), entry.timestamp_secs)
        )
    } else {
        format!(
            "{} ({})",
            entry.target_lang,
            format_relative_time(now_unix_secs(), entry.timestamp_secs)
        )
    };
    lines.push(Line::from(Span::styled(
        meta,
        Style::default().fg(theme.text_muted),
    )));
    lines.push(Line::default());

    lines.push(Line::from(Span::styled(
        "Source:",
        Style::default()
            .fg(theme.accent)
            .add_modifier(Modifier::BOLD),
    )));
    if entry.source_text.trim().is_empty() {
        lines.push(Line::from(Span::styled(
            "(empty)",
            Style::default().fg(theme.text_secondary),
        )));
    } else {
        for raw in entry.source_text.lines() {
            for l in wrap_plain_text(raw, width) {
                lines.push(Line::from(l));
            }
        }
    }

    lines.push(Line::default());
    lines.push(Line::from(Span::styled(
        "Translation:",
        Style::default()
            .fg(theme.success)
            .add_modifier(Modifier::BOLD),
    )));
    lines.extend(render_markdown(&entry.translation_text, width, theme.accent).lines);

    if !entry.followup_turns.is_empty() {
        lines.push(Line::default());
        lines.push(Line::from(Span::styled(
            format!("Follow-up ({} turns):", entry.followup_turns.len()),
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        )));
        for (q, a) in &entry.followup_turns {
            for l in wrap_plain_text(&format!("Q: {q}"), width) {
                lines.push(Line::from(Span::styled(
                    l,
                    Style::default().fg(theme.accent),
                )));
            }
            lines.extend(render_markdown(a, width, theme.accent).lines);
            lines.push(Line::default());
        }
    }
    Text::from(lines)
}

#[allow(clippy::too_many_arguments)]
fn render_history_preview(
    frame: &mut Frame,
    area: Rect,
    popup_area: Rect,
    hist: &HistoryOverlayState,
    cursor: usize,
    filtered: &[usize],
    app: &App,
    ui: &mut UiState,
    icons: IconSet,
    theme: &Theme,
) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let entry = &app.history[filtered[cursor]];
    let rev = app.history_revision();
    let needs_rebuild = !matches!(
        ui.history_preview_cache.as_ref(),
        Some(c)
            if c.rev == rev
                && c.key == entry.id
                && c.width == area.width
                && c.theme == theme.key
                && c.icon_mode == icons.mode
    );
    if needs_rebuild {
        let rendered = build_history_preview_text(entry, area.width, theme);
        ui.history_preview_cache = Some(DetailRenderCache {
            key: entry.id.clone(),
            rev,
            width: area.width,
            theme: theme.key,
            icon_mode: icons.mode,
            rendered,
        });
    }

    let text = &ui.history_preview_cache.as_ref().unwrap().rendered;
    let total_lines = text.lines.len();
    let max_scroll = total_lines.saturating_sub(area.height as usize) as u16;
    ui.metrics.history_preview_max_scroll = max_scroll;
    let scroll = hist.preview_scroll.min(max_scroll);

    let vis = visible_cached_lines(text, scroll, area.height);
    frame.render_widget(Paragraph::new(vis), area);
    render_scrollbar(
        frame,
        popup_area,
        total_lines,
        area.height as usize,
        scroll,
        theme,
        icons,
    );
    ui.hit_map.overlay_scroll = Some(area);
}
