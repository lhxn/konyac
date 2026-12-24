use ratatui::Frame;
use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Color, Style};
use ratatui::widgets::{Paragraph, Wrap};

pub fn render_empty_state(frame: &mut Frame, area: Rect, message: String, color: Color) {
    if area.is_empty() {
        return;
    }
    let top_pad = area.height.saturating_sub(1) / 2;
    let centered = Rect {
        y: area.y.saturating_add(top_pad),
        height: area.height.saturating_sub(top_pad),
        ..area
    };
    frame.render_widget(
        Paragraph::new(message)
            .style(Style::default().fg(color))
            .alignment(Alignment::Center)
            .wrap(Wrap { trim: true }),
        centered,
    );
}
