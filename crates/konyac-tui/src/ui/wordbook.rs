use super::card::format_entry_detail;
use super::icons_for;
use super::state::{DetailCache, EntryListCache, ListHitArea, UiState};
use super::theme::Theme;
use super::truncate_to_width;
use super::widgets::empty::render_empty_state;
use super::widgets::input::render_single_line_input;
use super::widgets::panel::{
    card_block, pad_card_inner, panel_title, render_divider, render_scrollbar,
};
use crate::app::App;
use crate::client::vocabd::EntryStatus;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use unicode_width::UnicodeWidthStr;

pub fn render(frame: &mut Frame, area: Rect, app: &App, ui: &mut UiState, theme: &Theme) {
    let [list, detail] = if area.width >= 90 {
        Layout::horizontal([Constraint::Percentage(38), Constraint::Percentage(62)])
            .spacing(1)
            .areas(area)
    } else {
        Layout::vertical([Constraint::Percentage(38), Constraint::Percentage(62)]).areas(area)
    };
    render_list(frame, list, app, ui, theme);
    render_detail(frame, detail, app, ui, theme);
}

fn render_list(frame: &mut Frame, area: Rect, app: &App, ui: &mut UiState, theme: &Theme) {
    let icons = icons_for(app);
    let has_focus = app.overlay.is_none();
    let spinner = icons.spinner(app.spinner_tick);
    let state = &app.vocab;
    let list_meta = format!("Page {} · {}", state.page(), state.total_entries);
    let block = card_block(
        panel_title(
            icons.vocab,
            "Entries",
            Some((&list_meta, theme.text_muted)),
            has_focus,
            theme,
        ),
        has_focus,
        theme,
        icons,
    );
    let inner = pad_card_inner(block.inner(area));
    frame.render_widget(block, area);
    if inner.is_empty() {
        return;
    }

    let search = Rect { height: 1, ..inner };
    ui.hit_map.wordbook_search = Some(search);
    if state.search_focused && has_focus {
        render_single_line_input(
            frame,
            search,
            Span::styled(
                icons.search,
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD),
            ),
            &state.search.value,
            state.search.cursor,
            theme,
        );
    } else if !state.search.value.is_empty() {
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(icons.search, Style::default().fg(theme.accent)),
                Span::styled(state.search.value.clone(), Style::default().fg(theme.text)),
            ])),
            search,
        );
    } else {
        frame.render_widget(
            Paragraph::new(format!("{}Press / to search…", icons.search))
                .style(Style::default().fg(theme.text_muted)),
            search,
        );
    }

    let show_divider = inner.height >= 4;
    if show_divider {
        let div_area = Rect {
            y: inner.y + 1,
            height: 1,
            ..inner
        };
        render_divider(frame, div_area, theme, icons);
    }

    let header_rows = 1 + u16::from(show_divider);
    let body = Rect {
        y: inner.y + header_rows,
        height: inner.height - header_rows,
        ..inner
    };
    if state.entries.is_empty() {
        ui.hit_map.wordbook_list = None;
        let (message, color) = if state.entries_loading || state.search_deadline.is_some() {
            (format!("{spinner} Loading entries…"), theme.warning)
        } else if !app.vocabd_online {
            (
                format!("{} konyac-vocabd offline · r Refresh", icons.offline),
                theme.error,
            )
        } else if !state.supported {
            (
                format!("{}Unsupported vocabd API", icons.warn),
                theme.warning,
            )
        } else if !state.search.value.is_empty() {
            (
                format!("{}No matching entries", icons.search),
                theme.text_muted,
            )
        } else {
            (format!("{}No entries", icons.empty), theme.text_muted)
        };
        render_empty_state(frame, body, message, color);
        return;
    }

    let rows = usize::from(body.height);
    let view = &mut ui.wordbook_list_view;
    view.first = view
        .first
        .max((state.selected + 1).saturating_sub(rows))
        .min(state.selected)
        .min(state.entries.len().saturating_sub(rows));
    let key = (
        state.entries_gen,
        view.first,
        rows,
        body.width,
        icons.mode,
        theme.key,
    );
    let caret_w = icons.caret.width() + 1;
    let total_w = usize::from(body.width);
    if !matches!(&view.cache, Some(cache) if cache.key == key) {
        let cached_rows = state
            .entries
            .iter()
            .skip(view.first)
            .take(rows)
            .map(|entry| {
                let badge = match entry.status {
                    EntryStatus::Mastered => Some((icons.mastered, theme.success)),
                    EntryStatus::Suspended => Some((icons.suspended, theme.text_muted)),
                    EntryStatus::Learning => None,
                };
                let badge_w = badge
                    .filter(|_| total_w >= 20)
                    .map_or(0, |(glyph, _)| 1 + glyph.width());
                let text_w = total_w.saturating_sub(caret_w + badge_w);
                let lemma_fit = truncate_to_width(&entry.lemma, text_w);
                let mut used = caret_w + lemma_fit.width();
                let gloss_raw = entry.primary_gloss.as_deref().unwrap_or_default();
                let rem_w = text_w.saturating_sub(lemma_fit.width());
                let gloss_fit = if !gloss_raw.is_empty() && rem_w >= 3 {
                    let text = format!("  {}", truncate_to_width(gloss_raw, rem_w - 2));
                    used += text.width();
                    text
                } else {
                    String::new()
                };
                let mut spans = vec![
                    Span::styled(lemma_fit, Style::default().fg(theme.text)),
                    Span::styled(gloss_fit, Style::default().fg(theme.text_muted)),
                ];
                let pad = total_w.saturating_sub(used + badge_w);
                if pad > 0 {
                    spans.push(Span::raw(" ".repeat(pad)));
                }
                if let Some((glyph, color)) = badge.filter(|_| badge_w > 0) {
                    spans.push(Span::styled(
                        format!(" {glyph}"),
                        Style::default().fg(color),
                    ));
                }
                Line::from(spans)
            })
            .collect();
        view.cache = Some(EntryListCache {
            key,
            rows: cached_rows,
        });
    }
    let mut lines = view.cache.as_ref().expect("list cache").rows.clone();
    for (index, line) in lines.iter_mut().enumerate() {
        let selected = view.first + index == state.selected;
        let prefix = if selected {
            let mark = if icons.mode == crate::config::IconMode::Ascii {
                icons.caret
            } else {
                super::widgets::tabs::bar_glyph(icons)
            };
            Span::styled(
                format!("{mark} "),
                Style::default()
                    .fg(theme.accent)
                    .bg(theme.selection_bg)
                    .add_modifier(Modifier::BOLD),
            )
        } else {
            Span::raw(" ".repeat(caret_w))
        };
        line.spans.insert(0, prefix);
        if selected {
            line.spans[1].style = theme.selection_style();
            line.spans[2].style = Style::default()
                .fg(theme.text_secondary)
                .bg(theme.selection_bg);
            line.style = Style::default().bg(theme.selection_bg);
        }
    }
    let row_count = lines.len();
    frame.render_widget(Paragraph::new(lines), body);
    ui.hit_map.wordbook_list = Some(ListHitArea {
        rect: body,
        first_row: view.first,
        row_count,
    });
}

