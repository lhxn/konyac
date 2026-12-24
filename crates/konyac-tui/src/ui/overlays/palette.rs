use crate::app::{App, COMMON_LANGS, CommandPaletteState, PaletteScreen};
use crate::config::IconMode;
use crate::ui::hints::modal_hints_for;
use crate::ui::icons::IconSet;
use crate::ui::icons_for;
use crate::ui::state::{ListHitArea, UiState};
use crate::ui::theme::Theme;
use crate::ui::truncate_to_width;
use crate::ui::widgets::empty::render_empty_state;
use crate::ui::widgets::input::render_single_line_input;
use crate::ui::widgets::modal::{render_modal_bottom, render_modal_frame};
use crate::ui::widgets::tabs::bar_glyph;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use unicode_width::UnicodeWidthStr;

fn palette_row(
    label: &str,
    right: Option<(&str, Color)>,
    selected: bool,
    width: usize,
    theme: &Theme,
    icons: IconSet,
) -> Line<'static> {
    let prefix = if selected {
        let mark = if icons.mode == IconMode::Ascii {
            icons.caret
        } else {
            bar_glyph(icons)
        };
        format!("{mark} ")
    } else {
        "  ".to_string()
    };
    let (prefix_style, base_style) = if selected {
        (
            Style::default()
                .fg(theme.accent)
                .bg(theme.selection_bg)
                .add_modifier(Modifier::BOLD),
            theme.selection_style(),
        )
    } else {
        (Style::default(), Style::default().fg(theme.text))
    };

    let prefix_w = prefix.width();
    let max_right = width.saturating_sub(prefix_w + 6);
    let right_piece = right
        .filter(|(txt, _)| !txt.is_empty() && max_right >= 1)
        .map(|(txt, color)| {
            let clipped = truncate_to_width(txt, max_right.saturating_sub(1).max(1));
            let trailing = usize::from(clipped.width() + 2 <= max_right);
            let mut style = Style::default().fg(color);
            if selected {
                style = style.bg(theme.selection_bg).add_modifier(Modifier::BOLD);
            }
            (clipped, trailing, style)
        });

    let right_w = right_piece
        .as_ref()
        .map_or(0, |(txt, trail, _)| txt.width() + trail + 2);
    let budget = width.saturating_sub(prefix_w + right_w);
    let text = truncate_to_width(label, budget);
    let pad = width.saturating_sub(
        prefix_w + text.width() + right_piece.as_ref().map_or(0, |(t, tr, _)| t.width() + tr),
    );

    let mut spans = vec![
        Span::styled(prefix, prefix_style),
        Span::styled(text, base_style),
        Span::styled(" ".repeat(pad), base_style),
    ];
    if let Some((txt, trailing, style)) = right_piece {
        spans.push(Span::styled(txt, style));
        if trailing > 0 {
            spans.push(Span::styled(" ", base_style));
        }
    }
    Line::from(spans)
}

