pub mod help;
pub mod history;
pub mod manual_phrase;
pub mod palette;
pub mod preview;
pub mod vocab;
pub mod workbench;

use crate::app::{App, Overlay};
use crate::markdown::wrap_spans;
use crate::schemas::VocabCardOutput;
use crate::ui::card::{card_content, card_heading};
use crate::ui::state::UiState;
use crate::ui::theme::Theme;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span, Text};

pub fn render_overlay(frame: &mut Frame, area: Rect, app: &App, ui: &mut UiState, theme: &Theme) {
    let Some(ov) = app.overlay.as_ref() else {
        return;
    };
    match ov {
        Overlay::ManualPhrase { input, cursor } => {
            manual_phrase::render(frame, area, input, *cursor, app, theme);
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
