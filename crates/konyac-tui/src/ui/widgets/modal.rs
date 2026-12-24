use crate::app::App;
use crate::ui::icons::IconSet;
use crate::ui::theme::Theme;
use crate::ui::widgets::keycaps::render_keycap_bar;
use crate::ui::widgets::panel::{card_h_pad, render_divider};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear};

pub fn centered_rect_clamped(
    percent_x: u16,
    percent_y: u16,
    min_w: u16,
    min_h: u16,
    r: Rect,
) -> Rect {
    let w = ((r.width as u32 * percent_x as u32) / 100)
        .max(min_w as u32)
        .min(r.width.saturating_sub(2).max(1) as u32) as u16;
    let h = ((r.height as u32 * percent_y as u32) / 100)
        .max(min_h as u32)
        .min(r.height.saturating_sub(1).max(1) as u32) as u16;
    let x = r.x + r.width.saturating_sub(w) / 2;
    let y = r.y + r.height.saturating_sub(h) / 2;
    Rect {
        x,
        y,
        width: w,
        height: h,
    }
}

pub fn modal_block(title: &str, border_color: Color, icons: IconSet) -> Block<'static> {
    Block::default()
        .borders(Borders::ALL)
        .border_type(icons.border_type())
        .border_style(Style::default().fg(border_color))
        .title(Line::from(Span::styled(
            title.to_string(),
            Style::default()
                .fg(border_color)
                .add_modifier(Modifier::BOLD),
        )))
}

pub fn modal_layout(inner: Rect) -> (Rect, Rect) {
    let h_pad = card_h_pad(inner.width);
    let padded = Rect {
        x: inner.x + h_pad,
        width: inner.width.saturating_sub(h_pad * 2),
        ..inner
    };
    if padded.height == 0 {
        return (padded, padded);
    }
    let top_pad = u16::from(padded.height >= 4);
    let body_gap = u16::from(padded.height >= 4 + top_pad);
    let bottom_bar = Rect::new(padded.x, padded.bottom() - 1, padded.width, 1);
    let body = Rect::new(
        padded.x,
        padded.y + top_pad,
        padded.width,
        padded.height - 1 - top_pad - body_gap,
    );
    (body, bottom_bar)
}

#[allow(clippy::too_many_arguments)]
pub fn render_modal_frame(
    frame: &mut Frame,
    area: Rect,
    percent_x: u16,
    percent_y: u16,
    min_w: u16,
    min_h: u16,
    title: &str,
    border_color: Color,
    icons: IconSet,
    theme: &Theme,
) -> (Rect, Rect, Rect) {
    let popup = centered_rect_clamped(percent_x, percent_y, min_w, min_h, area);
    frame
        .buffer_mut()
        .set_style(area, Style::default().add_modifier(Modifier::DIM));
    frame.render_widget(Clear, popup);
    let block = modal_block(title, border_color, icons);
    let (body, bottom) = modal_layout(block.inner(popup));
    frame.render_widget(block, popup);
    if bottom.y > body.bottom() && bottom.width > 0 {
        render_divider(
            frame,
            Rect::new(bottom.x, bottom.y - 1, bottom.width, 1),
            theme,
            icons,
        );
    }
    (popup, body, bottom)
}

pub fn render_modal_bottom(
    frame: &mut Frame,
    app: &App,
    area: Rect,
    items: &[(String, &'static str)],
    theme: &Theme,
) {
    if app.active_toast().is_some() {
        crate::ui::render_toast_bar(frame, area, app, theme);
    } else {
        render_keycap_bar(frame, area, items, theme, false, false, "  ");
    }
}
