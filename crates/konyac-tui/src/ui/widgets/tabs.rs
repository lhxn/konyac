use crate::app::View;
use crate::config::IconMode;
use crate::ui::icons::IconSet;
use crate::ui::theme::Theme;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Span;
use unicode_width::UnicodeWidthStr;

pub struct TabSegment<'a> {
    pub view: View,
    pub icon: &'a str,
    pub label: &'a str,
}

pub struct CapsuleOutput {
    pub spans: Vec<Span<'static>>,
    pub width: usize,
    pub tab_ranges: Vec<(usize, usize, View)>,
}

fn cap_style(theme: &Theme, icons: IconSet, edge_bg: Color) -> Style {
    if icons.mode == IconMode::Ascii {
        Style::default()
            .fg(theme.capsule_ascii_edge)
            .bg(theme.topbar_bg)
    } else {
        Style::default().fg(edge_bg).bg(theme.topbar_bg)
    }
}

pub fn build_single_capsule(
    text: String,
    theme: &Theme,
    icons: IconSet,
    base_offset: usize,
) -> (Vec<Span<'static>>, usize, usize, usize) {
    let active_style = Style::default()
        .fg(theme.accent)
        .bg(theme.capsule_active_bg)
        .add_modifier(Modifier::BOLD);
    let edge = cap_style(theme, icons, theme.capsule_active_bg);
    let left_w = icons.cap_left.width();
    let mid_w = text.width();
    let right_w = icons.cap_right.width();
    let spans = vec![
        Span::styled(icons.cap_left, edge),
        Span::styled(text, active_style),
        Span::styled(icons.cap_right, edge),
    ];
    let total_w = left_w + mid_w + right_w;
    (spans, base_offset, total_w, total_w)
}

pub fn build_tab_capsule(
    tabs: &[TabSegment<'_>],
    active_view: View,
    theme: &Theme,
    icons: IconSet,
    base_offset: usize,
) -> CapsuleOutput {
    let active_style = Style::default()
        .fg(theme.accent)
        .bg(theme.capsule_active_bg)
        .add_modifier(Modifier::BOLD);
    let inactive_style = Style::default().fg(theme.topbar_muted).bg(theme.capsule_bg);
    let sep_style = Style::default().fg(theme.capsule_sep).bg(theme.capsule_bg);

    let first_view = tabs.first().map(|t| t.view);
    let last_view = tabs.last().map(|t| t.view);
    let left_edge_bg = if first_view == Some(active_view) {
        theme.capsule_active_bg
    } else {
        theme.capsule_bg
    };
    let right_edge_bg = if last_view == Some(active_view) {
        theme.capsule_active_bg
    } else {
        theme.capsule_bg
    };

    let mut spans = Vec::with_capacity(tabs.len() * 2 + 2);
    let mut tab_ranges = Vec::with_capacity(tabs.len());
    let mut cursor = base_offset;

    spans.push(Span::styled(
        icons.cap_left,
        cap_style(theme, icons, left_edge_bg),
    ));
    cursor += icons.cap_left.width();

    for (idx, tab) in tabs.iter().enumerate() {
        if idx > 0 {
            spans.push(Span::styled(icons.sep, sep_style));
            cursor += icons.sep.width();
        }
        let text = format!(" {}{} ", tab.icon, tab.label);
        let seg_w = text.width();
        tab_ranges.push((cursor, seg_w, tab.view));
        let style = if tab.view == active_view {
            active_style
        } else {
            inactive_style
        };
        spans.push(Span::styled(text, style));
        cursor += seg_w;
    }

    spans.push(Span::styled(
        icons.cap_right,
        cap_style(theme, icons, right_edge_bg),
    ));
    cursor += icons.cap_right.width();

    CapsuleOutput {
        spans,
        width: cursor - base_offset,
        tab_ranges,
    }
}
