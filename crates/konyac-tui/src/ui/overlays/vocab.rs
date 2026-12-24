use super::render_tip_edit_form;
use crate::app::App;
use crate::ui::hints::modal_hints_for;
use crate::ui::icons::IconSet;
use crate::ui::icons_for;
use crate::ui::state::{ListHitArea, UiState};
use crate::ui::theme::Theme;
use crate::ui::truncate_to_width;
use crate::ui::widgets::input::render_single_line_input;
use crate::ui::widgets::modal::{render_modal_bottom, render_modal_frame};
use crate::vocab::{EntryForm, VocabModal};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};

pub fn render(
    frame: &mut Frame,
    area: Rect,
    modal: &VocabModal,
    app: &App,
    ui: &mut UiState,
    theme: &Theme,
) {
    let icons = icons_for(app);
    let (icon, title, color) = match modal {
        VocabModal::ConfirmDeleteEntry { .. } => (icons.delete, "Delete Entry", theme.error),
        VocabModal::ConfirmDeleteSense { .. } => (icons.delete, "Delete Sense", theme.error),
        VocabModal::ConfirmDeleteTip { .. } => (icons.delete, "Delete Tip", theme.error),
        VocabModal::EditEntry { .. } => (icons.edit, "Edit Entry", theme.accent),
        VocabModal::TipForm { tip: Some(_), .. } => (icons.tip, "Edit Tip", theme.accent),
        VocabModal::TipForm { tip: None, .. } => (icons.tip, "Add Tip", theme.accent),
    };
    let (popup, body, footer) = render_modal_frame(
        frame,
        area,
        74,
        76,
        16,
        8,
        &format!(" {icon}{title} "),
        color,
        icons,
        theme,
    );
    ui.hit_map.overlay_rect = Some(popup);

    let pending = app.vocab.pending_mutation.is_some();
    let retry = app.vocab.retry_mutation.is_some();
    let hint = modal_hints_for(app, icons.spinner(app.spinner_tick));
    render_modal_bottom(frame, app, footer, &hint, theme);

    match modal {
        VocabModal::ConfirmDeleteEntry { entry } => {
            let line = Line::from(vec![
                Span::styled(icons.warn, Style::default().fg(theme.warning)),
                Span::styled("Delete ", Style::default().fg(theme.text_secondary)),
                Span::styled(
                    format!("‘{}’", entry.lemma),
                    Style::default().fg(theme.text).add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!(
                        " and its {} sense(s), {} tip(s), and review history?",
                        entry.senses.len(),
                        entry.tips.len()
                    ),
                    Style::default().fg(theme.text_secondary),
                ),
            ]);
            frame.render_widget(Paragraph::new(line).wrap(Wrap { trim: true }), body);
        }
        VocabModal::ConfirmDeleteSense { entry, selected } => {
            let rows = usize::from(body.height);
            let first = (selected + 1).saturating_sub(rows);
            let lines: Vec<_> = entry
                .senses
                .iter()
                .enumerate()
                .skip(first)
                .take(rows)
                .map(|(index, sense)| {
                    use unicode_width::UnicodeWidthStr;
                    let is_sel = index == *selected;
                    let w = usize::from(body.width);
                    let marker = if is_sel {
                        if icons.mode == crate::config::IconMode::Ascii {
                            icons.caret
                        } else {
                            crate::ui::widgets::tabs::bar_glyph(icons)
                        }
                    } else {
                        " "
                    };
                    let prefix = format!("{marker} ");
                    let text = truncate_to_width(
                        &format!("[{}] {}", sense.pos, sense.gloss),
                        w.saturating_sub(prefix.width()),
                    );
                    let pad = w.saturating_sub(prefix.width() + text.width());
                    if is_sel {
                        let sel = theme.selection_style();
                        Line::from(vec![
                            Span::styled(
                                prefix,
                                Style::default()
                                    .fg(color)
                                    .bg(theme.selection_bg)
                                    .add_modifier(Modifier::BOLD),
                            ),
                            Span::styled(text, sel),
                            Span::styled(" ".repeat(pad), sel),
                        ])
                    } else {
                        Line::from(vec![
                            Span::raw(prefix),
                            Span::styled(text, Style::default().fg(theme.text_secondary)),
                        ])
                    }
                })
                .collect();
            let row_count = lines.len();
            frame.render_widget(Paragraph::new(lines), body);
            ui.hit_map.overlay_list = Some(ListHitArea {
                rect: body,
                first_row: first,
                row_count,
            });
        }
        VocabModal::ConfirmDeleteTip { tip, .. } => {
            let label = tip.title.as_deref().unwrap_or(&tip.content);
            let lines = vec![
                Line::from(vec![
                    Span::styled(icons.warn, Style::default().fg(theme.warning)),
                    Span::styled(
                        "Delete this tip?",
                        Style::default().fg(theme.text_secondary),
                    ),
                ]),
                Line::from(vec![
                    Span::styled(
                        format!("[{}] ", tip.kind.as_str()),
                        Style::default().fg(theme.tip_badge),
                    ),
                    Span::styled(
                        label,
                        Style::default().fg(theme.text).add_modifier(Modifier::BOLD),
                    ),
                ]),
            ];
            frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }), body);
        }
        VocabModal::EditEntry { form, .. } => render_form(
            frame,
            body,
            form,
            [
                "Phonetic",
                "Forms (comma-separated)",
                "Tags (comma-separated)",
            ],
            !pending && !retry,
            theme,
            icons,
        ),
        VocabModal::TipForm { form, .. } => {
            render_tip_edit_form(frame, body, form, !pending && !retry, ui, theme, icons);
        }
    }
}

fn render_form(
    frame: &mut Frame,
    area: Rect,
    form: &EntryForm,
    labels: [&str; 3],
    editable: bool,
    theme: &Theme,
    icons: IconSet,
) {
    let rows = usize::from(area.height);
    let first = (form.selected + 1).saturating_sub(rows);
    for (index, (label, field)) in labels
        .iter()
        .zip(&form.fields)
        .enumerate()
        .skip(first)
        .take(rows)
    {
        let row = Rect {
            y: area.y + (index - first) as u16,
            height: 1,
            ..area
        };
        if editable && index == form.selected {
            let prefix = format!("{} {label}: ", icons.caret);
            render_single_line_input(
                frame,
                row,
                Span::styled(
                    prefix,
                    Style::default()
                        .fg(theme.accent)
                        .add_modifier(Modifier::BOLD),
                ),
                &field.value,
                field.cursor,
                theme,
            );
        } else {
            let line = Line::from(vec![
                Span::styled(
                    format!("  {label}: "),
                    Style::default().fg(theme.text_secondary),
                ),
                Span::styled(field.value.clone(), Style::default().fg(theme.text)),
            ]);
            frame.render_widget(Paragraph::new(line), row);
        }
    }
}
