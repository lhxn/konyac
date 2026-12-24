use crate::app::{App, Mode, Overlay, RowSaveState, StreamState, WorkbenchPageStatus};
use crate::editor_layout::WrappedEditorLayout;
use crate::markdown::wrap_plain_text;
use crate::ui::state::{EditorLayoutCache, UiState};
use crate::ui::theme::Theme;
use crate::ui::widgets::empty::render_empty_state;
use crate::ui::widgets::panel::{
    card_block, card_h_pad, pad_card_inner, pad_card_inner_v, panel_title, render_divider,
    render_scrollbar,
};
use crate::ui::{anchored_viewport_skip, icons_for, visible_cached_lines};
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Position, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::Paragraph;

fn ensure_source_layout<'a>(app: &App, ui: &'a mut UiState, width: u16) -> &'a WrappedEditorLayout {
    let invalid = !matches!(
        &ui.source_editor_cache,
        Some(c) if c.width == width && c.revision == app.source_gen
    );
    if invalid {
        ui.source_editor_cache = Some(EditorLayoutCache {
            width,
            revision: app.source_gen,
            layout: WrappedEditorLayout::build(&app.source_text, width),
        });
    }
    &ui.source_editor_cache.as_ref().unwrap().layout
}

fn ensure_translation_markdown<'a>(
    app: &App,
    ui: &'a mut UiState,
    width: u16,
    theme: &Theme,
) -> &'a Text<'static> {
    let expected_key = (app.translation_rev, theme.key);
    if ui.translation_md_key != Some(expected_key) {
        ui.translation_md_cache = Default::default();
        ui.translation_md_key = Some(expected_key);
    }
    ui.translation_md_cache
        .update_and_render(&app.translation_text, width, theme.accent)
}

pub fn render_translate(frame: &mut Frame, area: Rect, app: &App, ui: &mut UiState, theme: &Theme) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    if area.width >= 90 {
        render_translate_horizontal(frame, area, app, ui, theme);
    } else {
        render_translate_vertical(frame, area, app, ui, theme);
    }
}

fn render_translate_horizontal(
    frame: &mut Frame,
    area: Rect,
    app: &App,
    ui: &mut UiState,
    theme: &Theme,
) {
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .spacing(1)
        .constraints([Constraint::Percentage(42), Constraint::Percentage(58)])
        .split(area);

    let in_focused = app.mode == Mode::Insert && app.overlay.is_none();
    let res_focused = app.mode == Mode::Normal && app.overlay.is_none();

    ui.hit_map.translate_source = Some(cols[0]);
    ui.hit_map.translate_output = Some(cols[1]);

    render_source_card(frame, cols[0], app, ui, in_focused, theme);
    render_output_card(frame, cols[1], app, ui, res_focused, theme);
}

fn render_translate_vertical(
    frame: &mut Frame,
    area: Rect,
    app: &App,
    ui: &mut UiState,
    theme: &Theme,
) {
    let in_focused = app.mode == Mode::Insert && app.overlay.is_none();
    let res_focused = app.mode == Mode::Normal && app.overlay.is_none();

    let card_inner_w = area.width.saturating_sub(2);
    let h_pad = card_h_pad(card_inner_w);
    let inner_w = card_inner_w.saturating_sub(h_pad * 2).max(1);
    ui.metrics.input_inner_width = inner_w;
    let desired_rows = ensure_source_layout(app, ui, inner_w)
        .visual_rows()
        .clamp(1, 5) as u16;
    let v_pad_total: u16 = if area.height >= 14 { 2 } else { 0 };
    let source_card_h = (desired_rows + 2 + v_pad_total).min(area.height.saturating_sub(4).max(3));

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(source_card_h), Constraint::Min(3)])
        .split(area);

    ui.hit_map.translate_source = Some(chunks[0]);
    ui.hit_map.translate_output = Some(chunks[1]);

    render_source_card(frame, chunks[0], app, ui, in_focused, theme);
    render_output_card(frame, chunks[1], app, ui, res_focused, theme);
}

