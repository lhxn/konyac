pub mod card;
pub mod followup;
pub mod hints;
pub mod icons;
pub mod overlays;
pub mod review;
pub mod state;
pub mod theme;
pub mod translate;
pub mod widgets;
pub mod wordbook;

#[cfg(test)]
mod tests;

use crate::app::{App, FollowupOrigin, Mode, ToastKind, View};
use crate::client::vocabd::EntryStatus;
use crate::config::IconMode;
use crate::schemas::EntryKind;
use icons::IconSet;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::Paragraph;
use state::UiState;
use theme::Theme;
use unicode_width::UnicodeWidthStr;
use widgets::keycaps::render_keycap_bar;
use widgets::tabs::{TabSegment, build_single_capsule, build_tab_capsule};

pub fn render(frame: &mut Frame, app: &App, ui: &mut UiState) {
    let area = frame.area();
    let theme = Theme::resolve(app.config.theme, app.config.accent_color);
    ui.hit_map.clear();

    let show_parent_toast = app.overlay.is_none() && app.active_toast().is_some();
    let line = Constraint::Length(1);
    let content = Constraint::Min(4);
    let (page, status, footer) = if app.popup_mode {
        let [page, status, footer] = Layout::vertical([content, line, line]).areas(area);
        (page, status, footer)
    } else {
        let [status, page, footer] = Layout::vertical([line, content, line]).areas(area);
        (page, status, footer)
    };

    let body = widgets::session_tabs::render(frame, page, app, ui, &theme);
    render_status_bar(frame, status, app, ui, &theme);

    match app.view {
        View::Translate => translate::render_translate(frame, body, app, ui, &theme),
        View::Followup => followup::render_followup(frame, body, app, ui, &theme),
        View::Wordbook => wordbook::render(frame, body, app, ui, &theme),
        View::Review => review::render(frame, body, app, ui, &theme),
    }

    if show_parent_toast {
        render_toast_bar(frame, footer, app, &theme);
    } else {
        render_footer(frame, footer, app, &theme);
    }

    overlays::render_overlay(frame, area, app, ui, &theme);
}

pub fn icons_for(app: &App) -> IconSet {
    IconSet::for_mode(app.config.icons)
}

