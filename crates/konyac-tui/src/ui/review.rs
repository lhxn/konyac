use super::card::format_heading;
use super::icons_for;
use super::state::UiState;
use super::theme::Theme;
use super::truncate_to_width;
use super::widgets::empty::render_empty_state;
use super::widgets::panel::{
    card_block, pad_card_inner_v, panel_title, render_divider, render_scrollbar,
};
use super::wordbook::{ensure_detail_cache, max_scroll, render_lines};
use crate::app::App;
use crate::client::vocabd::RatingPreviews;
use crate::vocab::ReviewUiState;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};
use unicode_width::UnicodeWidthStr;

pub fn render(frame: &mut Frame, workspace: Rect, app: &App, ui: &mut UiState, theme: &Theme) {
    let icons = icons_for(app);
    let has_focus = app.overlay.is_none();
    let due_meta = (app.vocab.due_count > 0).then(|| format!("{} due", app.vocab.due_count));
    let block = card_block(
        panel_title(
            icons.review,
            "FSRS Review",
            due_meta.as_deref().map(|meta| (meta, theme.text_muted)),
            has_focus,
            theme,
        ),
        has_focus,
        theme,
        icons,
    );
    let inner = pad_card_inner_v(block.inner(workspace), false);
    frame.render_widget(block, workspace);
    if inner.is_empty() {
        return;
    }

    let ratings = app
        .vocab
        .due
        .as_ref()
        .map(|card| rating_labels(&card.previews, theme));
    // Reserve enough rows for both phases, using the same labels before and after reveal.
    let fits = |columns| {
        ratings.as_ref().is_none_or(|ratings| {
            ratings.chunks(columns).all(|row| {
                row.iter().map(Span::width).sum::<usize>() + 2 * (row.len() - 1)
                    <= usize::from(inner.width)
            })
        })
    };
    let columns = if fits(4) {
        4
    } else if fits(2) {
        2
    } else {
        1
    };
    let rows = (4_u16 / columns as u16)
        .max(2)
        .min(inner.height.saturating_sub(2));
    let [body, divider, actions] = Layout::vertical([
        Constraint::Min(0),
        Constraint::Length(u16::from(rows > 0)),
        Constraint::Length(rows),
    ])
    .areas(inner);
    if rows > 0 {
        render_divider(frame, divider, theme, icons);
    }

    ui.hit_map.review_card = Some(body);
    ui.metrics.vocab_review_height = body.height;

    let spinner = icons.spinner(app.spinner_tick);
    let state = &app.vocab;
    if let Some(card) = &state.due {
        if matches!(state.review, ReviewUiState::Hidden) {
            let front_meta = format!(
                "{} · {} {} {}",
                card.entry.kind, card.entry.source_lang, icons.arrow, card.entry.target_lang
            );
            let mut front = format_heading(
                &card.entry.lemma,
                card.entry.phonetic.as_deref().unwrap_or_default(),
                &front_meta,
                body.width,
                theme,
            );
            if body.height >= 3 {
                front.push(Line::default());
                front.push(Line::styled(
                    truncate_to_width(
                        &format!("{}Press Space or Enter to reveal answer", icons.reveal),
                        usize::from(body.width),
                    ),
                    Style::default().fg(theme.text_muted),
                ));
            }
            ui.metrics.vocab_review_max_scroll = 0;
            render_lines(frame, body, &front, 0);
        } else {
            let cache = ensure_detail_cache(
                &mut ui.review_detail_cache,
                &card.entry,
                state.due_gen,
                body.width,
                theme,
                icons,
                None,
                false,
            );
            let max_s = max_scroll(cache.lines.len(), body.height);
            let eff_scroll = state.review_scroll.min(max_s);
            ui.metrics.vocab_review_max_scroll = max_s;
            render_lines(frame, body, &cache.lines, eff_scroll);
            render_scrollbar(
                frame,
                workspace,
                cache.lines.len(),
                usize::from(body.height),
                eff_scroll,
                theme,
                icons,
            );
        }
    } else {
        ui.metrics.vocab_review_max_scroll = 0;
        let (message, color) = if state.due_loading {
            (format!("{spinner} Loading due cards…"), theme.warning)
        } else if !app.vocabd_online {
            (
                format!("{} konyac-vocabd offline · [r] Refresh", icons.offline),
                theme.error,
            )
        } else if !state.supported {
            (
                format!("{}Unsupported vocabd API", icons.warn),
                theme.warning,
            )
        } else {
            (format!("{} No reviews due", icons.done_all), theme.success)
        };
        render_empty_state(frame, body, message, color);
    }

    match &state.review {
        ReviewUiState::Empty => {}
        ReviewUiState::Hidden => {
            let hidden = Line::from(vec![
                Span::styled(
                    "[Space]",
                    Style::default()
                        .fg(theme.accent)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(" Reveal Answer  ", Style::default().fg(theme.text)),
                Span::styled(
                    "[m]",
                    Style::default()
                        .fg(theme.success)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(" Master  ", Style::default().fg(theme.text_secondary)),
                Span::styled(
                    "[S]",
                    Style::default()
                        .fg(theme.warning)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(" Suspend", Style::default().fg(theme.text_secondary)),
            ]);
            frame.render_widget(Paragraph::new(hidden).wrap(Wrap { trim: true }), actions);
        }
        ReviewUiState::Revealed => {
            if let Some(ratings) = ratings {
                let (lines, hits) = rating_lines(&ratings, columns, actions);
                ui.hit_map.review_ratings = hits;
                frame.render_widget(Paragraph::new(lines), actions);
            }
        }
        ReviewUiState::Submitting(_) => frame.render_widget(
            Paragraph::new(format!("{spinner} Saving…")).style(Style::default().fg(theme.warning)),
            actions,
        ),
        ReviewUiState::FailedRetry(_, error) => {
            let lines = vec![
                Line::from(vec![
                    Span::styled(icons.err, Style::default().fg(theme.error)),
                    Span::styled(
                        "[Enter/R]",
                        Style::default()
                            .fg(theme.error)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(" Retry", Style::default().fg(theme.text)),
                ]),
                Line::styled(
                    truncate_to_width(error, usize::from(actions.width)),
                    Style::default().fg(theme.error),
                ),
            ];
            frame.render_widget(Paragraph::new(lines), actions);
        }
    }
}

fn rating_labels(previews: &RatingPreviews, theme: &Theme) -> [Span<'static>; 4] {
    [
        ("[1] Again", previews.again.interval_days, theme.error),
        ("[2] Hard", previews.hard.interval_days, theme.warning),
        ("[3] Good", previews.good.interval_days, theme.success),
        ("[4] Easy", previews.easy.interval_days, theme.info),
    ]
    .map(|(rating, days, color)| {
        Span::styled(
            format!("{rating} ({days}d)"),
            Style::default().fg(color).add_modifier(Modifier::BOLD),
        )
    })
}

fn rating_lines(
    ratings: &[Span<'static>; 4],
    columns: usize,
    actions_area: Rect,
) -> (Vec<Line<'static>>, Vec<(Rect, u8)>) {
    let mut hits = Vec::with_capacity(4);
    let mut rating_num = 1u8;
    let lines = ratings
        .chunks(columns)
        .enumerate()
        .map(|(row_idx, chunk)| {
            let mut spans = Vec::new();
            let mut x_cursor = 0usize;
            for (index, rating) in chunk.iter().enumerate() {
                if index != 0 {
                    spans.push(Span::raw("  "));
                    x_cursor += 2;
                }
                let w = rating.content.width();
                let y = actions_area.y.saturating_add(row_idx as u16);
                let x = actions_area.x.saturating_add(x_cursor as u16);
                if y < actions_area.bottom() && x < actions_area.right() {
                    let clamped_w = (w as u16).min(actions_area.right().saturating_sub(x));
                    hits.push((Rect::new(x, y, clamped_w, 1), rating_num));
                }
                rating_num += 1;
                x_cursor += w;
                spans.push(rating.clone());
            }
            Line::from(spans)
        })
        .collect();
    (lines, hits)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::{Cli, InitialCapture};
    use crate::client::vocabd::{DueCard, EntryDetail, RatingPreview, ReviewPhase, ReviewRating};
    use crate::config::{AccentColor, ThemeMode, TuiConfig};
    use clap::Parser;
    use ratatui::buffer::Buffer;
    use ratatui::{Terminal, backend::TestBackend};

    #[test]
    fn hidden_and_revealed_keep_the_same_full_workspace_border() {
        let cli = Cli::parse_from(["konyac-tui", "--review"]);
        let mut app = App::new(&cli, TuiConfig::default(), InitialCapture::default());
        let theme = Theme::resolve(ThemeMode::Dark, AccentColor::Cyan);
        let preview = |rating| RatingPreview {
            rating,
            next_state: ReviewPhase::Learning,
            next_due_at: 0,
            interval_days: 3,
        };
        app.vocab.due = Some(DueCard {
            entry: EntryDetail {
                lemma: "ring".into(),
                ..Default::default()
            },
            previews: RatingPreviews {
                again: preview(ReviewRating::Again),
                hard: preview(ReviewRating::Hard),
                good: preview(ReviewRating::Good),
                easy: preview(ReviewRating::Easy),
            },
        });

        for width in [28, 68, 108] {
            let mut ui_state = UiState::default();
            let mut term = Terminal::new(TestBackend::new(width, 18)).unwrap();
            let workspace = Rect::new(0, 1, width, 16);
            let draw = |term: &mut Terminal<TestBackend>, app: &App, ui_state: &mut UiState| {
                term.draw(|f| render(f, workspace, app, ui_state, &theme))
                    .unwrap();
            };
            let border = |buffer: &Buffer| {
                let row = |y| {
                    (0..width)
                        .map(|x| buffer[(x, y)].symbol())
                        .collect::<String>()
                };
                (row(workspace.y), row(workspace.bottom() - 1))
            };
            app.vocab.review = ReviewUiState::Hidden;
            draw(&mut term, &app, &mut ui_state);
            let hidden = border(term.backend().buffer());
            let body_height = ui_state.metrics.vocab_review_height;
            app.vocab.review = ReviewUiState::Revealed;
            draw(&mut term, &app, &mut ui_state);

            assert_eq!(border(term.backend().buffer()), hidden);
            assert!(hidden.0.contains("FSRS Review"));
            assert_eq!(ui_state.metrics.vocab_review_height, body_height);
            assert_eq!(ui_state.hit_map.review_ratings.len(), 4);
            let rendered = term
                .backend()
                .buffer()
                .content
                .iter()
                .map(|cell| cell.symbol())
                .collect::<String>();
            for label in ["[1] Again", "[2] Hard", "[3] Good", "[4] Easy"] {
                assert!(rendered.contains(label), "{width} columns: {label}");
            }
        }
    }
}