fn render_detail(frame: &mut Frame, area: Rect, app: &App, ui: &mut UiState, theme: &Theme) {
    ui.hit_map.wordbook_detail = Some(area);
    let icons = icons_for(app);
    let spinner = icons.spinner(app.spinner_tick);
    let state = &app.vocab;
    let detail_meta = state.selected_detail.as_ref().map(|entry| {
        format!(
            "{} {} {}",
            entry.source_lang, icons.arrow, entry.target_lang
        )
    });
    let block = card_block(
        panel_title(
            icons.detail,
            "Entry Detail",
            detail_meta.as_deref().map(|meta| (meta, theme.text_muted)),
            false,
            theme,
        ),
        false,
        theme,
        icons,
    );
    let inner = pad_card_inner(block.inner(area));
    frame.render_widget(block, area);
    ui.metrics.vocab_detail_height = inner.height;
    let Some(entry) = &state.selected_detail else {
        if !state.entries.is_empty() {
            let (message, color) = if state.detail_loading {
                (format!("{spinner} Loading detail…"), theme.warning)
            } else {
                (
                    format!("{}Entry detail unavailable", icons.warn),
                    theme.text_muted,
                )
            };
            render_empty_state(frame, inner, message, color);
        }
        return;
    };
    let tip = Some(state.selected_tip_index).filter(|&index| index < entry.tips.len());
    let detail_gen = state.detail_gen;
    let scroll = state.detail_scroll;
    let cache = ensure_detail_cache(
        &mut ui.wordbook_detail_cache,
        entry,
        detail_gen,
        inner.width,
        theme,
        icons,
        tip,
        true,
    );
    let max_s = max_scroll(cache.lines.len(), inner.height);
    let eff_scroll = scroll.min(max_s);
    ui.metrics.vocab_detail_max_scroll = max_s;
    render_lines(frame, inner, &cache.lines, eff_scroll);
    render_scrollbar(
        frame,
        area,
        cache.lines.len(),
        usize::from(inner.height),
        eff_scroll,
        theme,
        icons,
    );
}

#[allow(clippy::too_many_arguments)]
pub(super) fn ensure_detail_cache<'a>(
    cache: &'a mut Option<DetailCache>,
    entry: &crate::client::vocabd::EntryDetail,
    detail_gen: u64,
    width: u16,
    theme: &Theme,
    icons: crate::ui::icons::IconSet,
    tip: Option<usize>,
    show_review: bool,
) -> &'a DetailCache {
    if !matches!(
        cache,
        Some(c)
            if c.detail_gen == detail_gen
                && c.width == width
                && c.theme == theme.key
                && c.icon_mode == icons.mode
                && c.tip == tip
    ) {
        *cache = Some(DetailCache {
            width,
            theme: theme.key,
            icon_mode: icons.mode,
            tip,
            detail_gen,
            lines: format_entry_detail(entry, width, theme, icons, tip, show_review),
        });
    }
    cache.as_ref().expect("detail cache")
}

pub(super) fn max_scroll(lines: usize, height: u16) -> u16 {
    u16::try_from(lines.saturating_sub(usize::from(height))).unwrap_or(u16::MAX)
}

pub(super) fn render_lines(frame: &mut Frame, area: Rect, lines: &[Line<'static>], scroll: u16) {
    let visible: Vec<_> = lines
        .iter()
        .skip(usize::from(scroll))
        .take(usize::from(area.height))
        .cloned()
        .collect();
    frame.render_widget(Paragraph::new(visible), area);
}
