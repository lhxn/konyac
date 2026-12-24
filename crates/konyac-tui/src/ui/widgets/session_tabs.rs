use super::tabs::bar_glyph;
use crate::app::{App, StreamState, View};
use crate::config::IconMode;
use crate::ui::icons::IconSet;
use crate::ui::{icons_for, state::UiState, theme::Theme};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

const MAX_TITLE_W: usize = 28;
const MIN_COMFORT_TITLE_W: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Status {
    Idle,
    Translating,
    Error,
    Untranslatable,
    Ask,
}

#[derive(Debug)]
pub struct SessionTab {
    pub active: bool,
    title: String,
    status: Status,
}

impl SessionTab {
    pub fn from_app(app: &App, active: bool) -> Self {
        let (title, status) = if app.source_text.is_empty() {
            ("New".into(), Status::Idle)
        } else if app.source_gen != app.translated_source_gen {
            ("Draft".into(), Status::Idle)
        } else {
            let status = if app.active_translate_job().is_some()
                || app.followup_session().active_job.is_some()
            {
                Status::Translating
            } else if matches!(app.translation_stream, StreamState::Error(_)) {
                Status::Error
            } else if matches!(app.translation_stream, StreamState::Untranslatable(_)) {
                Status::Untranslatable
            } else if app.view == View::Followup {
                Status::Ask
            } else {
                Status::Idle
            };
            // Bound per-frame work even when a selection is several MiB.
            let prefix: String = app
                .source_text
                .chars()
                .take(128)
                .filter(|c| {
                    !matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
                        && (!c.is_control() || c.is_whitespace())
                })
                .collect();
            let mut title = prefix.split_whitespace().collect::<Vec<_>>().join(" ");
            if title.width() == 0 {
                title = "Translation".into();
            }
            (title, status)
        };
        Self {
            active,
            title,
            status,
        }
    }

    pub fn busy(&self) -> bool {
        matches!(self.status, Status::Translating)
    }
}

fn clip(title: &str, limit: usize, ascii: bool) -> String {
    if title.width() <= limit {
        return title.into();
    }
    let suffix = if ascii { "~" } else { "…" };
    if limit <= suffix.width() {
        return suffix.into();
    }
    let mut result = String::new();
    let mut width = suffix.width();
    for cluster in title.graphemes(true) {
        width += cluster.width();
        if width > limit {
            break;
        }
        result.push_str(cluster);
    }
    result.push_str(suffix);
    result
}

fn status_glyph(
    status: Status,
    active: bool,
    icons: IconSet,
    spinner_tick: usize,
    theme: &Theme,
) -> Option<(&'static str, Style)> {
    let bg = if active {
        theme.capsule_active_bg
    } else {
        theme.topbar_bg
    };
    let (glyph, fg) = match status {
        Status::Idle => return None,
        Status::Translating => (icons.spinner(spinner_tick), theme.spinner),
        Status::Error => ("!", theme.error),
        Status::Untranslatable => ("!", theme.warning),
        Status::Ask => ("?", theme.info),
    };
    let mut style = Style::default().fg(fg).bg(bg);
    if active {
        style = style.add_modifier(Modifier::BOLD);
    }
    Some((glyph, style))
}

#[derive(Debug, Clone, Copy)]
struct WindowPlan {
    first: usize,
    end: usize,
    compact_pad: bool,
    show_status: bool,
    title_pool: usize,
}

#[derive(Debug, Clone, Copy)]
struct ChromeOpts {
    icons: IconSet,
    compact_pad: bool,
    show_status: bool,
}

