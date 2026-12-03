use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::widgets::Paragraph;

pub fn render_empty_state(frame: &mut Frame, area: Rect, message: String, color: Color) {
    if area.is_empty() {
        return;
    }
    frame.render_widget(
        Paragraph::new(message).style(Style::default().fg(color)),
        area,
    );
}
