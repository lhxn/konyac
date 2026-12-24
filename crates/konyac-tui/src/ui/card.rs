use crate::client::vocabd::{EntryDetail, EntryTip};
use crate::markdown::{render_markdown, wrap_spans};
use crate::schemas::{EntryKind, VocabCardOutput, normalize_lemma};
use crate::ui::icons::IconSet;
use crate::ui::theme::Theme;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

fn bold(color: Color) -> Style {
    Style::default().fg(color).add_modifier(Modifier::BOLD)
}

pub fn format_heading(
    lemma: &str,
    phonetic: &str,
    metadata: &str,
    width: u16,
    theme: &Theme,
) -> Vec<Line<'static>> {
    let mut spans = vec![Span::styled(lemma.to_owned(), bold(theme.accent))];
    if !phonetic.is_empty() {
        spans.push(Span::styled(
            format!("  {phonetic}"),
            Style::default().fg(theme.tip_badge),
        ));
    }
    if !metadata.is_empty() {
        spans.push(Span::styled(
            format!("  [{metadata}]"),
            Style::default().fg(theme.text_muted),
        ));
    }
    wrap_spans(spans, usize::from(width), "")
}

pub fn card_heading(
    card: &VocabCardOutput,
    source_lang: &str,
    width: u16,
    theme: &Theme,
) -> Vec<Line<'static>> {
    let metadata = format!("{source_lang} · {}", card.kind.as_str());
    format_heading(&card.lemma, &card.phonetic, &metadata, width, theme)
}

pub fn card_content(card: &VocabCardOutput, width: u16, theme: &Theme) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    let lemma = normalize_lemma(&card.lemma);
    let forms: Vec<&str> = card
        .forms
        .iter()
        .map(String::as_str)
        .filter(|form| {
            let normalized = normalize_lemma(form);
            !normalized.is_empty() && normalized != lemma
        })
        .collect();
    if !forms.is_empty() {
        lines.extend(wrap_spans(
            vec![Span::styled(
                format!("Forms: {}", forms.join(", ")),
                Style::default().fg(theme.text_muted),
            )],
            usize::from(width),
            "",
        ));
    }

    lines.extend(format_senses(card, width, theme));
    lines
}

fn format_senses(card: &VocabCardOutput, width: u16, theme: &Theme) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    let secondary = Style::default().fg(theme.text_secondary);
    for (index, sense) in card.iter_senses().enumerate() {
        lines.push(Line::default());
        let label = format!("{}. [{}] ", index + 1, sense.pos);
        lines.extend(wrap_spans(
            vec![
                Span::styled(label, bold(theme.accent)),
                Span::styled(sense.gloss.to_owned(), bold(theme.text)),
            ],
            usize::from(width),
            "",
        ));
        lines.extend(indented(
            vec![Span::raw(sense.definition.to_owned())],
            width,
            "   ",
        ));
        if !sense.usage_note.is_empty() {
            lines.extend(indented(
                vec![
                    Span::styled("Usage: ", bold(theme.tip_badge)),
                    Span::styled(sense.usage_note.to_owned(), secondary),
                ],
                width,
                "   ",
            ));
        }
        if !sense.collocations.is_empty() {
            lines.extend(indented(
                vec![
                    Span::styled("Collocations: ", bold(theme.info)),
                    Span::raw(sense.collocations.join(" · ")),
                ],
                width,
                "   ",
            ));
        }
        if !sense.examples.is_empty() {
            lines.extend(indented(
                vec![Span::styled("Examples:", bold(theme.accent))],
                width,
                "   ",
            ));
        }
        for example in sense.examples {
            lines.extend(indented(
                vec![
                    Span::styled("•", Style::default().fg(theme.insert_bg)),
                    Span::raw(format!(" {}", example.source)),
                ],
                width,
                "   ",
            ));
            lines.extend(indented(
                vec![Span::styled(example.translation.clone(), secondary)],
                width,
                "     ",
            ));
        }
    }
    lines
}

fn indented(spans: Vec<Span<'static>>, width: u16, indent: &'static str) -> Vec<Line<'static>> {
    let width = usize::from(width);
    if width <= indent.len() + 1 {
        return wrap_spans(spans, width, "");
    }
    let mut lines = wrap_spans(spans, width - indent.len(), "");
    for line in &mut lines {
        line.spans.insert(0, Span::raw(indent));
    }
    lines
}

pub fn format_entry_detail(
    entry: &EntryDetail,
    width: u16,
    theme: &Theme,
    icons: IconSet,
    selected_tip: Option<usize>,
    show_review: bool,
) -> Vec<Line<'static>> {
    let metadata = format!(
        "{} · {} {} {} · {} · r{}",
        entry.kind, entry.source_lang, icons.arrow, entry.target_lang, entry.status, entry.revision
    );
    let mut lines = format_heading(
        &entry.lemma,
        entry.phonetic.as_deref().unwrap_or_default(),
        &metadata,
        width,
        theme,
    );
    for (label, values) in [("Forms", &entry.forms), ("Tags", &entry.tags)] {
        if !values.is_empty() {
            lines.extend(wrap_spans(
                vec![Span::styled(
                    format!("{label}: {}", values.join(", ")),
                    Style::default().fg(theme.text_muted),
                )],
                usize::from(width),
                "",
            ));
        }
    }
    if show_review {
        let review = &entry.review;
        let due = review
            .due_at
            .map(|timestamp| {
                let seconds = timestamp / 1_000 - crate::history::now_unix_secs();
                if seconds <= 0 {
                    " · due now".to_owned()
                } else if seconds < 86_400 {
                    " · due within a day".to_owned()
                } else {
                    format!(" · due in {}d", seconds / 86_400)
                }
            })
            .unwrap_or_default();
        lines.extend(wrap_spans(
            vec![Span::styled(
                format!(
                    "{}Review: {:?} · {} reps · {} lapses{due}",
                    icons.review, review.state, review.reps, review.lapses
                ),
                Style::default().fg(theme.info),
            )],
            usize::from(width),
            "",
        ));
    }
    if let Some(card) = entry.to_card(EntryKind::Word) {
        lines.extend(format_senses(&card, width, theme));
    }
    lines.extend(tips_section(&entry.tips, width, theme, icons, selected_tip));
    lines
}

