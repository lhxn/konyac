use super::{coverage_banner, saved_sense_lines};
use crate::app::{
    App, CardPreviewState, SaveState, SaveTarget, TipAttachTarget, TipEditField,
    TipPreviewEditState, TipPreviewState,
};
use crate::editor_layout::WrappedEditorLayout;
use crate::markdown::{render_markdown, wrap_plain_text, wrap_spans};
use crate::schemas::TipKind;
use crate::ui::anchored_viewport_skip;
use crate::ui::card::{card_content, card_heading};
use crate::ui::hints::modal_hints_for;
use crate::ui::icons::IconSet;
use crate::ui::icons_for;
use crate::ui::state::{ListHitArea, PreviewBodyCache, UiState};
use crate::ui::theme::Theme;
use crate::ui::truncate_to_width;
use crate::ui::visible_cached_lines;
use crate::ui::widgets::input::render_single_line_input;
use crate::ui::widgets::modal::{render_modal_bottom, render_modal_frame};
use crate::ui::widgets::panel::render_scrollbar;
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::Paragraph;

fn ensure_preview_body<'a>(
    ui: &'a mut UiState,
    preview_id: u64,
    rev: u64,
    width: u16,
    theme: &Theme,
    icon_mode: crate::config::IconMode,
    build: impl FnOnce() -> (Vec<Line<'static>>, Text<'static>),
) -> &'a PreviewBodyCache {
    let invalid = ui.preview_body_cache.as_ref().is_none_or(|cache| {
        (
            cache.preview_id,
            cache.rev,
            cache.width,
            cache.theme,
            cache.icon_mode,
        ) != (preview_id, rev, width, theme.key, icon_mode)
    });
    if invalid {
        let (heading, rendered) = build();
        ui.preview_body_cache = Some(PreviewBodyCache {
            heading,
            preview_id,
            rev,
            width,
            theme: theme.key,
            icon_mode,
            rendered,
        });
    }
    ui.preview_body_cache.as_ref().unwrap()
}

