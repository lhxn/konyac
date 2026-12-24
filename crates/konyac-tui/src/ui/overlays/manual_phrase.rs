use crate::app::App;
use crate::ui::hints::modal_hints_for;
use crate::ui::icons_for;
use crate::ui::state::UiState;
use crate::ui::theme::Theme;
use crate::ui::widgets::input::render_single_line_input;
use crate::ui::widgets::modal::{render_modal_bottom, render_modal_frame};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

pub fn render(
    frame: &mut Frame,
    area: Rect,
    input: &str,
    cursor: usize,
    app: &App,
    ui: &mut UiState,
    theme: &Theme,
) {
    let icons = icons_for(app);
    let (popup, body, hint_area) = render_modal_frame(
        frame,
        area,
        60,
        28,
        36,
        9,
        &format!(" {}Manual Phrase ", icons.add_phrase),
        theme.accent,
        icons,
        theme,
    );
    ui.hit_map.overlay_rect = Some(popup);

    let mut lines = Vec::new();
    if body.height >= 2 {
        lines.push(Line::from(Span::styled(
            "Type or paste the word or phrase to preview:",
            Style::default().fg(theme.text_secondary),
        )));
    }
    if body.height >= 3 {
        lines.push(Line::default());
    }
    let row = body.y + lines.len() as u16;
    frame.render_widget(Paragraph::new(lines), body);
    if body.height > 0 {
        render_single_line_input(
            frame,
            Rect::new(body.x, row, body.width, 1),
            Span::styled("> ", Style::default().fg(theme.accent)),
            input,
            cursor,
            theme,
        );
    }
    let hints = modal_hints_for(app, icons.spinner(app.spinner_tick));
    render_modal_bottom(frame, app, hint_area, &hints, theme);
}