pub fn format_tips_section(
    tips: &[EntryTip],
    width: u16,
    theme: &Theme,
    icons: IconSet,
) -> Vec<Line<'static>> {
    tips_section(tips, width, theme, icons, None)
}

fn tips_section(
    tips: &[EntryTip],
    width: u16,
    theme: &Theme,
    icons: IconSet,
    selected: Option<usize>,
) -> Vec<Line<'static>> {
    if tips.is_empty() {
        return Vec::new();
    }
    let mut lines = vec![Line::default()];
    lines.extend(wrap_spans(
        vec![Span::styled(
            format!("{}Tips ({})", icons.tip, tips.len()),
            bold(theme.accent),
        )],
        usize::from(width),
        "",
    ));
    for (index, tip) in tips.iter().enumerate() {
        if index > 0 {
            lines.push(Line::default());
        }
        let mut heading = vec![Span::styled(
            format!("[{}]", tip.kind.as_str()),
            Style::default().fg(theme.tip_badge),
        )];
        if selected == Some(index) {
            let mark = if icons.mode == crate::config::IconMode::Ascii {
                "> "
            } else {
                "▎ "
            };
            heading.insert(0, Span::styled(mark, bold(theme.tip_badge)));
        }
        if let Some(title) = tip.title.as_deref().filter(|title| !title.is_empty()) {
            heading.push(Span::styled(format!(" {title}"), bold(theme.text)));
        }
        lines.extend(wrap_spans(heading, usize::from(width), ""));
        lines.extend(render_markdown(&tip.content, width, theme.accent).lines);
        lines.extend(wrap_spans(
            vec![Span::styled(
                tip.source.as_str(),
                Style::default().fg(theme.text_muted),
            )],
            usize::from(width),
            "",
        ));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{AccentColor, ThemeMode};
    use crate::schemas::parse_new_lemma_card_response;
    use serde_json::json;

    #[test]
    fn card_senses_keep_the_shared_styles_and_indentation() {
        let theme = Theme::resolve(ThemeMode::Dark, AccentColor::Cyan);
        let card = parse_new_lemma_card_response(
            &json!({
                "lemma": "run", "kind": "word", "phonetic": "/rʌn/", "forms": ["ran"],
                "senses": [
                    {
                        "pos": "verb", "gloss": "跑", "definition": "双脚快速移动",
                        "usage_note": "常见搭配", "collocations": ["run fast", "run a mile"],
                        "examples": [{"source": "I run daily.", "translation": "我每天跑步。"}]
                    },
                    {
                        "pos": "noun", "gloss": "跑步", "definition": "一次跑步活动",
                        "usage_note": "", "collocations": [], "examples": []
                    }
                ]
            })
            .to_string(),
        )
        .unwrap();

        let heading = card_heading(&card, "en", 80, &theme);
        assert_eq!(heading[0].spans[0], Span::styled("run", bold(Color::Cyan)));
        assert_eq!(heading[0].spans[1].style.fg, Some(Color::Yellow));
        assert_eq!(heading[0].spans[2].style.fg, Some(Color::DarkGray));

        let lines = card_content(&card, 80, &theme);
        let first_sense = &lines[2].spans;
        assert_eq!(
            first_sense[0],
            Span::styled("1. [verb] ", bold(Color::Cyan))
        );
        assert_eq!(first_sense[1], Span::styled("跑", bold(Color::White)));
        assert_eq!(lines[0].spans[0].style.fg, Some(Color::DarkGray));
        assert_eq!(
            lines[3].spans,
            [Span::raw("   "), Span::raw("双脚快速移动")]
        );
        assert_eq!(lines[4].spans[1].style, bold(Color::Yellow));
        assert_eq!(lines[4].spans[2].style.fg, Some(Color::Gray));
        assert_eq!(lines[5].spans[1].style, bold(theme.info));
        assert_eq!(lines[5].spans[2].content, "run fast · run a mile");
        assert_eq!(lines[7].spans[0].content, "   ");
        assert_eq!(lines[7].spans[1].content, "•");
        assert_eq!(lines[7].spans[1].style.fg, Some(Color::Green));
        assert_eq!(lines[8].spans[0].content, "     ");
        assert_eq!(lines[8].spans[1].style.fg, Some(Color::Gray));
        assert_eq!(lines[9], Line::default());
        assert_eq!(lines[10].spans[0].content, "2. [noun] ");

        let narrow = card_content(&card, 12, &theme);
        assert!(narrow.iter().all(|line| line.width() <= 12));
        assert!(
            narrow
                .iter()
                .any(|line| line.spans.first() == Some(&Span::raw("     ")))
        );
    }
}