pub fn render_card_preview(
    frame: &mut Frame,
    area: Rect,
    state: &CardPreviewState,
    app: &App,
    ui: &mut UiState,
    theme: &Theme,
) {
    let icons = icons_for(app);
    let (popup, body, hint_area) = render_modal_frame(
        frame,
        area,
        78,
        80,
        38,
        10,
        &format!(" {}Card Preview ", icons.card),
        theme.accent,
        icons,
    );
    ui.metrics.card_preview_viewport_height = body.height;
    let save_key = app.config.keybindings.card_preview.save.to_string();
    let mast_key = app
        .config
        .keybindings
        .card_preview
        .save_mastered
        .to_string();
    let esc_key = app.config.keybindings.global.back.to_string();

    match state {
        CardPreviewState::Loading { expression, .. } => {
            let hints = modal_hints_for(app, icons.spinner(app.spinner_tick));
            render_modal_bottom(frame, app, hint_area, &hints, theme);
            frame.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::styled(
                        format!("{} Generating card for ", icons.spinner(app.spinner_tick)),
                        Style::default().fg(theme.text_secondary),
                    ),
                    Span::styled(
                        expression.clone(),
                        Style::default()
                            .fg(theme.accent)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::raw("…"),
                ])),
                body,
            );
        }
        CardPreviewState::Error { error, .. } => {
            let hints = modal_hints_for(app, icons.spinner(app.spinner_tick));
            render_modal_bottom(frame, app, hint_area, &hints, theme);
            let lines: Vec<Line> = wrap_plain_text(&format!("Preview failed: {error}"), body.width)
                .into_iter()
                .map(|l| Line::from(Span::styled(l, Style::default().fg(theme.error))))
                .collect();
            frame.render_widget(Paragraph::new(lines), body);
        }
        CardPreviewState::Ready {
            preview_id,
            source_lang,
            card,
            existing_matches,
            existing_senses,
            matched_sense_id,
            scroll,
            save_state,
            ..
        } => {
            let covered = matched_sense_id.is_some();
            let saving = matches!(save_state, SaveState::Saving { .. });
            let can_save = app.vocabd_writable && !covered && !saving;
            let status_line = if let Some(hit) = existing_matches.first() {
                coverage_banner(
                    &hit.status,
                    covered,
                    can_save.then_some(save_key.as_str()),
                    theme,
                )
            } else if !app.vocabd_writable {
                Line::from(Span::styled(
                    format!(
                        "{} konyac-vocabd offline/blocked (preview-only; save disabled)",
                        icons.offline
                    ),
                    Style::default().fg(theme.text_muted),
                ))
            } else {
                Line::from(Span::styled(
                    format!("{} New wordbook entry", icons.new_entry),
                    Style::default().fg(theme.success),
                ))
            };

            let mut footer_lines = Vec::new();
            match save_state {
                SaveState::Idle => {}
                SaveState::Saving { .. } => {
                    footer_lines.push(Line::from(Span::styled(
                        format!(
                            "{} Saving to konyac-vocabd…",
                            icons.spinner(app.spinner_tick)
                        ),
                        Style::default().fg(theme.warning),
                    )));
                }
                SaveState::Failed { error, .. } => {
                    let mut msg = format!("Save failed: {error}");
                    if can_save {
                        msg.push_str(&format!(" — press {save_key} to retry"));
                    }
                    for l in wrap_plain_text(&msg, body.width) {
                        footer_lines.push(Line::from(Span::styled(
                            l,
                            Style::default().fg(theme.error),
                        )));
                    }
                }
            }

            let has_saved_senses = !covered && !existing_senses.is_empty();
            let status = wrap_spans(status_line.spans, body.width.max(1) as usize, "");
            let footer_gap = !has_saved_senses && !footer_lines.is_empty();
            let cache =
                ensure_preview_body(ui, *preview_id, 0, body.width, theme, icons.mode, || {
                    let heading = card_heading(card, source_lang, body.width, theme);
                    let mut lines = card_content(card, body.width, theme);
                    if has_saved_senses {
                        lines.push(Line::default());
                        lines.extend(saved_sense_lines(existing_senses, body.width, theme));
                    }
                    (heading, Text::from(lines))
                });
            let total_lines = cache.heading.len()
                + status.len()
                + cache.rendered.lines.len()
                + footer_lines.len()
                + usize::from(footer_gap);
            let scrollable = total_lines > body.height as usize;
            let mut hints: Vec<(String, &'static str)> = Vec::new();
            if can_save {
                hints.push((save_key, "Save"));
                hints.push((mast_key, "Mastered"));
            }
            if scrollable {
                hints.push(("↑/↓".into(), "Scroll"));
            }
            if !saving {
                hints.push((esc_key, "Close"));
            }

            let max_scroll = total_lines.saturating_sub(body.height as usize) as u16;
            let eff_scroll = (*scroll).min(max_scroll);
            let visible: Vec<Line<'static>> = cache
                .heading
                .iter()
                .cloned()
                .chain(status)
                .chain(cache.rendered.lines.iter().cloned())
                .chain(footer_gap.then(Line::default))
                .chain(footer_lines)
                .skip(usize::from(eff_scroll))
                .take(usize::from(body.height))
                .collect();

            render_modal_bottom(frame, app, hint_area, &hints, theme);
            frame.render_widget(Paragraph::new(visible), body);
            render_scrollbar(
                frame,
                popup,
                total_lines,
                body.height as usize,
                eff_scroll,
                theme,
                icons,
            );
            ui.hit_map.overlay_scroll = Some(body);
        }
    }
}