fn fixed_width_for(
    tabs: &[SessionTab],
    first: usize,
    end: usize,
    active: usize,
    opts: ChromeOpts,
) -> usize {
    let left_chrome = if first > 0 { 2 } else { 1 };
    let right_chrome = if end < tabs.len() { 2 } else { 0 };
    let active_frame = if (first..end).contains(&active) {
        if opts.icons.mode == IconMode::Ascii {
            2
        } else {
            bar_glyph(opts.icons).width()
        }
    } else {
        0
    };
    let gaps = end.saturating_sub(first + 1);
    let pad_per_tab = if opts.compact_pad { 1 } else { 3 };
    let inner: usize = (first..end)
        .map(|i| {
            let num_w = (i + 1).to_string().len();
            let status_w = if opts.show_status && tabs[i].status != Status::Idle {
                2
            } else {
                0
            };
            pad_per_tab + num_w + status_w
        })
        .sum();

    left_chrome + right_chrome + active_frame + gaps + inner
}

fn plan_window(tabs: &[SessionTab], active: usize, right_x: usize, icons: IconSet) -> WindowPlan {
    let max_count = (right_x.saturating_sub(3) / 11).clamp(1, tabs.len());
    for count in (1..=max_count).rev() {
        let first = active.saturating_sub(count / 2).min(tabs.len() - count);
        let end = first + count;
        let opts = ChromeOpts {
            icons,
            compact_pad: false,
            show_status: true,
        };
        let fixed = fixed_width_for(tabs, first, end, active, opts);
        if fixed > right_x {
            continue;
        }
        let pool = right_x - fixed;
        let min_needed: usize = (first..end)
            .map(|i| {
                let floor = if count == 1 { 1 } else { MIN_COMFORT_TITLE_W };
                tabs[i].title.width().clamp(1, floor)
            })
            .sum();
        if pool >= min_needed {
            return WindowPlan {
                first,
                end,
                compact_pad: false,
                show_status: true,
                title_pool: pool,
            };
        }
    }

    // Ultra-narrow fallback: show only the active tab and shed padding/status if needed.
    let first = active;
    let end = active + 1;
    for (compact_pad, show_status) in [(false, true), (true, true), (true, false)] {
        let opts = ChromeOpts {
            icons,
            compact_pad,
            show_status,
        };
        let fixed = fixed_width_for(tabs, first, end, active, opts);
        if fixed < right_x {
            return WindowPlan {
                first,
                end,
                compact_pad,
                show_status,
                title_pool: right_x - fixed,
            };
        }
    }

    WindowPlan {
        first,
        end,
        compact_pad: true,
        show_status: false,
        title_pool: 0,
    }
}

fn allocate_title_widths(
    tabs: &[SessionTab],
    first: usize,
    end: usize,
    active: usize,
    mut pool: usize,
) -> Vec<usize> {
    let count = end - first;
    let demands: Vec<usize> = (first..end)
        .map(|i| tabs[i].title.width().clamp(1, MAX_TITLE_W))
        .collect();
    let mut alloc = vec![0usize; count];

    let floor = if count == 1 { 1 } else { MIN_COMFORT_TITLE_W };
    for (k, &demand) in demands.iter().enumerate() {
        let need = demand.min(floor).min(pool);
        alloc[k] = need;
        pool -= need;
    }

    // Order active tab first, then siblings by distance so short tabs donate unused space.
    let mut order: Vec<usize> = (0..count).collect();
    let active_rel = active - first;
    order.sort_by_key(|&k| (k != active_rel, k.abs_diff(active_rel), k));

    while pool > 0 {
        let mut progressed = false;
        for &k in &order {
            if pool == 0 {
                break;
            }
            if alloc[k] < demands[k] {
                alloc[k] += 1;
                pool -= 1;
                progressed = true;
            }
        }
        if !progressed {
            break;
        }
    }
    alloc
}

