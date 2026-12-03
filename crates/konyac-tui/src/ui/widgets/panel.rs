use crate::config::IconMode;
use crate::ui::icons::IconSet;
use crate::ui::theme::Theme;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, Borders, Paragraph, Scrollbar, ScrollbarOrientation, ScrollbarState,
};

pub fn card_block(
    title: Line<'static>,
    focused: bool,
    theme: &Theme,
    icons: IconSet,
) -> Block<'static> {
    Block::default()
        .borders(Borders::ALL)
        .border_type(icons.border_type())
        .border_style(theme.border_style(focused))
        .title(title)
}

pub fn panel_title(
    icon: &str,
    name: &str,
    meta: Option<(&str, Color)>,
    focused: bool,
    theme: &Theme,
) -> Line<'static> {
    let mut spans = vec![Span::styled(
        format!(" {icon}{name}"),
        theme.title_style(focused),
    )];
    if let Some((meta_text, meta_color)) = meta.filter(|(text, _)| !text.is_empty()) {
        spans.push(Span::styled(" · ", Style::default().fg(theme.text_muted)));
        spans.push(Span::styled(
            format!("{meta_text} "),
            Style::default().fg(meta_color),
        ));
    } else {
        spans.push(Span::raw(" "));
    }
    Line::from(spans)
}

pub fn card_h_pad(inner_width: u16) -> u16 {
    if inner_width >= 40 {
        2
    } else if inner_width >= 8 {
        1
    } else {
        0
    }
}

pub fn pad_card_inner_v(inner: Rect, bottom_pad: bool) -> Rect {
    let h = card_h_pad(inner.width);
    let top = u16::from(inner.height >= 3);
    let bottom = u16::from(bottom_pad && inner.height >= 4);
    Rect {
        x: inner.x + h,
        y: inner.y + top,
        width: inner.width.saturating_sub(h * 2),
        height: inner.height.saturating_sub(top + bottom),
    }
}

pub fn pad_card_inner(inner: Rect) -> Rect {
    pad_card_inner_v(inner, true)
}

pub fn render_divider(frame: &mut Frame, area: Rect, theme: &Theme, icons: IconSet) {
    if area.is_empty() {
        return;
    }
    let rule = if icons.mode == IconMode::Ascii {
        "-"
    } else {
        "─"
    };
    frame.render_widget(
        Paragraph::new(rule.repeat(usize::from(area.width)))
            .style(Style::default().fg(theme.divider)),
        area,
    );
}

pub fn render_scrollbar(
    frame: &mut Frame,
    card_area: Rect,
    total_lines: usize,
    viewport_height: usize,
    scroll: u16,
    theme: &Theme,
    icons: IconSet,
) {
    if total_lines <= viewport_height || viewport_height == 0 || card_area.height < 3 {
        return;
    }
    let sb_area = Rect {
        x: card_area.x,
        y: card_area.y + 1,
        width: card_area.width,
        height: card_area.height.saturating_sub(2),
    };
    let mut state = ScrollbarState::new(total_lines.saturating_sub(viewport_height) + 1)
        .position(scroll as usize);
    let scrollbar = Scrollbar::new(ScrollbarOrientation::VerticalRight)
        .begin_symbol(None)
        .end_symbol(None)
        .track_symbol(None)
        .thumb_symbol(if icons.mode == IconMode::Ascii {
            "#"
        } else {
            "┃"
        })
        .thumb_style(Style::default().fg(theme.accent));
    frame.render_stateful_widget(scrollbar, sb_area, &mut state);
}