fn render_source_card(
    frame: &mut Frame,
    area: Rect,
    app: &App,
    ui: &mut UiState,
    focused: bool,
    theme: &Theme,
) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    let icons = icons_for(app);
    let inner_w = area.width.saturating_sub(2);
    let width = inner_w.saturating_sub(card_h_pad(inner_w) * 2).max(1);
    ui.metrics.input_inner_width = width;
    let cursor = app.source_cursor;
    let empty = app.source_text.is_empty();
    let char_count = {
        let layout = ensure_source_layout(app, ui, width);
        layout.grapheme_count()
    };
    let badge = if char_count == 0 {
        None
    } else {
        Some(format!("{char_count}c"))
    };
    let title = panel_title(
        icons.source,
        "Source",
        badge.as_deref().map(|b| (b, theme.text_muted)),
        focused,
        theme,
    );
    let block = card_block(title, focused, theme, icons);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let layout = &ui.source_editor_cache.as_ref().unwrap().layout;
    let text_area = pad_card_inner(inner);
    let skip = render_source_editor(
        frame,
        text_area,
        layout,
        cursor,
        app.source_scroll,
        empty,
        focused,
        theme,
    );
    ui.metrics.source_max_scroll = layout
        .visual_rows()
        .saturating_sub(text_area.height as usize) as u16;
    if !empty {
        render_scrollbar(
            frame,
            area,
            layout.visual_rows(),
            text_area.height as usize,
            skip as u16,
            theme,
            icons,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn render_source_editor(
    frame: &mut Frame,
    text_area: Rect,
    layout: &WrappedEditorLayout,
    cursor: usize,
    scroll: u16,
    empty: bool,
    focused: bool,
    theme: &Theme,
) -> usize {
    if text_area.width == 0 || text_area.height == 0 {
        return 0;
    }
    let (cursor_row, cursor_col) = if focused {
        layout.cursor_pos(cursor)
    } else {
        (0, 0)
    };
    let mut skip = 0usize;
    if empty {
        let placeholder = if focused {
            "Type text to translate..."
        } else {
            "Enter insert mode to edit source..."
        };
        frame.render_widget(
            Paragraph::new(Span::styled(
                placeholder,
                Style::default().fg(theme.text_muted),
            )),
            text_area,
        );
    } else {
        let visible = text_area.height as usize;
        let max_skip = layout.visual_rows().saturating_sub(visible);
        skip = if focused {
            anchored_viewport_skip(layout.visual_rows(), visible, cursor_row, true)
        } else {
            usize::from(scroll).min(max_skip)
        };
        let lines: Vec<Line> = layout
            .lines()
            .iter()
            .skip(skip)
            .take(visible)
            .map(|line| Line::from(line.as_str()))
            .collect();
        frame.render_widget(Paragraph::new(lines), text_area);
    }

    if focused {
        let visible_row = cursor_row.saturating_sub(skip);
        if visible_row < text_area.height as usize {
            let cx =
                text_area.x + cursor_col.min(text_area.width.saturating_sub(1) as usize) as u16;
            let cy = text_area.y + visible_row as u16;
            frame.set_cursor_position(Position { x: cx, y: cy });
        }
    }
    skip
}

fn output_card_title(app: &App, focused: bool, theme: &Theme) -> Line<'static> {
    let icons = icons_for(app);
    let (status_text, status_color) = match &app.translation_stream {
        StreamState::Streaming { .. } => (
            format!("{} Streaming", icons.spinner(app.spinner_tick)),
            theme.warning,
        ),
        StreamState::Cancelled => ("Cancelled".to_string(), theme.text_muted),
        StreamState::Untranslatable(_) => {
            (format!("{}Unable to translate", icons.warn), theme.warning)
        }
        StreamState::Error(_) => (format!("{}Error", icons.err), theme.error),
        StreamState::Done | StreamState::Idle => (String::new(), theme.text_muted),
    };
    let mut spans = vec![Span::styled(
        format!(" {}Result", icons.output),
        theme.title_style(focused),
    )];
    let target_lang = app.effective_target_lang();
    if !app.translation_text.is_empty() && app.translated_target_lang != target_lang {
        spans.push(Span::styled(
            format!(
                " · {} {} {target_lang}",
                app.translated_target_lang, icons.arrow
            ),
            Style::default().fg(theme.text_muted),
        ));
    }
    if !status_text.is_empty() {
        spans.push(Span::styled(" · ", Style::default().fg(theme.text_muted)));
        spans.push(Span::styled(
            format!("{status_text} "),
            Style::default().fg(status_color),
        ));
    } else {
        spans.push(Span::raw(" "));
    }
    Line::from(spans)
}

fn render_output_card(
    frame: &mut Frame,
    area: Rect,
    app: &App,
    ui: &mut UiState,
    focused: bool,
    theme: &Theme,
) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    let icons = icons_for(app);
    let block = card_block(
        output_card_title(app, focused, theme),
        focused,
        theme,
        icons,
    );
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let show_wb_bar = app.workbench_cache.is_some()
        && !matches!(app.overlay, Some(Overlay::VocabWorkbench))
        && !matches!(app.translation_stream, StreamState::Untranslatable(_));
    let padded = pad_card_inner_v(inner, !show_wb_bar);
    if padded.width == 0 || padded.height == 0 {
        return;
    }
    let (out_area, wb_div, wb_area) = if show_wb_bar {
        if padded.height >= 3 {
            let [out, div, wb] = Layout::default()
                .direction(Direction::Vertical)
                .constraints([
                    Constraint::Min(1),
                    Constraint::Length(1),
                    Constraint::Length(1),
                ])
                .areas(padded);
            (out, Some(div), Some(wb))
        } else {
            let [out, wb] = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Min(1), Constraint::Length(1)])
                .areas(padded);
            (out, None, Some(wb))
        }
    } else {
        (padded, None, None)
    };
    ui.metrics.output_viewport_height = out_area.height.max(1);
    if let StreamState::Untranslatable(reason) = &app.translation_stream {
        let yellow = Style::default().fg(theme.warning);
        let mut lines: Vec<Line<'static>> = wrap_plain_text(reason, out_area.width)
            .into_iter()
            .map(|line| Line::styled(line, yellow))
            .collect();
        lines.push(Line::default());
        lines.push(Line::styled(
            "Edit source text to try again.",
            Style::default().fg(theme.text_muted),
        ));

        let max_scroll = lines.len().saturating_sub(out_area.height as usize) as u16;
        ui.metrics.output_max_scroll = max_scroll;
        let eff_scroll = app.output_scroll.min(max_scroll);
        frame.render_widget(Paragraph::new(lines).scroll((eff_scroll, 0)), out_area);
    } else if app.translation_text.is_empty() {
        if let StreamState::Error(e) = &app.translation_stream {
            let lines: Vec<Line<'static>> = wrap_plain_text(e, out_area.width)
                .into_iter()
                .map(|line| Line::styled(line, Style::default().fg(theme.error)))
                .collect();
            let max_scroll = lines.len().saturating_sub(out_area.height as usize) as u16;
            ui.metrics.output_max_scroll = max_scroll;
            let eff_scroll = app.output_scroll.min(max_scroll);
            frame.render_widget(Paragraph::new(lines).scroll((eff_scroll, 0)), out_area);
        } else {
            ui.metrics.output_max_scroll = 0;
            let hint = match &app.translation_stream {
                StreamState::Streaming { .. } => "Waiting for translation stream...",
                _ => "Translation result will appear here.",
            };
            render_empty_state(frame, out_area, hint.into(), theme.text_muted);
        }
    } else {
        let scroll = app.output_scroll;
        let (total_lines, max_scroll, eff_scroll, visible_lines) = {
            let md = ensure_translation_markdown(app, ui, out_area.width, theme);
            let total = md.lines.len();
            let max_s = total.saturating_sub(out_area.height as usize) as u16;
            let eff = scroll.min(max_s);
            let vis = visible_cached_lines(md, eff, out_area.height);
            (total, max_s, eff, vis)
        };
        ui.metrics.output_max_scroll = max_scroll;
        frame.render_widget(Paragraph::new(visible_lines), out_area);
        render_scrollbar(
            frame,
            area,
            total_lines,
            out_area.height as usize,
            eff_scroll,
            theme,
            icons,
        );
    }

    if let Some(div_area) = wb_div {
        render_divider(frame, div_area, theme, icons);
    }
    if let Some(wb_area) = wb_area {
        ui.hit_map.translate_workbench_strip = Some(wb_area);
        render_workbench_strip(frame, wb_area, app, theme);
    }
}

