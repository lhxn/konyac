pub mod help;
pub mod history;
pub mod manual_phrase;
pub mod palette;
pub mod preview;
pub mod vocab;
pub mod workbench;

use crate::app::{App, Overlay, TipEditField, TipPreviewEditState};
use crate::editor_layout::WrappedEditorLayout;
use crate::markdown::wrap_spans;
use crate::schemas::{TipKind, VocabCardOutput};
use crate::ui::anchored_viewport_skip;
use crate::ui::card::{card_content, card_heading};
use crate::ui::icons::IconSet;
use crate::ui::state::UiState;
use crate::ui::theme::Theme;
use crate::ui::widgets::input::render_single_line_input;
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::Paragraph;

pub fn render_overlay(frame: &mut Frame, area: Rect, app: &App, ui: &mut UiState, theme: &Theme) {
    let Some(ov) = app.overlay.as_ref() else {
        return;
    };
    match ov {
        Overlay::ManualPhrase { input, cursor } => {
            manual_phrase::render(frame, area, input, *cursor, app, ui, theme);
        }
        Overlay::VocabWorkbench => workbench::render(frame, area, app, ui, theme),
        Overlay::History(hist) => history::render(frame, area, hist, app, ui, theme),
        Overlay::CardPreview(state) => {
            preview::render_card_preview(frame, area, state, app, ui, theme)
        }
        Overlay::TipPreview(state) => {
            preview::render_tip_preview(frame, area, state, app, ui, theme)
        }
        Overlay::CommandPalette(pal) => palette::render(frame, area, pal, app, ui, theme),
        Overlay::Help { scroll } => help::render(frame, area, *scroll, app, ui, theme),
        Overlay::Vocab(modal) => vocab::render(frame, area, modal, app, ui, theme),
    }
}

pub(super) fn build_card_body_lines(
    card: &VocabCardOutput,
    source_lang: &str,
    status_line: Line<'static>,
    footer_lines: Vec<Line<'static>>,
    width: u16,
    theme: &Theme,
) -> Text<'static> {
    let mut lines = card_heading(card, source_lang, width, theme);
    lines.extend(wrap_spans(status_line.spans, width.max(1) as usize, ""));
    lines.extend(card_content(card, width, theme));
    if !footer_lines.is_empty() {
        lines.push(Line::default());
        lines.extend(footer_lines);
    }
    Text::from(lines)
}

pub(super) fn push_wrapped_kv(
    lines: &mut Vec<Line<'static>>,
    label: &str,
    value: &str,
    width: u16,
    theme: &Theme,
) {
    let spans = vec![
        Span::styled(
            label.to_string(),
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(value.to_string()),
    ];
    lines.extend(wrap_spans(spans, width.max(1) as usize, ""));
}

pub(super) fn coverage_banner(
    status: &str,
    covered: bool,
    save_key: Option<&str>,
    theme: &Theme,
) -> Line<'static> {
    let (message, color) = if covered {
        (
            format!("✓ Already in wordbook [{status}] · this sense is already saved"),
            theme.success,
        )
    } else {
        let mut message = format!("✦ Already in wordbook [{status}] · new sense not yet saved");
        if let Some(save_key) = save_key {
            message.push_str(&format!(" — [{save_key}] merges sense"));
        }
        (message, theme.warning)
    };
    Line::from(Span::styled(message, Style::default().fg(color)))
}

pub(super) fn saved_sense_lines(
    senses: &[(String, String, String)],
    width: u16,
    theme: &Theme,
) -> Vec<Line<'static>> {
    if senses.is_empty() {
        return Vec::new();
    }
    let mut lines = vec![Line::from(Span::styled(
        "Already in wordbook:",
        Style::default().fg(theme.warning),
    ))];
    for (_, pos, gloss) in senses {
        for l in crate::markdown::wrap_plain_text(&format!("• [{pos}] {gloss}"), width) {
            lines.push(Line::from(l));
        }
    }
    lines
}

pub(super) fn render_tip_edit_form(
    frame: &mut Frame,
    area: Rect,
    edit: &TipPreviewEditState,
    editable: bool,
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

    let focus_mark = if icons.mode == crate::config::IconMode::Ascii {
        icons.caret
    } else {
        crate::ui::widgets::tabs::bar_glyph(icons)
    };
    let kind_focused = editable && edit.field == TipEditField::Kind;
    let mut kind_spans = vec![Span::styled(
        if kind_focused {
            format!("{focus_mark} Kind: ")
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

    let title_focused = editable && edit.field == TipEditField::Title;
    if title_focused {
        render_single_line_input(
            frame,
            title_area,
            Span::styled(
                format!("{focus_mark} Title: "),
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

    let content_focused = editable && edit.field == TipEditField::Content;
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            if content_focused {
                format!("{focus_mark} Content (Markdown):")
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
