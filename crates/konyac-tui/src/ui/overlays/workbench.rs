use super::{build_card_body_lines, coverage_banner, push_wrapped_kv, saved_sense_lines};
use crate::app::{
    App, CardLoadState, MatchLookupState, RowSaveState, WorkbenchFocus, WorkbenchPageStatus,
    WorkbenchRow,
};
use crate::markdown::wrap_plain_text;
use crate::ui::card::format_heading;
use crate::ui::hints::modal_hints_for;
use crate::ui::icons::IconSet;
use crate::ui::icons_for;
use crate::ui::state::{DetailRenderCache, ListHitArea, UiState};
use crate::ui::theme::Theme;
use crate::ui::truncate_to_width;
use crate::ui::visible_cached_lines;
use crate::ui::widgets::modal::{render_modal_bottom, render_modal_frame};
use crate::ui::widgets::panel::render_scrollbar;
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::Paragraph;
use unicode_width::UnicodeWidthStr;

pub fn render(frame: &mut Frame, area: Rect, app: &App, ui: &mut UiState, theme: &Theme) {
    let icons = icons_for(app);
    let total_cards = app.workbench_cache.as_ref().map_or(0, |w| w.rows.len());
    let saved_cards = app.workbench_cache.as_ref().map_or(0, |w| {
        w.rows
            .iter()
            .filter(|r| matches!(r.save_state, RowSaveState::Saved { .. }))
            .count()
    });
    let selected_cards = app
        .workbench_cache
        .as_ref()
        .map_or(0, |w| w.rows.iter().filter(|r| r.selected).count());
    let skipped = app
        .workbench_cache
        .as_ref()
        .map_or(0, |w| w.skipped_invalid);
    let ready_cards = app.workbench_cache.as_ref().map_or(0, |w| {
        w.rows
            .iter()
            .filter(|r| matches!(r.card_state, CardLoadState::Ready(_)))
            .count()
    });

    let mut title = if ready_cards == total_cards {
        format!(" {}Vocab Workbench ({total_cards})", icons.extract)
    } else {
        format!(
            " {}Vocab Workbench ({ready_cards}/{total_cards} cards)",
            icons.extract
        )
    };
    if saved_cards > 0 {
        title.push_str(&format!(" · {saved_cards} saved"));
    }
    if selected_cards > 0 {
        title.push_str(&format!(" · {selected_cards} sel"));
    }
    if skipped > 0 {
        title.push_str(&format!(" · {skipped} skipped"));
    }
    title.push(' ');

    let (popup, body_all, hint_area) = render_modal_frame(
        frame,
        area,
        90,
        86,
        40,
        12,
        &title,
        theme.accent,
        icons,
        theme,
    );
    ui.hit_map.overlay_rect = Some(popup);

    let wide = body_all.width >= 72;
    ui.metrics.workbench_wide = wide;
    let mut raw_hints = Vec::new();
    if !wide {
        raw_hints.push(("Tab".into(), "Pane"));
    }
    raw_hints.extend(modal_hints_for(app, icons.spinner(app.spinner_tick)));
    render_modal_bottom(frame, app, hint_area, &raw_hints, theme);

    let is_stale = app.is_workbench_stale();
    let body = if is_stale && body_all.height >= 5 {
        let split = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Min(2),
            ])
            .split(body_all);
        let warn_msg = format!(
            "{}Source edited — close workbench and re-translate before extracting new text",
            icons.warn
        );
        frame.render_widget(
            Paragraph::new(Span::styled(
                truncate_to_width(&warn_msg, split[0].width as usize),
                Style::default().fg(theme.warning),
            )),
            split[0],
        );
        split[2]
    } else if is_stale && body_all.height > 3 {
        let split = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(1), Constraint::Min(2)])
            .split(body_all);
        let warn_msg = format!(
            "{}Source edited — close workbench and re-translate before extracting new text",
            icons.warn
        );
        frame.render_widget(
            Paragraph::new(Span::styled(
                truncate_to_width(&warn_msg, split[0].width as usize),
                Style::default().fg(theme.warning),
            )),
            split[0],
        );
        split[1]
    } else {
        body_all
    };

    let Some(wb) = app.workbench_cache.as_ref() else {
        frame.render_widget(Paragraph::new("No active workbench snapshot"), body);
        return;
    };

    if wb.rows.is_empty() {
        match &wb.page_status {
            WorkbenchPageStatus::LoadingInitial | WorkbenchPageStatus::LoadingMore => {
                let spin = icons.spinner(app.spinner_tick);
                frame.render_widget(
                    Paragraph::new(Span::styled(
                        format!("{spin} Extracting vocabulary…"),
                        Style::default().fg(theme.warning),
                    )),
                    body,
                );
            }
            WorkbenchPageStatus::Error(err) => {
                let mut lines: Vec<Line<'static>> = wrap_plain_text(
                    &format!("{}Extraction failed: {err}", icons.err),
                    body.width,
                )
                .into_iter()
                .map(|l| Line::from(Span::styled(l, Style::default().fg(theme.error))))
                .collect();
                lines.push(Line::default());
                lines.push(Line::from(Span::styled(
                    "Press r to retry or a to add a word manually.",
                    Style::default().fg(theme.text_secondary),
                )));
                frame.render_widget(Paragraph::new(lines), body);
            }
            WorkbenchPageStatus::Idle => {
                frame.render_widget(
                    Paragraph::new(Span::styled(
                        "No unfamiliar vocabulary found. Press a to type a manual phrase.",
                        Style::default().fg(theme.text_secondary),
                    )),
                    body,
                );
            }
        }
        return;
    }

    if wide {
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Percentage(38),
                Constraint::Length(3),
                Constraint::Min(1),
            ])
            .split(body);

        render_workbench_list(frame, cols[0], app, ui, theme, icons);
        let sep_lines: Vec<Line<'static>> = (0..cols[1].height)
            .map(|_| {
                Line::from(Span::styled(
                    format!(" {} ", icons.sep),
                    Style::default().fg(theme.divider),
                ))
            })
            .collect();
        frame.render_widget(Paragraph::new(sep_lines), cols[1]);
        render_workbench_detail(frame, cols[2], popup, app, ui, theme, icons);
    } else {
        match wb.narrow_focus {
            WorkbenchFocus::List => render_workbench_list(frame, body, app, ui, theme, icons),
            WorkbenchFocus::Detail => {
                render_workbench_detail(frame, body, popup, app, ui, theme, icons)
            }
        }
    }
}