pub fn render_tip_preview(
    frame: &mut Frame,
    area: Rect,
    state: &TipPreviewState,
    app: &App,
    ui: &mut UiState,
    theme: &Theme,
) {
    let icons = icons_for(app);
    let is_editing = matches!(
        state,
        TipPreviewState::Ready {
            editing: Some(_),
            ..
        }
    );
    let modal_title = if is_editing {
        format!(" {}Edit Tip ", icons.tip)
    } else {
        format!(" {}Tip Preview ", icons.tip)
    };
    let (_popup, body, hint_area) = render_modal_frame(
        frame,
        area,
        76,
        78,
        38,
        10,
        &modal_title,
        theme.accent,
        icons,
    );
    let save_key = app.config.keybindings.tip_preview.save.to_string();
    let esc_key = app.config.keybindings.global.back.to_string();

    ui.metrics.tip_preview_viewport_height = body.height;
    match state {
        TipPreviewState::Loading { .. } => {
            let hints = modal_hints_for(app, icons.spinner(app.spinner_tick));
            render_modal_bottom(frame, app, hint_area, &hints, theme);
            frame.render_widget(
                Paragraph::new(format!(
                    "{} Distilling tip from follow-up reply…",
                    icons.spinner(app.spinner_tick)
                ))
                .style(Style::default().fg(theme.text_secondary)),
                body,
            );
        }
        TipPreviewState::Error { error, .. } => {
            let hints = modal_hints_for(app, icons.spinner(app.spinner_tick));
            render_modal_bottom(frame, app, hint_area, &hints, theme);
            let lines: Vec<Line> =
                wrap_plain_text(&format!("Tip distillation failed: {error}"), body.width)
                    .into_iter()
                    .map(|l| Line::from(Span::styled(l, Style::default().fg(theme.error))))
                    .collect();
            frame.render_widget(Paragraph::new(lines), body);
        }
        TipPreviewState::Ready {
            preview_id,
            tip,
            targets,
            selected_target,
            scroll,
            edit_rev,
            editing,
            save_state,
            ..
        } => {
            if let Some(edit) = editing {
                let hints = modal_hints_for(app, icons.spinner(app.spinner_tick));
                render_modal_bottom(frame, app, hint_area, &hints, theme);
                render_tip_edit_form(frame, body, edit, ui, theme, icons);
                return;
            }
            let (tip_area, target_area) = if body.height >= 7 {
                let target_rows = (targets.len() + 3)
                    .clamp(4, 10)
                    .min((body.height as usize).saturating_sub(3).max(2))
                    as u16;
                let split = Layout::default()
                    .direction(Direction::Vertical)
                    .constraints([
                        Constraint::Min(2),
                        Constraint::Length(1),
                        Constraint::Length(target_rows),
                    ])
                    .split(body);
                (split[0], split[2])
            } else {
                let target_rows = (targets.len() + 3)
                    .clamp(4, 10)
                    .min((body.height as usize).saturating_sub(2).max(2))
                    as u16;
                let split = Layout::default()
                    .direction(Direction::Vertical)
                    .constraints([Constraint::Min(2), Constraint::Length(target_rows)])
                    .split(body);
                (split[0], split[1])
            };

            ui.metrics.tip_preview_viewport_height = tip_area.height;
            let cache = ensure_preview_body(
                ui,
                *preview_id,
                *edit_rev,
                tip_area.width,
                theme,
                icons.mode,
                || {
                    let mut tip_lines: Vec<Line<'static>> = Vec::new();
                    let header = format!(
                        "[{}] {}",
                        tip.kind.as_str(),
                        if tip.title.is_empty() {
                            "(untitled tip)"
                        } else {
                            tip.title.as_str()
                        }
                    );
                    for l in wrap_plain_text(&header, tip_area.width) {
                        tip_lines.push(Line::from(Span::styled(
                            l,
                            Style::default()
                                .fg(theme.accent)
                                .add_modifier(Modifier::BOLD),
                        )));
                    }
                    tip_lines.push(Line::default());
                    tip_lines
                        .extend(render_markdown(&tip.content, tip_area.width, theme.accent).lines);
                    (Vec::new(), Text::from(tip_lines))
                },
            );
            let total_tip_lines = cache.rendered.lines.len();
            let scrollable = total_tip_lines > tip_area.height as usize;
            let saving = matches!(save_state, SaveState::Saving { .. });
            let generating = matches!(
                save_state,
                SaveState::Saving {
                    target: SaveTarget::TipFallback(_),
                    ..
                }
            );
            let mut hints: Vec<(String, &'static str)> = Vec::new();
            if app.vocabd_writable && !saving {
                hints.push((save_key.clone(), "Save Tip"));
            }
            if matches!(save_state, SaveState::Idle) {
                hints.push(("e".into(), "Edit"));
                hints.push(("↑/↓".into(), "Target"));
            }
            if scrollable {
                hints.push(("PgUp/PgDn".into(), "Scroll"));
            }
            if generating {
                hints.push((esc_key, "Cancel"));
            } else if !saving {
                hints.push((esc_key, "Close"));
            }

            let max_tip_scroll = total_tip_lines.saturating_sub(tip_area.height as usize) as u16;
            let tip_scroll = (*scroll).min(max_tip_scroll);
            let visible = visible_cached_lines(&cache.rendered, tip_scroll, tip_area.height);

            render_modal_bottom(frame, app, hint_area, &hints, theme);
            frame.render_widget(Paragraph::new(visible), tip_area);

            let mut target_lines: Vec<Line<'static>> = Vec::new();
            target_lines.push(Line::from(Span::styled(
                "─── Attach Target ───",
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD),
            )));
            for (idx, choice) in targets.iter().enumerate() {
                let mark = if idx == *selected_target {
                    icons.caret
                } else {
                    " "
                };
                let row_text = match choice {
                    TipAttachTarget::ExistingEntry {
                        lemma,
                        status,
                        source_lang,
                        glosses,
                        ..
                    } => {
                        let exact_note = if !tip.target_lemma.is_empty()
                            && lemma.trim().eq_ignore_ascii_case(tip.target_lemma.trim())
                        {
                            "exact"
                        } else {
                            "match"
                        };
                        let lang_disp = if source_lang.is_empty() {
                            "entry"
                        } else {
                            source_lang.as_str()
                        };
                        format!(
                            "{mark} [{exact_note}] '{lemma}' [{lang_disp} · {status}] ({})",
                            glosses.join("; ")
                        )
                    }
                    TipAttachTarget::ExistingSense {
                        lemma, pos, gloss, ..
                    } => {
                        format!("{mark}   └─ '{lemma}' ({pos}): {gloss}")
                    }
                    TipAttachTarget::CreateWithFallbackCard { lemma, source_lang } => {
                        let lemma_display = if lemma.is_empty() {
                            "<no lemma suggested>"
                        } else {
                            lemma.as_str()
                        };
                        format!(
                            "{mark} Create '{lemma_display}' [{source_lang}] (with fallback card)"
                        )
                    }
                };
                let style = if idx == *selected_target {
                    Style::default()
                        .fg(theme.accent)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default()
                };
                target_lines.push(Line::from(Span::styled(
                    truncate_to_width(&row_text, target_area.width as usize),
                    style,
                )));
            }

            if saving {
                let status = if generating {
                    "Generating fallback card…"
                } else {
                    "Saving tip…"
                };
                target_lines.push(Line::from(Span::styled(
                    status,
                    Style::default().fg(theme.warning),
                )));
            } else if !app.vocabd_writable {
                target_lines.push(Line::from(Span::styled(
                    format!(
                        "{} konyac-vocabd offline/blocked — save disabled",
                        icons.offline
                    ),
                    Style::default().fg(theme.text_muted),
                )));
            } else if let SaveState::Failed { error, .. } = save_state {
                target_lines.push(Line::from(Span::styled(
                    format!("Save failed: {error} — press {save_key} to retry"),
                    Style::default().fg(theme.error),
                )));
            }
            let sel_row = (*selected_target + 1) as u16;
            let list_scroll = sel_row.saturating_sub(target_area.height.saturating_sub(1));
            frame.render_widget(
                Paragraph::new(target_lines).scroll((list_scroll, 0)),
                target_area,
            );
            ui.hit_map.overlay_scroll = Some(tip_area);
            if target_area.height > 1 && list_scroll == 0 {
                ui.hit_map.overlay_list = Some(ListHitArea {
                    rect: Rect {
                        y: target_area.y + 1,
                        height: target_area.height.saturating_sub(1),
                        ..target_area
                    },
                    first_row: 0,
                    row_count: targets.len(),
                });
            }
        }
    }
}

