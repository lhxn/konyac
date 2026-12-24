use crate::app::App;
use crate::config::IconMode;
use crate::markdown::{wrap_plain_text, wrap_spans};
use crate::ui::hints::{HelpLayout, help_groups_for, modal_hints_for};
use crate::ui::icons::IconSet;
use crate::ui::icons_for;
use crate::ui::state::UiState;
use crate::ui::theme::Theme;
use crate::ui::widgets::modal::{render_modal_bottom, render_modal_frame};
use crate::ui::widgets::panel::render_scrollbar;
use crate::ui::widgets::tabs::bar_glyph;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use unicode_width::UnicodeWidthStr;

pub fn render(
    frame: &mut Frame,
    area: Rect,
    scroll: u16,
    app: &App,
    ui: &mut UiState,
    theme: &Theme,
) {
    let icons = icons_for(app);
    let (popup, body, hint_area) = render_modal_frame(
        frame,
        area,
        88,
        84,
        38,
        10,
        &format!(" {}Keybindings & Help ", icons.help),
        theme.accent,
        icons,
        theme,
    );
    ui.hit_map.overlay_rect = Some(popup);

    let hints = modal_hints_for(app, icons.spinner(app.spinner_tick));
    render_modal_bottom(frame, app, hint_area, &hints, theme);

    let layout = help_groups_for(app);
    let lines = match layout {
        HelpLayout::Vocab { groups } => {
            let mut lines = Vec::new();
            for group in groups {
                let key_width = group
                    .items
                    .iter()
                    .map(|(k, _)| k.width())
                    .max()
                    .unwrap_or(0);
                push_help_group(
                    &mut lines,
                    group.title,
                    &group.items,
                    body.width.max(1),
                    key_width,
                    icons,
                    theme,
                );
                lines.push(Line::default());
            }
            lines
        }
        HelpLayout::Standard {
            nav,
            edit,
            actions,
            sys,
        } if body.width >= 68 => {
            let col_w = ((body.width.saturating_sub(3)) / 2).max(1);
            let right_w = body.width.saturating_sub(col_w + 3).max(1);
            let left_max_key = nav
                .items
                .iter()
                .chain(&edit.items)
                .map(|(k, _)| k.width())
                .max()
                .unwrap_or(0);
            let right_max_key = actions
                .items
                .iter()
                .chain(&sys.items)
                .map(|(k, _)| k.width())
                .max()
                .unwrap_or(0);

            let mut left = Vec::new();
            push_help_group(
                &mut left,
                nav.title,
                &nav.items,
                col_w,
                left_max_key,
                icons,
                theme,
            );
            left.push(Line::default());
            push_help_group(
                &mut left,
                edit.title,
                &edit.items,
                col_w,
                left_max_key,
                icons,
                theme,
            );

            let mut right = Vec::new();
            push_help_group(
                &mut right,
                actions.title,
                &actions.items,
                right_w,
                right_max_key,
                icons,
                theme,
            );
            right.push(Line::default());
            push_help_group(
                &mut right,
                sys.title,
                &sys.items,
                right_w,
                right_max_key,
                icons,
                theme,
            );

            let rows = left.len().max(right.len());
            let mut out = Vec::with_capacity(rows);
            for i in 0..rows {
                let mut spans = Vec::new();
                let left_w_used = if let Some(l) = left.get(i) {
                    let w: usize = l.spans.iter().map(|s| s.content.width()).sum();
                    spans.extend(l.spans.clone());
                    w
                } else {
                    0
                };
                let pad = (col_w as usize).saturating_sub(left_w_used);
                if pad > 0 {
                    spans.push(Span::raw(" ".repeat(pad)));
                }
                spans.push(Span::styled(
                    format!(" {} ", icons.sep),
                    Style::default().fg(theme.divider),
                ));
                if let Some(r) = right.get(i) {
                    spans.extend(r.spans.clone());
                }
                out.push(Line::from(spans));
            }
            out
        }
        HelpLayout::Standard {
            nav,
            edit,
            actions,
            sys,
        } => {
            let mut out = Vec::new();
            for group in [nav, edit, actions, sys] {
                let key_w = group
                    .items
                    .iter()
                    .map(|(k, _)| k.width())
                    .max()
                    .unwrap_or(0);
                push_help_group(
                    &mut out,
                    group.title,
                    &group.items,
                    body.width,
                    key_w,
                    icons,
                    theme,
                );
                out.push(Line::default());
            }
            out
        }
    };

    let total_lines = lines.len();
    let max_scroll = total_lines.saturating_sub(body.height as usize) as u16;
    ui.metrics.help_viewport_height = body.height;
    ui.metrics.help_max_scroll = max_scroll;
    let eff = scroll.min(max_scroll);
    frame.render_widget(Paragraph::new(lines).scroll((eff, 0)), body);
    render_scrollbar(
        frame,
        popup,
        total_lines,
        body.height as usize,
        eff,
        theme,
        icons,
    );
    ui.hit_map.overlay_scroll = Some(body);
}

fn push_help_group(
    out: &mut Vec<Line<'static>>,
    title: &str,
    items: &[(String, &'static str)],
    max_width: u16,
    column_max_key: usize,
    icons: IconSet,
    theme: &Theme,
) {
    for (idx, l) in wrap_plain_text(title, max_width.saturating_sub(2).max(1))
        .into_iter()
        .enumerate()
    {
        if icons.mode == IconMode::Ascii {
            out.push(Line::from(Span::styled(
                l,
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD),
            )));
        } else {
            let prefix = if idx == 0 {
                Span::styled(
                    format!("{} ", bar_glyph(icons)),
                    Style::default().fg(theme.accent),
                )
            } else {
                Span::raw("  ")
            };
            out.push(Line::from(vec![
                prefix,
                Span::styled(
                    l,
                    Style::default().fg(theme.text).add_modifier(Modifier::BOLD),
                ),
            ]));
        }
    }
    let w = max_width.max(1) as usize;
    let max_key_col = if w >= 42 {
        15usize
    } else if w >= 32 {
        10usize
    } else {
        0usize
    };
    for (k, desc) in items {
        let key_col_w = if max_key_col == 0 {
            0usize
        } else {
            (column_max_key + 2).min(max_key_col).max(4)
        };
        let formatted_key = format!("  {:<width$}", k, width = key_col_w);
        let prefix_w = formatted_key.width() + 1;
        if key_col_w == 0 || prefix_w + 10 > w {
            let combined = vec![
                Span::styled(
                    format!("  {k}: "),
                    Style::default()
                        .fg(theme.accent)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    (*desc).to_string(),
                    Style::default().fg(theme.text_secondary),
                ),
            ];
            out.extend(wrap_spans(combined, w, ""));
        } else {
            let key_prefix = if k.width() >= key_col_w {
                format!("  {k} ")
            } else {
                formatted_key
            };
            let actual_prefix_w = key_prefix.width();
            let desc_w = w.saturating_sub(actual_prefix_w).max(1);
            let wrapped_desc = wrap_plain_text(desc, desc_w as u16);
            let indent = " ".repeat(actual_prefix_w);
            for (idx, part) in wrapped_desc.into_iter().enumerate() {
                if idx == 0 {
                    out.push(Line::from(vec![
                        Span::styled(
                            key_prefix.clone(),
                            Style::default()
                                .fg(theme.accent)
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(part, Style::default().fg(theme.text_secondary)),
                    ]));
                } else {
                    out.push(Line::from(vec![
                        Span::raw(indent.clone()),
                        Span::styled(part, Style::default().fg(theme.text_secondary)),
                    ]));
                }
            }
        }
    }
}
