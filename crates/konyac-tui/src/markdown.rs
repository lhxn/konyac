use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span, Text};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// Strips terminal control characters (ESC, C0 except \n/\t, C1) so untrusted
/// model output can never inject terminal escape sequences.
pub fn sanitize_terminal_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '\n' => out.push('\n'),
            '\t' => out.push_str("    "),
            '\r' => {}
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

pub fn render_markdown(raw: &str, width: u16, accent: Color) -> Text<'static> {
    let sanitized = sanitize_terminal_text(raw);
    let max_width = width.max(1) as usize;
    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut fence = None;
    for line in sanitized.split('\n') {
        render_line(line, max_width, accent, &mut fence, &mut lines);
    }
    Text::from(lines)
}

/// Keeps the rendered lines and parser state through the last complete input line.
#[derive(Debug, Default)]
pub struct IncrementalMarkdownCache {
    source: String,
    options: Option<(u16, Color)>,
    rendered: Text<'static>,
    stable_bytes: usize,
    stable_lines: usize,
    stable_fence: Option<char>,
}

impl IncrementalMarkdownCache {
    pub fn update_and_render(&mut self, text: &str, width: u16, accent: Color) -> &Text<'static> {
        let width = width.max(1);
        let options = Some((width, accent));
        if self.options == options && self.source == text {
            return &self.rendered;
        }
        if self.options != options || !text.starts_with(&self.source[..self.stable_bytes]) {
            self.options = options;
            self.stable_bytes = 0;
            self.stable_lines = 0;
            self.stable_fence = None;
        }

        self.source.truncate(self.stable_bytes);
        self.source.push_str(&text[self.stable_bytes..]);
        self.rendered.lines.truncate(self.stable_lines);

        let tail = &text[self.stable_bytes..];
        let mut lines = tail.split('\n').peekable();
        while let Some(line) = lines.next() {
            let mut fence = self.stable_fence;
            render_line(
                &sanitize_terminal_text(line),
                usize::from(width),
                accent,
                &mut fence,
                &mut self.rendered.lines,
            );
            // A trailing fragment can change interpretation when more bytes arrive.
            if lines.peek().is_some() {
                self.stable_bytes += line.len() + 1;
                self.stable_lines = self.rendered.lines.len();
                self.stable_fence = fence;
            }
        }
        &self.rendered
    }
}

fn render_line(
    raw_line: &str,
    max_width: usize,
    accent: Color,
    fence: &mut Option<char>,
    lines: &mut Vec<Line<'static>>,
) {
    let trimmed = raw_line.trim_start();
    let delimiter = if trimmed.starts_with("```") {
        Some('`')
    } else if trimmed.starts_with("~~~") {
        Some('~')
    } else {
        None
    };
    if let Some(delimiter) = delimiter
        && (fence.is_none() || *fence == Some(delimiter))
    {
        let opening = fence.is_none();
        *fence = opening.then_some(delimiter);
        let lang = trimmed.trim_start_matches(delimiter).trim();
        let marker = if opening && !lang.is_empty() {
            format!("─── {lang} ───")
        } else {
            "──────────".to_string()
        };
        lines.extend(wrap_spans(
            vec![Span::styled(marker, Style::default().fg(Color::DarkGray))],
            max_width,
            "",
        ));
        return;
    }

    if fence.is_some() {
        lines.extend(wrap_spans(
            vec![Span::styled(
                raw_line.to_string(),
                Style::default().fg(Color::Green),
            )],
            max_width,
            if max_width > 4 { "  " } else { "" },
        ));
        return;
    }

    if raw_line.trim().is_empty() {
        lines.push(Line::default());
        return;
    }

    if let Some(rest) = raw_line.strip_prefix("### ") {
        lines.extend(wrap_inline(
            rest,
            max_width,
            Style::default().fg(accent).add_modifier(Modifier::BOLD),
            "",
        ));
    } else if let Some(rest) = raw_line.strip_prefix("## ") {
        lines.extend(wrap_inline(
            rest,
            max_width,
            Style::default().fg(accent).add_modifier(Modifier::BOLD),
            "",
        ));
    } else if let Some(rest) = raw_line.strip_prefix("# ") {
        lines.extend(wrap_inline(
            rest,
            max_width,
            Style::default()
                .fg(accent)
                .add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
            "",
        ));
    } else if let Some(rest) = trimmed.strip_prefix("> ") {
        let prefix_w = if max_width > 3 { 2 } else { 0 };
        let mut quote_lines = wrap_inline(
            rest,
            max_width.saturating_sub(prefix_w).max(1),
            Style::default()
                .fg(Color::Gray)
                .add_modifier(Modifier::ITALIC),
            "",
        );
        if prefix_w > 0 {
            for ql in &mut quote_lines {
                let mut new_spans = vec![Span::styled("│ ", Style::default().fg(accent))];
                new_spans.append(&mut ql.spans);
                ql.spans = new_spans;
            }
        }
        lines.extend(quote_lines);
    } else if let Some(rest) = trimmed
        .strip_prefix("- ")
        .or_else(|| trimmed.strip_prefix("* "))
    {
        let indent_len = (raw_line.len() - trimmed.len()).min(max_width.saturating_sub(4));
        let prefix = format!("{}• ", " ".repeat(indent_len));
        let pwidth = prefix.width();
        if pwidth >= max_width {
            lines.extend(wrap_inline(rest, max_width, Style::default(), ""));
        } else {
            let cont = " ".repeat(pwidth);
            let mut item_lines = wrap_inline(rest, max_width - pwidth, Style::default(), "");
            for (idx, il) in item_lines.iter_mut().enumerate() {
                let p = if idx == 0 {
                    Span::styled(prefix.clone(), Style::default().fg(accent))
                } else {
                    Span::raw(cont.clone())
                };
                il.spans.insert(0, p);
            }
            lines.extend(item_lines);
        }
    } else {
        lines.extend(wrap_inline(raw_line, max_width, Style::default(), ""));
    }
}

