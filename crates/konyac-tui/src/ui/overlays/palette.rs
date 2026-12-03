use crate::app::{App, COMMON_LANGS, CommandPaletteState, PaletteScreen};
use crate::ui::hints::modal_hints_for;
use crate::ui::icons_for;
use crate::ui::state::{ListHitArea, UiState};
use crate::ui::theme::Theme;
use crate::ui::widgets::input::render_single_line_input;
use crate::ui::widgets::modal::{render_modal_bottom, render_modal_frame};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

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
    let (_popup, body, hint_area) =
        render_modal_frame(frame, area, 56, 56, 36, 11, &title, theme.accent, icons);

    let hints = modal_hints_for(app, icons.spinner(app.spinner_tick));
    render_modal_bottom(frame, app, hint_area, &hints, theme);

    let active_style = Style::default()
        .fg(theme.pill_fg)
        .bg(theme.accent)
        .add_modifier(Modifier::BOLD);

    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut clickable_rows = 0usize;
    match pal.screen {
        PaletteScreen::Root => {
            let auto_state = if app.config.auto_extract { "ON" } else { "OFF" };
            let mut items = vec![
                "Switch Service / Model".to_string(),
                "Select Target Language".to_string(),
                "Set Thinking Level".to_string(),
                format!("Vocab Level [{}]", app.config.cefr_level),
                format!("Auto-extract Vocab [{auto_state}]"),
                "Refresh Daemon Metadata".to_string(),
                "Help / Keybindings".to_string(),
            ];
            if !app.blocked_wb_saves.is_empty() {
                items.push(format!(
                    "Pending / Failed Saves ({})",
                    app.blocked_wb_saves.len()
                ));
            }
            clickable_rows = items.len();
            for (idx, item) in items.iter().enumerate() {
                let style = if idx == pal.cursor {
                    active_style
                } else {
                    Style::default()
                };
                lines.push(Line::from(Span::styled(format!(" {item} "), style)));
            }
        }
        PaletteScreen::ServiceModel => {
            let mut idx = 0usize;
            for svc in &app.services {
                for m in &svc.models {
                    let style = if idx == pal.cursor {
                        active_style
                    } else {
                        Style::default()
                    };
                    lines.push(Line::from(Span::styled(
                        format!(" {}/{} ({}) ", svc.name, m, svc.protocol),
                        style,
                    )));
                    idx += 1;
                }
            }
            clickable_rows = idx;
            if idx == 0 {
                lines.push(Line::from(Span::styled(
                    "No services loaded (check konyac /health)",
                    Style::default().fg(theme.error),
                )));
            }
        }
        PaletteScreen::TargetLang => {
            clickable_rows = COMMON_LANGS.len();
            for (idx, lang) in COMMON_LANGS.iter().enumerate() {
                let style = if idx == pal.cursor && pal.custom_lang.is_empty() {
                    active_style
                } else {
                    Style::default()
                };
                lines.push(Line::from(Span::styled(format!(" {lang} "), style)));
            }
        }
        PaletteScreen::CefrLevel => {
            clickable_rows = crate::config::CefrLevel::ALL.len();
            for (idx, level) in crate::config::CefrLevel::ALL.iter().enumerate() {
                let style = if idx == pal.cursor {
                    Style::default().fg(theme.pill_fg).bg(theme.accent)
                } else {
                    Style::default()
                };
                lines.push(Line::from(Span::styled(format!(" {level} "), style)));
            }
        }
        PaletteScreen::Thinking => {
            let items = ["default", "minimal", "low", "medium", "high"];
            clickable_rows = items.len();
            for (idx, item) in items.iter().enumerate() {
                let style = if idx == pal.cursor {
                    active_style
                } else {
                    Style::default()
                };
                lines.push(Line::from(Span::styled(format!(" {item} "), style)));
            }
        }
        PaletteScreen::PendingSaves => {
            if app.blocked_wb_saves.is_empty() {
                lines.push(Line::from(Span::styled(
                    "No pending or failed saves.",
                    Style::default().fg(theme.text_muted),
                )));
            } else {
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
                        " {} ({}){} — {} ",
                        item.frozen.req.lemma, item.frozen.status, stale_tag, err_preview
                    );
                    let style = if idx == pal.cursor {
                        active_style
                    } else {
                        Style::default()
                    };
                    lines.push(Line::from(Span::styled(label, style)));
                }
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