pub fn visible_cached_lines(text: &Text<'static>, skip: u16, height: u16) -> Vec<Line<'static>> {
    text.lines
        .iter()
        .skip(skip as usize)
        .take(height as usize)
        .cloned()
        .collect()
}

/// Anchors a wrapped input viewport scroll offset so the cursor line always remains visible.
pub fn anchored_viewport_skip(
    total_lines: usize,
    visible_lines: usize,
    cursor_row: usize,
    focused: bool,
) -> usize {
    let max_skip = total_lines.saturating_sub(visible_lines);
    if !focused || visible_lines == 0 {
        return max_skip;
    }
    let min_for_cursor = cursor_row.saturating_add(1).saturating_sub(visible_lines);
    let max_for_cursor = cursor_row;
    max_skip
        .min(max_for_cursor)
        .max(min_for_cursor)
        .min(max_skip)
}

pub fn truncate_to_width(s: &str, max_w: usize) -> String {
    if s.width() <= max_w {
        return s.to_string();
    }
    if max_w == 0 {
        return String::new();
    }
    let mut out = String::new();
    let mut w = 0usize;
    let limit = max_w.saturating_sub(1);
    for ch in s.chars() {
        let mut buf = [0u8; 4];
        let cw = ch.encode_utf8(&mut buf).width();
        if w + cw > limit {
            break;
        }
        out.push(ch);
        w += cw;
    }
    out.push('…');
    out
}

fn render_status_bar(frame: &mut Frame, area: Rect, app: &App, ui: &mut UiState, theme: &Theme) {
    let icons = icons_for(app);
    let mode_spans: Vec<Span<'static>> =
        if app.view == View::Wordbook && app.vocab.search_focused && app.overlay.is_none() {
            vec![Span::styled(
                format!(" {}SEARCH ", icons.search),
                Style::default()
                    .fg(theme.pill_fg)
                    .bg(theme.insert_bg)
                    .add_modifier(Modifier::BOLD),
            )]
        } else {
            match app.mode {
                Mode::Insert => vec![Span::styled(
                    format!(" {}INSERT ", icons.insert),
                    Style::default()
                        .fg(theme.pill_fg)
                        .bg(theme.insert_bg)
                        .add_modifier(Modifier::BOLD),
                )],
                Mode::Normal => vec![
                    Span::styled(
                        format!(" {} ", icons.online),
                        Style::default().fg(theme.accent).bg(theme.topbar_bg),
                    ),
                    Span::styled(
                        "NORMAL",
                        Style::default()
                            .fg(theme.text_secondary)
                            .bg(theme.topbar_bg)
                            .add_modifier(Modifier::BOLD),
                    ),
                ],
            }
        };
    let mode_w: usize = mode_spans.iter().map(Span::width).sum();

    let review_due = if app.vocabd_online {
        if app.vocab.visited
            && (app.vocab.source_lang_filter.is_some() || app.vocab.target_lang_filter.is_some())
        {
            app.vocab.due_count
        } else {
            app.vocabd_due_count.unwrap_or(app.vocab.due_count)
        }
    } else {
        0
    };
    let review_label = if review_due > 0 {
        format!("Review ({review_due})")
    } else {
        "Review".to_string()
    };

    struct RightItem {
        order: usize,
        prio: u8,
        is_model: bool,
        spans: Vec<Span<'static>>,
    }
    impl RightItem {
        fn width(&self) -> usize {
            self.spans.iter().map(Span::width).sum()
        }
    }

    let vocab_view = matches!(app.view, View::Wordbook | View::Review);
    let mut right_candidates: Vec<RightItem> = Vec::new();
    if app.has_topbar_spinner() {
        right_candidates.push(RightItem {
            order: 0,
            prio: 0,
            is_model: false,
            spans: vec![Span::styled(
                icons.spinner(app.spinner_tick),
                Style::default()
                    .fg(theme.spinner)
                    .add_modifier(Modifier::BOLD),
            )],
        });
    }

    if vocab_view {
        let scope =
            if app.vocab.source_lang_filter.is_some() || app.vocab.target_lang_filter.is_some() {
                let source = app.vocab.source_lang_filter.as_deref().unwrap_or("all");
                let target = app.vocab.target_lang_filter.as_deref().unwrap_or("all");
                format!("{}{source} {} {target}", icons.language, icons.arrow)
            } else {
                format!("{}all", icons.language)
            };
        right_candidates.push(RightItem {
            order: 1,
            prio: 1,
            is_model: false,
            spans: vec![Span::styled(scope, Style::default().fg(theme.text))],
        });

        if app.view == View::Wordbook {
            let status_label = app.vocab.status.map_or("all", EntryStatus::as_str);
            let status_color = match app.vocab.status {
                None | Some(EntryStatus::Suspended) => theme.topbar_muted,
                Some(EntryStatus::Learning) => theme.warning,
                Some(EntryStatus::Mastered) => theme.success,
            };
            let kind_label = app.vocab.kind.as_ref().map_or("all", EntryKind::as_str);
            let kind_color = if app.vocab.kind.is_some() {
                theme.tag_kind
            } else {
                theme.topbar_muted
            };
            right_candidates.push(RightItem {
                order: 2,
                prio: 1,
                is_model: false,
                spans: vec![
                    Span::styled(icons.filter, Style::default().fg(theme.topbar_muted)),
                    Span::styled(status_label, Style::default().fg(status_color)),
                    Span::styled("/", Style::default().fg(theme.text_dim)),
                    Span::styled(kind_label, Style::default().fg(kind_color)),
                ],
            });
        }

        let (konyac_text, konyac_color) = if app.konyac_online {
            (format!("{} konyac", icons.online), theme.topbar_muted)
        } else {
            (format!("{} konyac", icons.offline), theme.error)
        };
        right_candidates.push(RightItem {
            order: 3,
            prio: 2,
            is_model: false,
            spans: vec![Span::styled(konyac_text, Style::default().fg(konyac_color))],
        });

        let (vocabd_text, vocabd_color) = if app.vocabd_writable {
            (format!("{} vocabd", icons.online), theme.success)
        } else if app.vocabd_online {
            (format!("{}vocabd r/o", icons.readonly), theme.warning)
        } else {
            (format!("{} vocabd", icons.offline), theme.error)
        };
        right_candidates.push(RightItem {
            order: 4,
            prio: 0,
            is_model: false,
            spans: vec![Span::styled(vocabd_text, Style::default().fg(vocabd_color))],
        });
    } else {
        let target = app.word_followup_entry().map_or_else(
            || app.effective_target_lang(),
            |entry| entry.target_lang.as_str(),
        );
        right_candidates.push(RightItem {
            order: 1,
            prio: 1,
            is_model: false,
            spans: vec![Span::styled(
                format!("{} {target}", icons.arrow),
                Style::default().fg(theme.text_secondary),
            )],
        });

        if !app.history.is_empty() {
            right_candidates.push(RightItem {
                order: 2,
                prio: 2,
                is_model: false,
                spans: vec![Span::styled(
                    format!("{}{}", icons.history, app.history.len()),
                    Style::default().fg(theme.text_muted),
                )],
            });
        }

        let mdl_short = app
            .effective_model()
            .map(|m| m.rsplit('/').next().unwrap_or(m))
            .unwrap_or("-");
        let mdl_badge = if let Some(think) = app.explicit_thinking {
            format!("{}{mdl_short}·{}", icons.model, think.as_str())
        } else {
            format!("{}{mdl_short}", icons.model)
        };
        right_candidates.push(RightItem {
            order: 3,
            prio: 1,
            is_model: true,
            spans: vec![Span::styled(
                mdl_badge,
                Style::default().fg(theme.text_muted),
            )],
        });

        let (konyac_text, konyac_color) = if app.konyac_online {
            (icons.online.to_owned(), theme.success)
        } else {
            (format!("{} offline", icons.offline), theme.error)
        };
        right_candidates.push(RightItem {
            order: 4,
            prio: 0,
            is_model: false,
            spans: vec![Span::styled(konyac_text, Style::default().fg(konyac_color))],
        });

        if app.vocabd_online && !app.vocabd_writable {
            right_candidates.push(RightItem {
                order: 5,
                prio: 0,
                is_model: false,
                spans: vec![Span::styled(
                    format!("{}vocabd r/o", icons.readonly),
                    Style::default().fg(theme.warning),
                )],
            });
        } else if !app.vocabd_online {
            right_candidates.push(RightItem {
                order: 5,
                prio: 0,
                is_model: false,
                spans: vec![Span::styled(
                    format!("{} vocab", icons.offline),
                    Style::default().fg(theme.topbar_muted),
                )],
            });
        }
    }

    let avail = area.width as usize;
    let right_pad = usize::from(!right_candidates.is_empty() && avail >= 3);
    let pref_widths: Vec<usize> = right_candidates
        .iter()
        .filter(|item| item.prio <= 1)
        .map(RightItem::width)
        .collect();
    let preferred_right_w: usize = if pref_widths.is_empty() {
        0
    } else {
        pref_widths.iter().sum::<usize>() + (pref_widths.len() - 1) * 3 + right_pad
    };

    let tabs = [
        TabSegment {
            view: View::Translate,
            icon: icons.translation,
            label: "Translate",
        },
        TabSegment {
            view: View::Wordbook,
            icon: icons.vocab,
            label: "Wordbook",
        },
        TabSegment {
            view: View::Review,
            icon: icons.review,
            label: review_label.as_str(),
        },
    ];
    let active_frame_w = if icons.mode == IconMode::Ascii {
        2
    } else {
        widgets::tabs::bar_glyph(icons).width()
    };
    let full_tabs_w: usize = active_frame_w
        + tabs
            .iter()
            .map(|t| format!(" {}{} ", t.icon, t.label).width())
            .sum::<usize>()
        + tabs.len().saturating_sub(1);
    let pref_reserve = if preferred_right_w > 0 {
        2 + preferred_right_w
    } else {
        0
    };
    let mode_gap = if avail >= 40 { "  " } else { " " };
    let show_full_tabs = app.view != View::Followup
        && !(app.popup_mode && app.view == View::Translate)
        && avail >= 64
        && mode_w + mode_gap.len() + full_tabs_w + pref_reserve <= avail;

    let mut left_spans = mode_spans;
    left_spans.push(Span::raw(mode_gap));
    let cap_offset = mode_w + mode_gap.len();
    if app.view == View::Followup {
        let origin = match app.followup_origin {
            FollowupOrigin::Translate => "Translate",
            FollowupOrigin::Wordbook { .. } => "Wordbook",
            FollowupOrigin::Review { .. } => "Review",
        };
        let crumb = if icons.mode == IconMode::Ascii {
            ">"
        } else {
            "›"
        };
        let (cap_spans, start_x, cap_w, _) = build_single_capsule(
            format!(" {}{origin} {crumb} Ask ", icons.followup),
            theme,
            icons,
            cap_offset,
        );
        left_spans.extend(cap_spans);
        if area.height > 0 && start_x < avail {
            let clamped_w = (cap_w as u16).min(area.width.saturating_sub(start_x as u16));
            ui.hit_map.followup_back =
                Some(Rect::new(area.x + start_x as u16, area.y, clamped_w, 1));
        }
    } else if app.popup_mode && app.view == View::Translate {
        if let Some(index) = ui.session_tabs.iter().position(|tab| tab.active) {
            let label = if ui.hit_map.session_tabs.is_empty() {
                format!(
                    "{}{}/{}",
                    icons.translation,
                    index + 1,
                    ui.session_tabs.len()
                )
            } else {
                format!("{}Translate", icons.translation)
            };
            left_spans.push(Span::styled(label, Style::default().fg(theme.text_muted)));
        } else {
            let (cap_spans, _, _, _) = build_single_capsule(
                format!(" {}Translate[Pop] ", icons.translation),
                theme,
                icons,
                cap_offset,
            );
            left_spans.extend(cap_spans);
        }
    } else if show_full_tabs {
        let out = build_tab_capsule(&tabs, app.view, theme, icons, cap_offset);
        left_spans.extend(out.spans);
        for (start_x, seg_w, view) in out.tab_ranges {
            if area.height > 0 && start_x < avail {
                let clamped_w = (seg_w as u16).min(area.width.saturating_sub(start_x as u16));
                ui.hit_map.tabs.push((
                    Rect::new(area.x + start_x as u16, area.y, clamped_w, 1),
                    view,
                ));
            }
        }
    } else {
        let (view_icon, view_tag) = match app.view {
            View::Translate => (icons.translation, "Translate"),
            View::Wordbook => (icons.vocab, "Wordbook"),
            View::Review => (icons.review, review_label.as_str()),
            View::Followup => unreachable!(),
        };
        let (cap_spans, start_x, cap_w, _) =
            build_single_capsule(format!(" {view_icon}{view_tag} "), theme, icons, cap_offset);
        left_spans.extend(cap_spans);
        if area.height > 0 && start_x < avail {
            let clamped_w = (cap_w as u16).min(area.width.saturating_sub(start_x as u16));
            ui.hit_map.tabs.push((
                Rect::new(area.x + start_x as u16, area.y, clamped_w, 1),
                app.view,
            ));
        }
    }
    let left_w: usize = left_spans.iter().map(Span::width).sum();

    right_candidates.sort_by_key(|item| (item.prio, item.order));
    let mut chosen: Vec<RightItem> = Vec::new();
    let mut right_items_w = 0usize;
    for mut item in right_candidates {
        let sep_w = if chosen.is_empty() { 0 } else { 3 };
        let rem = avail.saturating_sub(left_w + 2 + right_items_w + sep_w + right_pad);
        let item_w = item.width();
        if item_w <= rem {
            right_items_w += sep_w + item_w;
            chosen.push(item);
        } else if item.is_model && rem >= icons.model.width() + 6 {
            let txt = item.spans[0].content.to_string();
            let clipped = truncate_to_width(&txt, rem);
            right_items_w += sep_w + clipped.width();
            item.spans[0].content = clipped.into();
            chosen.push(item);
        }
    }
    chosen.sort_by_key(|item| item.order);

    let mut right_spans: Vec<Span<'static>> = Vec::new();
    for (idx, item) in chosen.into_iter().enumerate() {
        if idx > 0 {
            right_spans.push(Span::styled(" · ", Style::default().fg(theme.text_dim)));
        }
        right_spans.extend(item.spans);
    }
    let right_w = if !right_spans.is_empty() && right_pad > 0 {
        right_spans.push(Span::raw(" "));
        right_items_w + right_pad
    } else {
        right_items_w
    };

    let gap = avail.saturating_sub(left_w + right_w);
    if gap > 0 {
        left_spans.push(Span::raw(" ".repeat(gap)));
    }
    if !right_spans.is_empty() {
        left_spans.extend(right_spans);
    }

    frame.render_widget(
        Paragraph::new(Line::from(left_spans)).style(Style::default().bg(theme.topbar_bg)),
        area,
    );
}

pub(crate) fn render_toast_bar(frame: &mut Frame, area: Rect, app: &App, theme: &Theme) {
    let icons = icons_for(app);
    if let Some(toast) = app.active_toast() {
        let (prefix, color) = match toast.kind {
            ToastKind::Info => ("", theme.info),
            ToastKind::Success => (icons.saved, theme.success),
            ToastKind::Warning => (icons.warn, theme.warning),
            ToastKind::Error => (icons.err, theme.error),
        };
        let raw = if prefix.trim_end().is_empty() {
            toast.text.clone()
        } else {
            format!("{} {}", prefix.trim_end(), toast.text)
        };
        let text = truncate_to_width(&raw, area.width as usize);
        frame.render_widget(
            Paragraph::new(Span::styled(text, Style::default().fg(color))),
            area,
        );
    }
}

fn render_footer(frame: &mut Frame, area: Rect, app: &App, theme: &Theme) {
    let raw_hints = hints::footer_hints_for(app);
    render_keycap_bar(
        frame,
        area,
        &raw_hints,
        theme,
        app.overlay.is_some(),
        true,
        "  ",
    );
}
