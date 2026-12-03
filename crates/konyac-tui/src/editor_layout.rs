use std::borrow::Cow;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// Single source of truth for wrapping, viewport scrolling, cursor positioning,
/// and vertical cursor navigation in plain-text multi-line editors.
#[derive(Debug, Clone)]
pub struct WrappedEditorLayout {
    lines: Vec<String>,
    /// Visual `(row, col)` for each original grapheme boundary `0..=grapheme_count`.
    positions: Vec<(usize, usize)>,
    /// Line-index table of `(grapheme_idx, visual_col)` entries per visual row for vertical movement.
    row_entries: Vec<Vec<(usize, usize)>>,
}

impl WrappedEditorLayout {
    pub fn build(text: &str, max_width: u16) -> Self {
        let width = (max_width.max(1)) as usize;
        let mut lines: Vec<String> = vec![String::new()];
        let mut positions: Vec<(usize, usize)> = Vec::new();
        let mut row_entries: Vec<Vec<(usize, usize)>> = vec![Vec::new()];

        let mut row = 0usize;
        let mut col = 0usize;

        for (idx, g) in text.graphemes(true).enumerate() {
            if g == "\r\n" || g == "\n" || g == "\r" {
                // If current line already reached `max_width`, break visually once and share `(row + 1, 0)`
                // between the pre-newline boundary and post-newline position without inserting a blank row.
                if col >= width {
                    row += 1;
                    col = 0;
                    lines.push(String::new());
                    row_entries.push(Vec::new());
                    positions.push((row, 0));
                    row_entries[row].push((idx, 0));
                } else {
                    positions.push((row, col));
                    row_entries[row].push((idx, col));
                    row += 1;
                    col = 0;
                    lines.push(String::new());
                    row_entries.push(Vec::new());
                }
                continue;
            }

            let expanded = sanitize_grapheme(g);
            let gw = expanded.width().max(usize::from(!expanded.is_empty()));

            if col + gw > width && col > 0 {
                row += 1;
                col = 0;
                lines.push(String::new());
                row_entries.push(Vec::new());
            }

            positions.push((row, col));
            row_entries[row].push((idx, col));
            lines[row].push_str(&expanded);
            col += gw;
        }

        // Handle end-of-text cursor boundary: if cursor sits flush at the right margin (`col >= width`),
        // advance to `(row + 1, 0)` so the terminal cursor never sits on top of the last (possibly wide) glyph.
        let (end_row, end_col) = if col >= width {
            let next_row = row + 1;
            if lines.len() <= next_row {
                lines.push(String::new());
                row_entries.push(Vec::new());
            }
            (next_row, 0)
        } else {
            (row, col)
        };
        row_entries[end_row].push((positions.len(), end_col));
        positions.push((end_row, end_col));

        Self {
            lines,
            positions,
            row_entries,
        }
    }

    /// Counts source graphemes, including line breaks and expanded tabs.
    pub fn grapheme_count(&self) -> usize {
        self.positions.len() - 1
    }

    pub fn lines(&self) -> &[String] {
        &self.lines
    }

    pub fn visual_rows(&self) -> usize {
        self.lines.len().max(1)
    }

    pub fn cursor_pos(&self, grapheme_idx: usize) -> (usize, usize) {
        let clamped = grapheme_idx.min(self.positions.len().saturating_sub(1));
        self.positions[clamped]
    }

    /// Moves `delta_rows` visually (e.g. `-1` for Up, `+1` for Down), preserving `preferred_col`.
    /// Returns `(new_grapheme_idx, effective_preferred_col)`.
    pub fn move_vertical(
        &self,
        grapheme_idx: usize,
        delta_rows: isize,
        preferred_col: Option<usize>,
    ) -> (usize, usize) {
        let (cur_row, cur_col) = self.cursor_pos(grapheme_idx);
        let goal_col = preferred_col.unwrap_or(cur_col);
        let max_row = self.row_entries.len().saturating_sub(1) as isize;
        let target_row = (cur_row as isize + delta_rows).clamp(0, max_row) as usize;
        if target_row == cur_row {
            return (
                grapheme_idx.min(self.positions.len().saturating_sub(1)),
                goal_col,
            );
        }

        let entries = &self.row_entries[target_row];
        if entries.is_empty() {
            return (
                graphemes_before_row(&self.row_entries, target_row),
                goal_col,
            );
        }

        let mut best_idx = entries[0].0;
        let mut best_dist = entries[0].1.abs_diff(goal_col);
        for &(idx, col) in entries.iter().skip(1) {
            let dist = col.abs_diff(goal_col);
            if dist < best_dist || (dist == best_dist && col <= goal_col) {
                best_idx = idx;
                best_dist = dist;
            }
        }
        (best_idx, goal_col)
    }

    /// Logical start of the line containing `grapheme_idx`.
    pub fn line_home(text: &str, grapheme_idx: usize) -> usize {
        let graphemes: Vec<&str> = text.graphemes(true).collect();
        let mut idx = grapheme_idx.min(graphemes.len());
        while idx > 0 {
            let g = graphemes[idx - 1];
            if g == "\n" || g == "\r\n" || g == "\r" {
                break;
            }
            idx -= 1;
        }
        idx
    }