fn render_workbench_strip(frame: &mut Frame, area: Rect, app: &App, theme: &Theme) {
    use unicode_width::UnicodeWidthStr;
    let Some(ref wb) = app.workbench_cache else {
        return;
    };
    let icons = icons_for(app);
    let total = wb.rows.len();
    let saved = wb
        .rows
        .iter()
        .filter(|r| matches!(r.save_state, RowSaveState::Saved { .. }))
        .count();

    let status_text = match &wb.page_status {
        WorkbenchPageStatus::LoadingInitial => {
            format!("{} Extracting vocabulary…", icons.spinner(app.spinner_tick))
        }
        WorkbenchPageStatus::LoadingMore => format!(
            "{}{} entries ({} saved) · {} loading more…",
            icons.extract,
            total,
            saved,
            icons.spinner(app.spinner_tick)
        ),
        WorkbenchPageStatus::Error(_) => {
            format!("{}{total} entries · extraction error", icons.extract)
        }
        WorkbenchPageStatus::Idle => {
            if saved > 0 {
                format!("{}{total} entries · {saved} saved", icons.extract)
            } else {
                format!("{}{total} vocabulary entries", icons.extract)
            }
        }
    };
    let color = if app.is_workbench_stale() {
        theme.text_muted
    } else {
        theme.accent
    };
    let key_str = app
        .config
        .keybindings
        .translate_normal
        .extract_vocab
        .to_string();
    let cue_w = key_str.width() + " Open".width();
    let avail = usize::from(area.width);
    if status_text.width() + 2 + cue_w <= avail {
        let gap = avail - status_text.width() - cue_w;
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(status_text, Style::default().fg(color)),
                Span::raw(" ".repeat(gap)),
                Span::styled(key_str, theme.keycap_style(false)),
                Span::styled(" Open", theme.keycap_label_style(false)),
            ])),
            area,
        );
    } else {
        frame.render_widget(
            Paragraph::new(Span::styled(
                crate::ui::truncate_to_width(&status_text, avail),
                Style::default().fg(color),
            )),
            area,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::{Cli, InitialCapture};
    use crate::config::{IconMode, TuiConfig};
    use clap::Parser;

    #[test]
    fn rejected_translation_renders_warning_and_blocks_side_effects() {
        use crate::app::{Action, AppEvent, ToastKind, View};
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        use ratatui::style::Color;
        use ratatui::{Terminal, backend::TestBackend};

        let cli = Cli::parse_from(["konyac-tui"]);
        for (source, response, reason) in [
            ("💬...؟", None, "Input contains only symbols or punctuation"),
            ("text", Some(""), "No recognizable language"),
            (
                "text",
                Some("No translatable content"),
                "No translatable content",
            ),
            ("text", Some(" "), "Input cannot be translated."),
        ] {
            let mut app = App::new(&cli, TuiConfig::default(), InitialCapture::default());
            let mut ui_state = UiState::default();
            app.config.auto_extract = true;
            app.config.icons = IconMode::Ascii;
            app.source_text = source.into();
            let actions = app.trigger_translation();
            if let Some(response) = response {
                let [Action::StartTranslate { job_id, .. }] = actions.as_slice() else {
                    panic!("expected a translation request");
                };
                let job_id = *job_id;
                let actions = if response.is_empty() {
                    app.handle_app_event(AppEvent::TranslateChunk {
                        job_id,
                        chunk: "partial".into(),
                    });
                    app.handle_app_event(AppEvent::TranslateUntranslatable {
                        job_id,
                        message: reason.into(),
                    })
                } else {
                    for chunk in ["  [[KONYAC_", "UNTRANSLATABLE]]", "\n", response] {
                        app.handle_app_event(AppEvent::TranslateChunk {
                            job_id,
                            chunk: chunk.into(),
                        });
                    }
                    assert!(app.translation_text.is_empty());
                    app.handle_app_event(AppEvent::TranslateDone { job_id })
                };
                assert!(actions.is_empty());
                assert!(
                    app.handle_app_event(AppEvent::TranslateDone { job_id })
                        .is_empty()
                );
            } else {
                assert!(actions.is_empty());
            }

            assert_eq!(app.mode, Mode::Normal);
            assert!(
                matches!(&app.translation_stream, StreamState::Untranslatable(message) if message.starts_with(reason))
            );
            assert!(app.history.is_empty());
            assert!(app.translation_text.is_empty());
            assert!(app.latest_snapshot.is_none());
            assert!(app.workbench_cache.is_none());

            let mut terminal = Terminal::new(TestBackend::new(140, 24)).unwrap();
            terminal
                .draw(|frame| crate::ui::render(frame, &app, &mut ui_state))
                .unwrap();
            app.sync_ui_metrics(&ui_state.metrics);
            let buffer = terminal.backend().buffer();
            let rows: Vec<String> = buffer
                .content()
                .chunks(140)
                .map(|row| row.iter().map(|cell| cell.symbol()).collect())
                .collect();
            for (label, color) in [
                ("Unable to translate", Color::LightYellow),
                (reason, Color::LightYellow),
                ("Edit source text to try again.", Color::DarkGray),
            ] {
                let (y, x) = rows
                    .iter()
                    .enumerate()
                    .find_map(|(y, row)| row.find(label).map(|x| (y, row[..x].chars().count())))
                    .unwrap_or_else(|| panic!("missing {label:?}"));
                assert_eq!(buffer[(x as u16, y as u16)].fg, color);
            }
            let title_count: usize = rows
                .iter()
                .map(|r| r.matches("Unable to translate").count())
                .sum();
            assert_eq!(title_count, 1);
            assert!(
                !rows.join("\n").contains("vocabulary"),
                "must not render vocab workbench strip"
            );

            assert!(
                app.handle_key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::NONE))
                    .is_empty()
            );
            assert_eq!(app.view, View::Translate);
            assert!(matches!(
                app.active_toast()
                    .map(|toast| (toast.kind, toast.text.as_str())),
                Some((ToastKind::Warning, _))
            ));
        }
    }
}