/// Return the space left for the page. Keep its original height in single-session
/// and very short terminals.
pub fn render(frame: &mut Frame, area: Rect, app: &App, ui: &mut UiState, theme: &Theme) -> Rect {
    let tabs = &ui.session_tabs;
    let width = area.width as usize;
    if tabs.len() < 2 || area.height < 6 || width < 20 {
        return area;
    }
    let Some(active) = tabs.iter().position(|tab| tab.active) else {
        return area;
    };
    let icons = icons_for(app);
    let ascii = icons.mode == IconMode::Ascii;
    let surface = theme.topbar_bg;

    let mut right_spans: Vec<Span<'static>> = Vec::with_capacity(2);
    if width >= 68 {
        right_spans.push(Span::styled(
            format!(" {}/{}", active + 1, tabs.len()),
            Style::default()
                .fg(theme.topbar_muted)
                .bg(surface)
                .add_modifier(Modifier::DIM),
        ));
        right_spans.push(Span::styled(
            format!("{}Ctrl+Tab ", if ascii { " | " } else { " · " }),
            Style::default().fg(theme.text_dim).bg(surface),
        ));
    } else {
        right_spans.push(Span::styled(
            format!(" {}/{} ", active + 1, tabs.len()),
            Style::default()
                .fg(theme.topbar_muted)
                .bg(surface)
                .add_modifier(Modifier::DIM),
        ));
    }
    let right_w: usize = right_spans.iter().map(Span::width).sum();
    let right_x = width.saturating_sub(right_w);

    let plan = plan_window(tabs, active, right_x, icons);
    let title_widths = allocate_title_widths(tabs, plan.first, plan.end, active, plan.title_pool);

    let tab_y = area.y;
    let mut spans: Vec<Span<'static>> = Vec::with_capacity((plan.end - plan.first) * 8 + 6);
    let mut cursor = 0usize;

    if plan.first > 0 {
        let arrow = if ascii { "< " } else { "‹ " };
        let w = arrow.width();
        spans.push(Span::styled(
            arrow,
            Style::default()
                .fg(theme.accent)
                .bg(surface)
                .add_modifier(Modifier::BOLD),
        ));
        ui.hit_map.session_tabs.push((
            Rect::new(area.x + cursor as u16, tab_y, w as u16, 1),
            plan.first - 1,
        ));
        cursor += w;
    } else {
        spans.push(Span::styled(" ", Style::default().bg(surface)));
        cursor += 1;
    }

    let bar = bar_glyph(icons);
    let bar_w = bar.width();

    for (rel, i) in (plan.first..plan.end).enumerate() {
        let tab = &tabs[i];
        if i > plan.first {
            spans.push(Span::styled(" ", Style::default().bg(surface)));
            cursor += 1;
        }
        let tab_start = cursor;

        if tab.active {
            if ascii {
                spans.push(Span::styled(
                    "[",
                    Style::default().fg(theme.capsule_ascii_edge).bg(surface),
                ));
                cursor += 1;
            } else {
                spans.push(Span::styled(
                    bar,
                    Style::default()
                        .fg(theme.accent)
                        .bg(theme.capsule_active_bg),
                ));
                cursor += bar_w;
            }
        }

        let (bg, num_style, title_style) = if tab.active {
            (
                theme.capsule_active_bg,
                Style::default()
                    .fg(theme.accent)
                    .bg(theme.capsule_active_bg),
                Style::default()
                    .fg(theme.text)
                    .bg(theme.capsule_active_bg)
                    .add_modifier(Modifier::BOLD),
            )
        } else {
            (
                surface,
                Style::default().fg(theme.text_dim).bg(surface),
                Style::default()
                    .fg(theme.topbar_muted)
                    .bg(surface)
                    .add_modifier(Modifier::DIM),
            )
        };

        let edge_pad = if plan.compact_pad { "" } else { " " };
        if !edge_pad.is_empty() {
            spans.push(Span::styled(edge_pad, Style::default().bg(bg)));
            cursor += edge_pad.width();
        }
        let number = (i + 1).to_string();
        let num_w = number.width();
        spans.push(Span::styled(number, num_style));
        cursor += num_w;

        spans.push(Span::styled(" ", Style::default().bg(bg)));
        cursor += 1;

        let title_w = title_widths[rel];
        if title_w > 0 {
            let title = clip(&tab.title, title_w, ascii);
            let actual_w = title.width();
            spans.push(Span::styled(title, title_style));
            cursor += actual_w;
        }

        if plan.show_status
            && let Some((glyph, style)) =
                status_glyph(tab.status, tab.active, icons, app.spinner_tick, theme)
        {
            spans.push(Span::styled(" ", Style::default().bg(bg)));
            spans.push(Span::styled(glyph, style));
            cursor += 1 + glyph.width();
        }

        if !edge_pad.is_empty() {
            spans.push(Span::styled(edge_pad, Style::default().bg(bg)));
            cursor += edge_pad.width();
        }

        if tab.active && ascii {
            spans.push(Span::styled(
                "]",
                Style::default().fg(theme.capsule_ascii_edge).bg(surface),
            ));
            cursor += 1;
        }

        let rect_w = cursor.saturating_sub(tab_start);
        if rect_w > 0 {
            ui.hit_map.session_tabs.push((
                Rect::new(area.x + tab_start as u16, tab_y, rect_w as u16, 1),
                i,
            ));
        }
    }

    if plan.end < tabs.len() {
        let arrow = if ascii { " >" } else { " ›" };
        let w = arrow.width();
        spans.push(Span::styled(
            arrow,
            Style::default()
                .fg(theme.accent)
                .bg(surface)
                .add_modifier(Modifier::BOLD),
        ));
        ui.hit_map.session_tabs.push((
            Rect::new(area.x + cursor as u16, tab_y, w as u16, 1),
            plan.end,
        ));
        cursor += w;
    }

    let gap = right_x.saturating_sub(cursor);
    if gap > 0 {
        spans.push(Span::styled(" ".repeat(gap), Style::default().bg(surface)));
    }
    spans.extend(right_spans);

    frame.render_widget(
        Paragraph::new(Line::from(spans)).style(Style::default().bg(surface)),
        Rect::new(area.x, tab_y, area.width, 1),
    );
    Rect::new(area.x, area.y + 1, area.width, area.height - 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_tab(title: &str, status: Status, active: bool) -> SessionTab {
        SessionTab {
            active,
            title: title.into(),
            status,
        }
    }

    #[test]
    fn title_clips_at_grapheme_boundaries() {
        assert_eq!(clip("中文翻译", 4, false), "中…");
        assert_eq!(clip("a👩‍💻bc", 4, false), "a👩‍💻…");
        assert_eq!(clip("e\u{301}abc", 3, true), "e\u{301}a~");
        assert_eq!(clip("abcd", 1, false), "…");
        assert_eq!(clip("abcd", 1, true), "~");
    }

    #[test]
    fn water_filling_donates_unused_width_from_short_tabs() {
        let tabs = vec![
            mk_tab("Draft", Status::Idle, false),
            mk_tab(
                "a very long ownership and borrowing example",
                Status::Idle,
                true,
            ),
        ];
        let widths = allocate_title_widths(&tabs, 0, 2, 1, 32);
        assert_eq!(widths[0], 5);
        assert_eq!(widths[1], 27);
    }

    #[test]
    fn ultra_narrow_plan_keeps_status_within_budget() {
        let tabs: Vec<SessionTab> = (0..12)
            .map(|i| mk_tab("ownership", Status::Translating, i == 9))
            .collect();
        let icons = IconSet::for_mode(IconMode::Nerd);
        // Width 20 minus " 10/12 " (7) leaves 13 columns for the tab strip.
        let plan = plan_window(&tabs, 9, 13, icons);
        assert_eq!(plan.first, 9);
        assert_eq!(plan.end, 10);
        assert!(plan.show_status);
        assert!(plan.title_pool >= 1);
        // At 12 columns, padding is shed before the status spinner.
        let tight = plan_window(&tabs, 9, 12, icons);
        assert_eq!(tight.first, 9);
        assert_eq!(tight.end, 10);
        assert!(tight.compact_pad);
        assert!(tight.show_status);
        assert!(tight.title_pool >= 1);
    }
}