pub fn wrap_plain_text(raw: &str, width: u16) -> Vec<String> {
    let sanitized = sanitize_terminal_text(raw);
    let max_width = width.max(1) as usize;
    let mut out = Vec::new();
    for line in sanitized.split('\n') {
        if line.is_empty() {
            out.push(String::new());
            continue;
        }
        let mut cur = String::new();
        let mut cur_w = 0usize;
        for g in line.graphemes(true) {
            let gw = g.width();
            if cur_w + gw > max_width && !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
                cur_w = 0;
            }
            cur.push_str(g);
            cur_w += gw;
        }
        out.push(cur);
    }
    if out.is_empty() {
        out.push(String::new());
    }
    out
}

fn wrap_inline(text: &str, max_width: usize, base: Style, prefix: &str) -> Vec<Line<'static>> {
    let spans = parse_inline_spans(text, base);
    wrap_spans(spans, max_width, prefix)
}

fn parse_inline_spans(text: &str, base: Style) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0usize;
    let mut buf = String::new();

    let flush_buf = |buf: &mut String, spans: &mut Vec<Span<'static>>, style: Style| {
        if !buf.is_empty() {
            spans.push(Span::styled(std::mem::take(buf), style));
        }
    };

    while i < chars.len() {
        if chars[i] == '`'
            && let Some(end_rel) = chars[i + 1..].iter().position(|&c| c == '`')
        {
            flush_buf(&mut buf, &mut spans, base);
            let code: String = chars[i + 1..i + 1 + end_rel].iter().collect();
            spans.push(Span::styled(
                code,
                base.fg(Color::Yellow).add_modifier(Modifier::BOLD),
            ));
            i += end_rel + 2;
            continue;
        }
        if i + 1 < chars.len()
            && chars[i] == '*'
            && chars[i + 1] == '*'
            && let Some(end_rel) = chars[i + 2..].windows(2).position(|w| w == ['*', '*'])
        {
            flush_buf(&mut buf, &mut spans, base);
            let inner: String = chars[i + 2..i + 2 + end_rel].iter().collect();
            spans.push(Span::styled(inner, base.add_modifier(Modifier::BOLD)));
            i += end_rel + 4;
            continue;
        }
        if chars[i] == '*'
            && let Some(end_rel) = chars[i + 1..].iter().position(|&c| c == '*')
            && end_rel > 0
        {
            flush_buf(&mut buf, &mut spans, base);
            let inner: String = chars[i + 1..i + 1 + end_rel].iter().collect();
            spans.push(Span::styled(inner, base.add_modifier(Modifier::ITALIC)));
            i += end_rel + 2;
            continue;
        }
        buf.push(chars[i]);
        i += 1;
    }
    flush_buf(&mut buf, &mut spans, base);
    if spans.is_empty() {
        spans.push(Span::styled(String::new(), base));
    }
    spans
}