pub fn render(
    frame: &mut Frame,
    area: Rect,
    pal: &CommandPaletteState,
    app: &App,
    ui: &mut UiState,
    theme: &Theme,
) {
    let icons = icons_for(app);
    let title = match pal.screen {
        PaletteScreen::Root => format!(" {}Menu ", icons.menu),
        PaletteScreen::ServiceModel => format!(" {}Service / Model ", icons.model),
        PaletteScreen::TargetLang => format!(" {}Target Language ", icons.language),
        PaletteScreen::CefrLevel => format!(" {}Vocab Level ", icons.cefr),
        PaletteScreen::Thinking => format!(" {}Thinking Level ", icons.thinking),
        PaletteScreen::PendingSaves => format!(" {}Pending / Failed Saves ", icons.pending_saves),
    };
    let (popup, body, hint_area) = render_modal_frame(
        frame,
        area,
        56,
        56,
        36,
        11,
        &title,
        theme.accent,
        icons,
        theme,
    );
    ui.hit_map.overlay_rect = Some(popup);

    let hints = modal_hints_for(app, icons.spinner(app.spinner_tick));
    render_modal_bottom(frame, app, hint_area, &hints, theme);

    let row_w = usize::from(body.width);
    let mut lines: Vec<Line<'static>> = Vec::new();
    let clickable_rows;
    let saved_mark = icons.saved.trim();
    match pal.screen {
        PaletteScreen::Root => {
            let model_short = app
                .effective_model()
                .map(|m| m.rsplit('/').next().unwrap_or(m));
            let thinking = app.explicit_thinking.map_or("default", |t| t.as_str());
            let (auto_label, auto_color) = if app.config.auto_extract {
                ("ON", theme.success)
            } else {
                ("OFF", theme.text_muted)
            };
            let mut items: Vec<(&'static str, Option<(&str, Color)>)> = vec![
                (
                    "Switch Service / Model",
                    model_short.map(|m| (m, theme.text_muted)),
                ),
                (
                    "Select Target Language",
                    Some((app.effective_target_lang(), theme.text_muted)),
                ),
                ("Set Thinking Level", Some((thinking, theme.text_muted))),
                (
                    "Vocab Level",
                    Some((app.config.cefr_level.as_str(), theme.accent)),
                ),
                ("Auto-extract Vocab", Some((auto_label, auto_color))),
                ("Refresh Daemon Metadata", None),
                ("Help / Keybindings", None),
            ];
            let pending_count =
                (!app.blocked_wb_saves.is_empty()).then(|| app.blocked_wb_saves.len().to_string());
            if let Some(ref count) = pending_count {
                items.push((
                    "Pending / Failed Saves",
                    Some((count.as_str(), theme.warning)),
                ));
            }
            clickable_rows = items.len();
            for (idx, (item, right)) in items.into_iter().enumerate() {
                lines.push(palette_row(
                    item,
                    right,
                    idx == pal.cursor,
                    row_w,
                    theme,
                    icons,
                ));
            }
        }
        PaletteScreen::ServiceModel => {
            let mut idx = 0usize;
            for svc in &app.services {
                for m in &svc.models {
                    let label = format!("{}/{} ({})", svc.name, m, svc.protocol);
                    let is_active = app
                        .effective_service()
                        .map_or(app.effective_model() == Some(m.as_str()), |s| {
                            s == svc.name && app.effective_model() == Some(m.as_str())
                        });
                    let right = is_active.then_some((saved_mark, theme.success));
                    lines.push(palette_row(
                        &label,
                        right,
                        idx == pal.cursor,
                        row_w,
                        theme,
                        icons,
                    ));
                    idx += 1;
                }
            }
            clickable_rows = idx;
            if idx == 0 {
                render_empty_state(
                    frame,
                    body,
                    "No services loaded (check konyac /health)".into(),
                    theme.error,
                );
                return;
            }
        }
        PaletteScreen::TargetLang => {
            let current = app.effective_target_lang();
            clickable_rows = COMMON_LANGS.len();
            for (idx, lang) in COMMON_LANGS.iter().enumerate() {
                let selected = idx == pal.cursor && pal.custom_lang.is_empty();
                let right = lang
                    .eq_ignore_ascii_case(current)
                    .then_some((saved_mark, theme.success));
                lines.push(palette_row(lang, right, selected, row_w, theme, icons));
            }
        }
        PaletteScreen::CefrLevel => {
            clickable_rows = crate::config::CefrLevel::ALL.len();
            for (idx, level) in crate::config::CefrLevel::ALL.iter().enumerate() {
                let right =
                    (*level == app.config.cefr_level).then_some((saved_mark, theme.success));
                lines.push(palette_row(
                    &level.to_string(),
                    right,
                    idx == pal.cursor,
                    row_w,
                    theme,
                    icons,
                ));
            }
        }
        PaletteScreen::Thinking => {
            let items = ["default", "minimal", "low", "medium", "high"];
            clickable_rows = items.len();
            for (idx, item) in items.iter().enumerate() {
                let is_active = if idx == 0 {
                    app.explicit_thinking.is_none()
                } else {
                    app.explicit_thinking.is_some_and(|t| t.as_str() == *item)
                };
                let right = is_active.then_some((saved_mark, theme.success));
                lines.push(palette_row(
                    item,
                    right,
                    idx == pal.cursor,
                    row_w,
                    theme,
                    icons,
                ));
            }
        }
        PaletteScreen::PendingSaves => {
            if app.blocked_wb_saves.is_empty() {
                render_empty_state(
                    frame,
                    body,
                    "No pending or failed saves.".into(),
                    theme.text_muted,
                );
                return;
            }
            clickable_rows = app.blocked_wb_saves.len();
            for (idx, item) in app.blocked_wb_saves.iter().enumerate() {
                let stale_tag = if item.manifest.schemas != app.schema_manifest.schemas
                    || item.manifest.manifest_etag != app.schema_manifest.manifest_etag
                    || !item.manifest.from_daemon
                {
                    " [stale]"
                } else {
                    ""
                };
                let err_preview: String = item.error.chars().take(28).collect();
                let label = format!(
                    "{} ({}){} — {}",
                    item.frozen.req.lemma, item.frozen.status, stale_tag, err_preview
                );
                lines.push(palette_row(
                    &label,
                    None,
                    idx == pal.cursor,
                    row_w,
                    theme,
                    icons,
                ));
            }
        }
    }

    let list_body = if pal.screen == PaletteScreen::TargetLang {
        render_single_line_input(
            frame,
            body,
            Span::styled("Custom BCP-47: ", Style::default().fg(theme.accent)),
            &pal.custom_lang,
            pal.custom_lang_cursor,
            theme,
        );
        let gap = if body.height > 2 {
            2
        } else {
            body.height.min(1)
        };
        Rect::new(body.x, body.y + gap, body.width, body.height - gap)
    } else {
        body
    };
    let max_scroll = lines.len().saturating_sub(list_body.height as usize) as u16;
    let list_scroll = (pal.cursor as u16)
        .saturating_sub(list_body.height.saturating_sub(1))
        .min(max_scroll);
    frame.render_widget(Paragraph::new(lines).scroll((list_scroll, 0)), list_body);
    if clickable_rows > 0 {
        ui.hit_map.overlay_list = Some(ListHitArea {
            rect: list_body,
            first_row: usize::from(list_scroll),
            row_count: clickable_rows.saturating_sub(usize::from(list_scroll)),
        });
    }
}