fn render_tip_edit_form(
    frame: &mut Frame,
    area: Rect,
    edit: &TipPreviewEditState,
    ui: &mut UiState,
    theme: &Theme,
    icons: IconSet,
) {
    ui.hit_map.overlay_list = None;
    ui.hit_map.overlay_scroll = None;
    if area.width == 0 || area.height == 0 {
        return;
    }

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(1),
        ])
        .split(area);
    let kind_area = chunks[0];
    let title_area = chunks[1];
    let label_area = chunks[2];
    let content_area = chunks[3];

    let kind_focused = edit.field == TipEditField::Kind;
    let mut kind_spans = vec![Span::styled(
        if kind_focused {
            format!("{} Kind: ", icons.caret)
        } else {
            "  Kind: ".to_string()
        },
        if kind_focused {
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme.text_secondary)
        },
    )];
    for kind in TipKind::ALL {
        let active = kind == edit.kind;
        let style = if active && kind_focused {
            Style::default()
                .fg(theme.pill_fg)
                .bg(theme.accent)
                .add_modifier(Modifier::BOLD)
        } else if active {
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme.text_muted)
        };
        kind_spans.push(Span::styled(format!(" {} ", kind.as_str()), style));
        kind_spans.push(Span::raw(" "));
    }
    frame.render_widget(Paragraph::new(Line::from(kind_spans)), kind_area);

    let title_focused = edit.field == TipEditField::Title;
    if title_focused {
        render_single_line_input(
            frame,
            title_area,
            Span::styled(
                format!("{} Title: ", icons.caret),
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD),
            ),
            &edit.title,
            edit.title_cursor,
            theme,
        );
    } else {
        let title_text = if edit.title.trim().is_empty() {
            Span::styled("(optional)", Style::default().fg(theme.text_muted))
        } else {
            Span::styled(edit.title.clone(), Style::default().fg(theme.text))
        };
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled("  Title: ", Style::default().fg(theme.text_secondary)),
                title_text,
            ])),
            title_area,
        );
    }

    let content_focused = edit.field == TipEditField::Content;
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            if content_focused {
                format!("{} Content (Markdown):", icons.caret)
            } else {
                "  Content (Markdown):".to_string()
            },
            if content_focused {
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(theme.text_secondary)
            },
        ))),
        label_area,
    );

    let inner_content = Rect {
        x: content_area.x.saturating_add(2),
        width: content_area.width.saturating_sub(2),
        ..content_area
    };
    if inner_content.width == 0 || inner_content.height == 0 {
        return;
    }
    ui.metrics.tip_edit_content_width = inner_content.width;
    let layout = WrappedEditorLayout::build(&edit.content, inner_content.width);
    let (cursor_row, cursor_col) = if content_focused {
        layout.cursor_pos(edit.content_cursor)
    } else {
        (0, 0)
    };
    let visible_height = inner_content.height as usize;
    let skip = anchored_viewport_skip(
        layout.visual_rows(),
        visible_height,
        cursor_row,
        content_focused,
    );
    if edit.content.is_empty() {
        frame.render_widget(
            Paragraph::new(Span::styled(
                "Enter tip content in Markdown...",
                Style::default().fg(theme.text_muted),
            )),
            inner_content,
        );
    } else {
        let lines: Vec<Line> = layout
            .lines()
            .iter()
            .skip(skip)
            .take(visible_height)
            .map(|line| Line::from(Span::styled(line.as_str(), Style::default().fg(theme.text))))
            .collect();
        frame.render_widget(Paragraph::new(lines), inner_content);
    }
    if content_focused {
        let visible_row = cursor_row.saturating_sub(skip);
        if visible_row < visible_height {
            let cx = inner_content.x
                + cursor_col.min(inner_content.width.saturating_sub(1) as usize) as u16;
            let cy = inner_content.y + visible_row as u16;
            frame.set_cursor_position(Position { x: cx, y: cy });
        }
    }
}