fn wb_row_badge(
    row: &WorkbenchRow,
    icons: IconSet,
    spinner_tick: usize,
    pending_save_after_load: bool,
    theme: &Theme,
) -> (&'static str, Color) {
    match &row.save_state {
        RowSaveState::Saved { .. } => (icons.saved, theme.success),
        RowSaveState::Saving => (icons.spinner(spinner_tick), theme.warning),
        RowSaveState::Queued => ("…", theme.warning),
        RowSaveState::Failed { .. } => ("!", theme.error),
        RowSaveState::Idle => match &row.card_state {
            CardLoadState::Failed { .. } => ("!", theme.error),
            _ if pending_save_after_load => ("…", theme.warning),
            _ => match &row.match_state {
                MatchLookupState::Covered { .. } => ("IN", theme.success),
                MatchLookupState::InWordbook { .. } => ("+S", theme.warning),
                MatchLookupState::New => ("N", theme.info),
                MatchLookupState::Checking | MatchLookupState::Cancelled => ("·", theme.text_muted),
                MatchLookupState::Unavailable => ("?", theme.text_muted),
            },
        },
    }
}

fn render_workbench_list(
    frame: &mut Frame,
    area: Rect,
    app: &App,
    ui: &mut UiState,
    theme: &Theme,
    icons: IconSet,
) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    let Some(wb) = app.workbench_cache.as_ref() else {
        return;
    };
    let vh = area.height as usize;
    let cursor = if wb.rows.is_empty() {
        0
    } else {
        wb.cursor.min(wb.rows.len() - 1)
    };
    let mut list_scroll = wb.list_scroll;
    if (cursor as u16) < list_scroll {
        list_scroll = cursor as u16;
    } else if cursor as u16 >= list_scroll.saturating_add(area.height) {
        list_scroll = (cursor as u16 + 1).saturating_sub(area.height);
    }

    let pagination = wb.has_more
        || matches!(
            wb.page_status,
            WorkbenchPageStatus::LoadingMore | WorkbenchPageStatus::Error(_)
        );
    let total = wb.rows.len() + usize::from(pagination);
    list_scroll = list_scroll.min(total.saturating_sub(vh) as u16);
    ui.metrics.workbench_list_scroll = list_scroll;
    let top = usize::from(list_scroll);
    let bottom = top + vh;
    let mut lines = Vec::with_capacity(vh.min(total));
    let w = area.width as usize;

    let mut rendered_rows = 0usize;
    for (idx, row) in wb.rows.iter().enumerate().skip(top).take(vh) {
        rendered_rows += 1;
        let is_cur = idx == cursor;
        let check = if row.selected {
            icons.checked
        } else {
            icons.unchecked
        };
        let pending_save = app
            .pending_save_after_load
            .contains_key(&(wb.snapshot.id, row.row_id));
        let (badge, badge_color) = wb_row_badge(row, icons, app.spinner_tick, pending_save, theme);
        let mark = if is_cur {
            if icons.mode == crate::config::IconMode::Ascii {
                icons.caret
            } else {
                crate::ui::widgets::tabs::bar_glyph(icons)
            }
        } else {
            " "
        };
        let mark_str = format!("{mark} ");
        let prefix = format!("{mark_str}{check}");
        let suffix = format!(" [{badge}]");
        let mid_budget = w.saturating_sub(prefix.width() + suffix.width());
        let label_raw = format!("{} · {}", row.lemma, row.preview_gloss);
        let label = truncate_to_width(&label_raw, mid_budget);
        let pad = w.saturating_sub(prefix.width() + label.width() + suffix.width());

        let (mark_style, base_style) = if is_cur {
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
        let badge_style = if is_cur {
            Style::default()
                .fg(badge_color)
                .bg(theme.selection_bg)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(badge_color)
        };
        lines.push(Line::from(vec![
            Span::styled(mark_str, mark_style),
            Span::styled(check.to_string(), base_style),
            Span::styled(label, base_style),
            Span::styled(" ".repeat(pad), base_style),
            Span::styled(suffix, badge_style),
        ]));
    }

    if pagination && (top..bottom).contains(&wb.rows.len()) {
        match &wb.page_status {
            WorkbenchPageStatus::LoadingMore => {
                lines.push(Line::from(Span::styled(
                    format!(
                        "  {} Extracting more entries…",
                        icons.spinner(app.spinner_tick)
                    ),
                    Style::default().fg(theme.warning),
                )));
            }
            WorkbenchPageStatus::Error(_) => {
                lines.push(Line::from(Span::styled(
                    "  ! Page load failed — press r to retry",
                    Style::default().fg(theme.error),
                )));
            }
            _ if wb.has_more => {
                lines.push(Line::from(Span::styled(
                    "  + Press n to load more words",
                    Style::default().fg(theme.accent),
                )));
            }
            _ => {}
        }
    }
    frame.render_widget(Paragraph::new(lines), area);
    ui.hit_map.overlay_list = Some(ListHitArea {
        rect: area,
        first_row: top,
        row_count: rendered_rows,
    });
}

