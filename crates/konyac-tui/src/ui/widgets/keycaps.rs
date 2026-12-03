use crate::keymap::pack_footer_keycaps;
use crate::ui::theme::Theme;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

pub fn render_keycap_bar(
    frame: &mut Frame,
    area: Rect,
    raw_hints: &[(String, &'static str)],
    theme: &Theme,
    dimmed: bool,
    leading_pad: bool,
    gap: &'static str,
) {
    if area.is_empty() {
        return;
    }
    let reserve = if leading_pad && area.width >= 3 { 2 } else { 0 };
    let hints = pack_footer_keycaps(raw_hints, usize::from(area.width).saturating_sub(reserve));
    let key_style = theme.keycap_style(dimmed);
    let label_style = theme.keycap_label_style(dimmed);

    let mut spans = Vec::new();
    if leading_pad && !hints.is_empty() && area.width >= 3 {
        spans.push(Span::styled(" ", label_style));
    }
    for (idx, (key, label)) in hints.into_iter().enumerate() {
        if idx > 0 {
            spans.push(Span::styled(gap, label_style));
        }
        spans.push(Span::styled(format!("[{key}]"), key_style));
        spans.push(Span::styled(format!(" {label}"), label_style));
    }

    let mut bar = Paragraph::new(Line::from(spans));
    if dimmed {
        bar = bar.style(label_style);
    }
    frame.render_widget(bar, area);
}