pub fn wrap_spans(spans: Vec<Span<'static>>, max_width: usize, prefix: &str) -> Vec<Line<'static>> {
    let max_width = max_width.max(1);
    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut current: Vec<Span<'static>> = Vec::new();
    let mut current_w = 0usize;

    if !prefix.is_empty() && prefix.width() < max_width {
        current_w = prefix.width();
        current.push(Span::raw(prefix.to_string()));
    }

    for span in spans {
        let style = span.style;
        let mut piece = String::new();
        for g in span.content.graphemes(true) {
            let gw = g.width();
            if current_w + gw > max_width && (current_w > 0 || !piece.is_empty()) {
                if !piece.is_empty() {
                    current.push(Span::styled(std::mem::take(&mut piece), style));
                }
                lines.push(Line::from(std::mem::take(&mut current)));
                current_w = 0;
            }
            piece.push_str(g);
            current_w += gw;
        }
        if !piece.is_empty() {
            current.push(Span::styled(piece, style));
        }
    }

    if !current.is_empty() || lines.is_empty() {
        lines.push(Line::from(current));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn incremental_render_matches_every_stream_prefix() {
        let input = "# Heading\n\nPlain **bold** `code` 中\r\n  - list item\n> _quote_\n\
                     ```rust\n\tfn main() {}\n~~~\n\x1b[31m中\n```\n\
                     ~~~text\n# literal\n```\n~~~\n* item\n";
        for width in [0, 4, 12, 80] {
            let mut cache = IncrementalMarkdownCache::default();
            for end in input.char_indices().map(|(i, _)| i).chain([input.len()]) {
                let text = &input[..end];
                assert_eq!(
                    cache.update_and_render(text, width, Color::Cyan),
                    &render_markdown(text, width, Color::Cyan),
                    "prefix ending at {end}, width {width}"
                );
            }
        }
    }

    #[test]
    fn incremental_render_reuses_prefix_and_resets_for_edits_and_style_changes() {
        let mut cache = IncrementalMarkdownCache::default();
        let prefix = "~~ removed ~~\n~~~rust\n  code\n";
        cache.update_and_render(prefix, 80, Color::Cyan);
        assert_eq!(cache.stable_bytes, prefix.len());
        assert_eq!(cache.stable_fence, Some('~'));
        let prefix_storage = cache.rendered.lines[0].spans[0].content.as_ptr();
        let continued = format!("{prefix}# literal\n~~~\n# heading");
        let lines = &cache.update_and_render(&continued, 80, Color::Cyan).lines;
        assert_eq!(lines[0].spans[0].content.as_ptr(), prefix_storage);
        assert_eq!(lines[3].spans[1].style.fg, Some(Color::Green));
        assert_eq!(lines[5].spans[0].style.fg, Some(Color::Cyan));
        for (text, width, accent) in [
            (continued.as_str(), 6, Color::Cyan),
            (continued.as_str(), 6, Color::Yellow),
            ("edited\n# heading", 6, Color::Yellow),
            ("short", 6, Color::Yellow),
            ("", 6, Color::Yellow),
        ] {
            assert_eq!(
                cache.update_and_render(text, width, accent),
                &render_markdown(text, width, accent)
            );
        }
    }

    #[test]
    fn strips_terminal_escape_sequences() {
        let malicious = "hello \x1b[31mred\x1b[0m \x07world\u{009b}2J";
        let clean = sanitize_terminal_text(malicious);
        assert!(!clean.contains('\x1b'));
        assert!(!clean.contains('\x07'));
        assert!(!clean.contains('\u{009b}'));
        assert_eq!(clean, "hello [31mred[0m world2J");
    }

    #[test]
    fn wraps_cjk_wide_characters_within_narrow_columns() {
        let text = "中文测试宽字符自动折行检查";
        for w in [4u16, 8u16] {
            let rendered = render_markdown(text, w, Color::Cyan);
            for line in &rendered.lines {
                assert!(
                    line.width() <= w as usize,
                    "line exceeded width {w}: {line:?}"
                );
            }
        }
    }

    #[test]
    fn renders_inline_markdown_styles() {
        let rendered = render_markdown("**bold** and `code`", 40, Color::Cyan);
        let spans = &rendered.lines[0].spans;
        assert!(
            spans
                .iter()
                .any(|s| s.content == "bold" && s.style.add_modifier.contains(Modifier::BOLD))
        );
        assert!(
            spans
                .iter()
                .any(|s| s.content == "code" && s.style.fg == Some(Color::Yellow))
        );
    }
}