fn build_workbench_detail_text(
    app: &App,
    row: &WorkbenchRow,
    width: u16,
    theme: &Theme,
    icons: IconSet,
    pending_save: bool,
) -> Text<'static> {
    let CardLoadState::Ready(card) = &row.card_state else {
        let mut lines = format_heading(
            &row.lemma,
            "",
            &format!("{} · {} · {}", row.source_lang, row.kind.as_str(), row.cefr),
            width,
            theme,
        );
        lines.push(Line::default());
        push_wrapped_kv(&mut lines, "Gloss: ", &row.preview_gloss, width, theme);
        lines.push(Line::default());
        let (status, color, retry) = match &row.card_state {
            CardLoadState::Idle => ("Queued to load…".into(), theme.text_muted, false),
            CardLoadState::Loading { .. } => {
                ("@ Loading vocabulary card…".into(), theme.warning, false)
            }
            CardLoadState::Failed { error } => (
                format!("{}Card load failed: {error}", icons.err),
                theme.error,
                true,
            ),
            CardLoadState::Ready(_) => unreachable!(),
        };
        lines.extend(
            wrap_plain_text(&status, width)
                .into_iter()
                .map(|line| Line::from(Span::styled(line, Style::default().fg(color)))),
        );
        if retry {
            lines.extend(
                wrap_plain_text("Press r to retry.", width)
                    .into_iter()
                    .map(Line::from),
            );
        }
        if pending_save {
            lines.extend(
                wrap_plain_text("Queued to save as soon as card loads…", width)
                    .into_iter()
                    .map(|line| Line::from(Span::styled(line, Style::default().fg(theme.warning)))),
            );
        }
        return Text::from(lines);
    };

    let save_key = app.config.keybindings.card_preview.save;
    let status_line = match &row.match_state {
        MatchLookupState::Covered { status } => coverage_banner(status, true, None, theme),
        MatchLookupState::InWordbook { status, .. } => {
            coverage_banner(status, false, Some(&save_key.to_string()), theme)
        }
        _ if !app.vocabd_writable => Line::from(Span::styled(
            format!(
                "{} konyac-vocabd offline/blocked (save disabled)",
                icons.offline
            ),
            Style::default().fg(theme.text_muted),
        )),
        MatchLookupState::New => Line::from(Span::styled(
            format!("{} New wordbook entry", icons.new_entry),
            Style::default().fg(theme.success),
        )),
        MatchLookupState::Checking | MatchLookupState::Cancelled => Line::from(Span::styled(
            "Checking wordbook status…",
            Style::default().fg(theme.text_muted),
        )),
        MatchLookupState::Unavailable => Line::from(Span::styled(
            "? Wordbook status unavailable (daemon match failed)",
            Style::default().fg(theme.warning),
        )),
    };

    let mut footer_lines = if matches!(row.match_state, MatchLookupState::InWordbook { .. })
        || matches!(row.save_state, RowSaveState::Saved { .. })
    {
        saved_sense_lines(&row.existing_senses, width, theme)
    } else {
        Vec::new()
    };
    match &row.save_state {
        RowSaveState::Idle => {}
        RowSaveState::Queued => {
            footer_lines.push(Line::from(Span::styled(
                "Queued to save…",
                Style::default().fg(theme.warning),
            )));
        }
        RowSaveState::Saving => {
            footer_lines.push(Line::from(Span::styled(
                "Saving to konyac-vocabd…",
                Style::default().fg(theme.warning),
            )));
        }
        RowSaveState::Saved { merged, status } => {
            let verb = if *merged { "Merged" } else { "Saved" };
            footer_lines.push(Line::from(Span::styled(
                format!("{} {verb} as {status}", icons.saved),
                Style::default().fg(theme.success),
            )));
        }
        RowSaveState::Failed { error, .. } => {
            for l in wrap_plain_text(
                &format!("Save failed: {error} — press [{save_key}] to retry"),
                width,
            ) {
                footer_lines.push(Line::from(Span::styled(
                    l,
                    Style::default().fg(theme.error),
                )));
            }
        }
    }
    build_card_body_lines(
        card,
        &row.source_lang,
        status_line,
        footer_lines,
        width,
        theme,
    )
}

