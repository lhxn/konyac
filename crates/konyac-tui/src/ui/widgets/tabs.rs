use crate::app::View;
use crate::config::IconMode;
use crate::ui::icons::IconSet;
use crate::ui::theme::Theme;
use ratatui::style::{Modifier, Style};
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

pub fn bar_glyph(icons: IconSet) -> &'static str {
    if icons.mode == IconMode::Ascii {
        "["
    } else {
        "▎"
    }
}

pub fn active_tab_spans(
    text: String,
    theme: &Theme,
    icons: IconSet,
) -> (Vec<Span<'static>>, usize) {
    let body_style = Style::default()
        .fg(theme.text)
        .bg(theme.capsule_active_bg)
        .add_modifier(Modifier::BOLD);
    if icons.mode == IconMode::Ascii {
        let edge = Style::default()
            .fg(theme.capsule_ascii_edge)
            .bg(theme.topbar_bg);
        let total_w = 2 + text.width();
        (
            vec![
                Span::styled("[", edge),
                Span::styled(text, body_style),
                Span::styled("]", edge),
            ],
            total_w,
        )
    } else {
        let bar = bar_glyph(icons);
        let total_w = bar.width() + text.width();
        (
            vec![
                Span::styled(
                    bar,
                    Style::default()
                        .fg(theme.accent)
                        .bg(theme.capsule_active_bg),
                ),
                Span::styled(text, body_style),
            ],
            total_w,
        )
    }
}

pub fn build_single_capsule(
    text: String,
    theme: &Theme,
    icons: IconSet,
    base_offset: usize,
) -> (Vec<Span<'static>>, usize, usize, usize) {
    let (spans, total_w) = active_tab_spans(text, theme, icons);
    (spans, base_offset, total_w, total_w)
}

pub fn build_tab_capsule(
    tabs: &[TabSegment<'_>],
    active_view: View,
    theme: &Theme,
    icons: IconSet,
    base_offset: usize,
) -> CapsuleOutput {
    let inactive_style = Style::default()
        .fg(theme.topbar_muted)
        .bg(theme.topbar_bg)
        .add_modifier(Modifier::DIM);
    let gap_style = Style::default().bg(theme.topbar_bg);

    let mut spans = Vec::with_capacity(tabs.len() * 3);
    let mut tab_ranges = Vec::with_capacity(tabs.len());
    let mut cursor = base_offset;

    for (idx, tab) in tabs.iter().enumerate() {
        if idx > 0 {
            spans.push(Span::styled(" ", gap_style));
            cursor += 1;
        }
        let text = format!(" {}{} ", tab.icon, tab.label);
        if tab.view == active_view {
            let (seg_spans, seg_w) = active_tab_spans(text, theme, icons);
            tab_ranges.push((cursor, seg_w, tab.view));
            spans.extend(seg_spans);
            cursor += seg_w;
        } else {
            let seg_w = text.width();
            tab_ranges.push((cursor, seg_w, tab.view));
            spans.push(Span::styled(text, inactive_style));
            cursor += seg_w;
        }
    }

    CapsuleOutput {
        spans,
        width: cursor - base_offset,
        tab_ranges,
    }
}
