use crate::ui::theme::Theme;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::Span;
use ratatui::widgets::Paragraph;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

pub fn render_single_line_input(
    frame: &mut Frame,
    area: Rect,
    prefix: Span<'_>,
    value: &str,
    cursor: usize,
    theme: &Theme,
) {
    if area.is_empty() {
        return;
    }
    let prefix_width = prefix
        .width()
        .min(usize::from(area.width.saturating_sub(1))) as u16;
    frame.render_widget(
        Paragraph::new(prefix),
        Rect::new(area.x, area.y, prefix_width, 1),
    );
    let width = usize::from(area.width.saturating_sub(prefix_width));
    if width == 0 {
        return;
    }
    let byte = value
        .grapheme_indices(true)
        .nth(cursor)
        .map_or(value.len(), |(i, _)| i);
    let (before, after) = value.split_at(byte);
    let mut left = byte;
    let mut offset = 0;
    for (i, cluster) in before.grapheme_indices(true).rev() {
        let next = offset + cluster.width();
        if next > width / 2 {
            break;
        }
        offset = next;
        left = i;
    }
    let mut right = byte;
    let mut used = 0;
    for cluster in after.graphemes(true) {
        if used + cluster.width() > width - offset {
            break;
        }
        used += cluster.width();
        right += cluster.len();
    }
    if right == value.len() {
        // Fill spare columns to the left, reserving a cell for the insertion point.
        for (i, cluster) in before[..left].grapheme_indices(true).rev() {
            let next = offset + cluster.width();
            if next > width - used.max(1) {
                break;
            }
            offset = next;
            left = i;
        }
    }
    let x = area.x + prefix_width;
    frame.render_widget(
        Paragraph::new(&value[left..right]).style(Style::default().fg(theme.text)),
        Rect::new(x, area.y, width as u16, 1),
    );
    frame.set_cursor_position((x + offset as u16, area.y));
}