fn render_workbench_detail(
    frame: &mut Frame,
    area: Rect,
    popup_card_area: Rect,
    app: &App,
    ui: &mut UiState,
    theme: &Theme,
    icons: IconSet,
) {
    ui.metrics.workbench_detail_viewport_height = area.height;
    if area.width == 0 || area.height == 0 {
        return;
    }
    let Some(ref wb) = app.workbench_cache else {
        return;
    };
    let Some(row) = wb.rows.get(wb.cursor) else {
        return;
    };
    let pending_save = app
        .pending_save_after_load
        .contains_key(&(wb.snapshot.id, row.row_id));
    let load_status = match &row.card_state {
        CardLoadState::Idle | CardLoadState::Ready(_) => "",
        CardLoadState::Loading { .. } => "",
        CardLoadState::Failed { error } => error.as_str(),
    };
    let cache_key = format!(
        "{}:{}:{}:{:?}:{:?}:{:?}:{pending_save}:{load_status}",
        wb.snapshot.id,
        row.row_id,
        app.vocabd_writable,
        row.match_state,
        std::mem::discriminant(&row.save_state),
        std::mem::discriminant(&row.card_state),
    );
    let detail_scroll = wb.detail_scroll;

    let needs_rebuild = !matches!(
        &ui.workbench_detail_cache,
        Some(c)
            if c.rev == app.workbench_rev
                && c.key == cache_key
                && c.width == area.width
                && c.theme == theme.key
                && c.icon_mode == icons.mode
    );
    if needs_rebuild {
        let rendered =
            build_workbench_detail_text(app, row, area.width, theme, icons, pending_save);
        ui.workbench_detail_cache = Some(DetailRenderCache {
            key: cache_key,
            rev: app.workbench_rev,
            width: area.width,
            theme: theme.key,
            icon_mode: icons.mode,
            rendered,
        });
    }

    let text = &ui.workbench_detail_cache.as_ref().unwrap().rendered;
    let total_lines = text.lines.len();
    let max_scroll = total_lines.saturating_sub(area.height as usize) as u16;
    ui.metrics.workbench_detail_max_scroll = max_scroll;
    let eff = detail_scroll.min(max_scroll);
    let mut vis = visible_cached_lines(text, eff, area.height);

    if matches!(row.card_state, CardLoadState::Loading { .. }) {
        for line in &mut vis {
            if let Some(span) = line.spans.first_mut()
                && span.style.fg == Some(theme.warning)
                && let Some(tail) = span.content.strip_prefix('@')
            {
                span.content = format!("{}{tail}", icons.spinner(app.spinner_tick)).into();
                break;
            }
        }
    }
    frame.render_widget(Paragraph::new(vis), area);
    render_scrollbar(
        frame,
        popup_card_area,
        total_lines,
        area.height as usize,
        eff,
        theme,
        icons,
    );
    ui.hit_map.overlay_scroll = Some(area);
}