    /// Logical end of the line containing `grapheme_idx`.
    pub fn line_end(text: &str, grapheme_idx: usize) -> usize {
        let graphemes: Vec<&str> = text.graphemes(true).collect();
        let mut idx = grapheme_idx.min(graphemes.len());
        while idx < graphemes.len() {
            let g = graphemes[idx];
            if g == "\n" || g == "\r\n" || g == "\r" {
                break;
            }
            idx += 1;
        }
        idx
    }
}

fn graphemes_before_row(row_entries: &[Vec<(usize, usize)>], row: usize) -> usize {
    for r in (0..row).rev() {
        if let Some((idx, _)) = row_entries[r].last() {
            return idx + 1;
        }
    }
    0
}

fn sanitize_grapheme(g: &str) -> Cow<'_, str> {
    match g {
        "\t" => return Cow::Borrowed("    "),
        _ if !g.chars().any(char::is_control) => return Cow::Borrowed(g),
        _ => {}
    }
    let mut out = String::new();
    for ch in g.chars() {
        match ch {
            '\t' => out.push_str("    "),
            '\r' | '\n' => {}
            c if c.is_control() => out.push(' '),
            c => out.push(c),
        }
    }
    Cow::Owned(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caches_source_grapheme_count_across_wraps_and_sanitization() {
        let text = "e\u{0301}👩‍💻\r\n\t中\x07";
        for width in [0, 1, 4, 80] {
            let layout = WrappedEditorLayout::build(text, width);
            assert_eq!(layout.grapheme_count(), 6);
            assert_eq!(layout.cursor_pos(6), layout.cursor_pos(usize::MAX));
        }
        assert_eq!(WrappedEditorLayout::build("", 1).grapheme_count(), 0);
    }

    #[test]
    fn maps_tabs_cjk_combining_and_exact_width_wrap() {
        // Tab expands to 4 columns before 'a'
        let tab_layout = WrappedEditorLayout::build("\ta", 10);
        assert_eq!(tab_layout.lines(), &["    a"]);
        assert_eq!(tab_layout.cursor_pos(0), (0, 0));
        assert_eq!(tab_layout.cursor_pos(1), (0, 4));
        assert_eq!(tab_layout.cursor_pos(2), (0, 5));

        // CJK wide char at exact width 4 pushes cursor at boundary to next row (1, 0)
        // so caret never covers the second cell of '文'.
        let exact = WrappedEditorLayout::build("中文", 4);
        assert_eq!(exact.cursor_pos(0), (0, 0));
        assert_eq!(exact.cursor_pos(1), (0, 2));
        assert_eq!(exact.cursor_pos(2), (1, 0));
        assert_eq!(exact.visual_rows(), 2);

        // Combining mark stays 1 grapheme cluster
        let comb = WrappedEditorLayout::build("e\u{0301}x", 10);
        assert_eq!(comb.cursor_pos(1), (0, 1));
        assert_eq!(comb.cursor_pos(2), (0, 2));

        // Trailing newline adds an empty visual row at bottom
        let nl = WrappedEditorLayout::build("hi\n", 10);
        assert_eq!(nl.lines(), &["hi", ""]);
        assert_eq!(nl.cursor_pos(3), (1, 0));

        // 37 ASCII chars + '中\nq' in a 39-col editor: NO phantom blank row in `lines`,
        // boundary before '\n' (idx 38) shares `(1, 0)` with `'q'` (idx 39), staying strictly < 39.
        let full_cjk = format!("{}中\nq", "a".repeat(37));
        let full_layout = WrappedEditorLayout::build(&full_cjk, 39);
        assert_eq!(
            full_layout.lines(),
            &[format!("{}中", "a".repeat(37)), "q".into()]
        );
        assert_eq!(full_layout.cursor_pos(37), (0, 37));
        assert_eq!(full_layout.cursor_pos(38), (1, 0));
        assert_eq!(full_layout.cursor_pos(39), (1, 0));
        assert_eq!(full_layout.cursor_pos(40), (1, 1));
    }

    #[test]
    fn vertical_movement_preserves_preferred_col_and_home_end() {
        let text = "abcdef\nhi\n123456";
        let layout = WrappedEditorLayout::build(text, 20);

        // Start at 'e' (row 0, col 4)
        let (idx1, pref) = layout.move_vertical(4, 1, None);
        assert_eq!(pref, 4);
        // Line 1 is "hi" (len 2 -> index 7='h', 8='i', 9=end-of-line)
        assert_eq!(idx1, 9);
        assert_eq!(layout.cursor_pos(idx1), (1, 2));

        // Down again restores column 4 -> '5' on row 2 (idx 14)
        let (idx2, pref2) = layout.move_vertical(idx1, 1, Some(pref));
        assert_eq!(pref2, 4);
        assert_eq!(layout.cursor_pos(idx2), (2, 4));

        assert_eq!(WrappedEditorLayout::line_home(text, idx2), 10);
        assert_eq!(WrappedEditorLayout::line_end(text, idx2), 16);
    }
}
