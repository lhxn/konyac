//! Normalization, BCP-47 validation, and `/v1/match` span extraction.

use std::collections::HashSet;

use crate::error::CoreError;

pub const MAX_MATCH_INPUT_BYTES: usize = 16 * 1024;
pub const MAX_MATCH_SPANS: usize = 256;
pub const MAX_PHRASE_WORDS: usize = 6;

fn is_join_hyphen(ch: char) -> bool {
    matches!(ch, '-' | '\u{2010}' | '\u{2011}')
}

fn replace_internal_hyphens(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev: Option<char> = None;
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        let mapped = if is_join_hyphen(ch)
            && prev.is_some_and(char::is_alphanumeric)
            && chars.peek().copied().is_some_and(char::is_alphanumeric)
        {
            ' '
        } else {
            ch
        };
        out.push(mapped);
        prev = Some(ch);
    }
    out
}

pub fn normalize_lemma(raw: &str) -> String {
    replace_internal_hyphens(raw)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

pub fn validate_bcp47_lang(raw: &str) -> Result<String, CoreError> {
    let lang = raw.trim();
    let mut subtags = lang.split('-');
    let primary = subtags.next().unwrap_or_default();

    if !(2..=8).contains(&primary.len())
        || !primary.bytes().all(|byte| byte.is_ascii_alphabetic())
        || !subtags.all(|tag| {
            (1..=8).contains(&tag.len()) && tag.bytes().all(|byte| byte.is_ascii_alphanumeric())
        })
    {
        return Err(CoreError::InvalidInput(
            "invalid BCP-47 language tag".into(),
        ));
    }

    Ok(lang.to_ascii_lowercase())
}

pub fn normalize_storage_lang(raw: &str) -> Result<String, CoreError> {
    let lang = validate_bcp47_lang(raw)?;
    if lang == "auto" {
        return Err(CoreError::InvalidInput(
            "storage language cannot be auto".into(),
        ));
    }
    Ok(lang)
}

pub fn normalize_match_query_lang(raw: &str) -> Result<String, CoreError> {
    validate_bcp47_lang(raw)
}

/// Extracts bounded, deduplicated normalized candidate spans for `POST /v1/match` alias lookup.
/// A complete single-line input of up to `MAX_PHRASE_WORDS` gets an exact normalized candidate.
/// Other candidates use whole words within each clause, including undelimited CJK runs.
pub fn extract_match_spans(text: &str) -> Vec<String> {
    let end = text.floor_char_boundary(MAX_MATCH_INPUT_BYTES);
    let input = &text[..end];
    // A UTF-8 boundary can still fall in the middle of a word, including a CJK run.
    let has_partial_word = text[end..]
        .chars()
        .next()
        .is_some_and(|ch| !ch.is_whitespace() && !is_clause_boundary(text, end, ch));
    let mut clause_start = 0;
    let clauses = input
        .char_indices()
        .filter(|&(index, ch)| is_clause_boundary(text, index, ch))
        .map(|(index, ch)| (index, ch.len_utf8()))
        .chain(std::iter::once((end, 0)))
        .map(move |(index, separator_len)| {
            let clause = &input[clause_start..index];
            clause_start = index + separator_len;
            if index == end && has_partial_word {
                clause
                    .rsplit_once(char::is_whitespace)
                    .map_or("", |(before, _)| before)
            } else {
                clause
            }
        });

    let mut spans = Vec::new();
    let mut seen = HashSet::new();
    let mut push_span = |span: String| {
        if seen.insert(span.clone()) {
            spans.push(span);
        }
        spans.len() == MAX_MATCH_SPANS
    };

    let trimmed = input.trim();
    if end == text.len()
        && !trimmed.contains(is_line_break)
        && clauses
            .clone()
            .flat_map(str::split_whitespace)
            .try_fold(0usize, |acc, word| {
                let next = acc + replace_internal_hyphens(word).split_whitespace().count();
                (next <= MAX_PHRASE_WORDS).then_some(next)
            })
            .is_some()
        && trimmed.contains(char::is_alphanumeric)
    {
        push_span(normalize_lemma(trimmed));
    }

    for clause in clauses {
        let mut words: Vec<String> = Vec::new();
        for raw_word in clause.split_whitespace() {
            let trimmed_word = raw_word
                .trim_start_matches(|ch: char| ch.is_ascii_punctuation())
                .trim_end_matches(|ch: char| ch.is_ascii_punctuation() && !matches!(ch, '+' | '#'));
            let split_hyphens = replace_internal_hyphens(trimmed_word);
            let mut pushed_any = false;
            for part in split_hyphens.split_whitespace() {
                words.push(part.to_string());
                pushed_any = true;
            }
            if !pushed_any {
                words.push(String::new());
            }
        }
        for words in words.split(|word| !word.contains(char::is_alphanumeric)) {
            for start in 0..words.len() {
                let max_len = MAX_PHRASE_WORDS.min(words.len() - start);
                for len in (1..=max_len).rev() {
                    if push_span(words[start..start + len].join(" ").to_ascii_lowercase()) {
                        return spans;
                    }
                }
            }
        }
    }

    spans
}

fn is_line_break(ch: char) -> bool {
    matches!(
        ch,
        '\n' | '\r' | '\x0b' | '\x0c' | '\u{0085}' | '\u{2028}' | '\u{2029}'
    )
}

fn is_clause_boundary(text: &str, index: usize, ch: char) -> bool {
    const PUNCTUATION: &str = concat!(
        ".!?;:,…—–¡¿()[]{}<>/\\",
        "\"`‘“”„‟«»‹›‚‛",
        "。．！？；：，、｡､（）［］｛｝【】〔〕「」『』《》〈〉｢｣＂／＼",
    );

    if matches!(ch, '\'' | '’' | '＇') {
        // An apostrophe between letters or digits is part of a word.
        return !(text[..index].ends_with(char::is_alphanumeric)
            && text[index + ch.len_utf8()..].starts_with(char::is_alphanumeric));
    }

    is_line_break(ch) || PUNCTUATION.contains(ch)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lemma_uses_unicode_whitespace_and_ascii_case() {
        assert_eq!(
            normalize_lemma("  HELLO\t  ÉCOLE\u{3000}大学\n"),
            "hello École 大学"
        );
        assert_eq!(normalize_lemma("\t \n"), "");
        assert_eq!(normalize_lemma("auto-complete"), "auto complete");
        assert_eq!(normalize_lemma("auto complete"), "auto complete");
        assert_eq!(normalize_lemma("auto\u{2010}complete"), "auto complete");
        assert_eq!(normalize_lemma("auto\u{2011}complete"), "auto complete");
        assert_eq!(normalize_lemma("up-to-date"), "up to date");
        assert_eq!(normalize_lemma("re-"), "re-");
        assert_eq!(normalize_lemma("-tion"), "-tion");
        assert_eq!(normalize_lemma("--flag"), "--flag");
        assert_eq!(normalize_lemma("a - b"), "a - b");
    }

    #[test]
    fn spans_unify_internal_hyphens_and_spaces() {
        assert_eq!(
            extract_match_spans("auto-complete"),
            extract_match_spans("auto complete")
        );
        let sentence = extract_match_spans("This editor has great auto-complete for Rust.");
        assert!(sentence.iter().any(|span| span == "auto complete"));
        assert!(sentence.iter().any(|span| span == "great auto complete"));
    }

    #[test]
    fn language_tags_validate_each_subtag() {
        for (raw, expected) in [
            (" \tEN-us\n", "en-us"),
            ("zh-Hant-TW", "zh-hant-tw"),
            ("ABCDEFGH-a-12345678", "abcdefgh-a-12345678"),
        ] {
            assert_eq!(validate_bcp47_lang(raw).unwrap(), expected);
        }
        for raw in [
            "",
            "\u{3000}",
            "e",
            "abcdefghi",
            "e1",
            "éN",
            "en-",
            "-en",
            "en--US",
            "en_US",
            "en-abcdefghi",
            "en-US-",
            "en-É",
            "en- US",
            "en\u{3000}US",
            "en\nUS",
            "en\0",
            "en-\x7f",
        ] {
            assert!(
                matches!(validate_bcp47_lang(raw), Err(CoreError::InvalidInput(_))),
                "{raw:?}"
            );
        }
    }

    #[test]
    fn language_contexts_handle_auto_and_und() {
        assert!(matches!(
            normalize_storage_lang(" AUTO "),
            Err(CoreError::InvalidInput(_))
        ));
        assert_eq!(normalize_storage_lang(" UND ").unwrap(), "und");
        assert_eq!(normalize_match_query_lang(" AUTO ").unwrap(), "auto");
        assert!(normalize_match_query_lang("en-").is_err());
    }

    #[test]
    fn spans_keep_whole_input_first_and_deduplicate_in_order() {
        assert_eq!(
            extract_match_spans("  GO\tGo, go.  "),
            ["go go, go.", "go go", "go"]
        );
        assert!(extract_match_spans(" \n\t").is_empty());
    }

    #[test]
    fn spans_stop_at_clause_and_sentence_boundaries() {
        for separator in [
            ".", "!", "?", ";", ":", ",", "(", ")", "[", "]", "\"", "'", "’", "“", "/", "\\", "\n",
            "\r\n", "\u{2028}", "。", "、", "／", "「",
        ] {
            let spans = extract_match_spans(&format!("First Pair{separator} Second Pair"));
            assert!(
                spans.iter().any(|span| span == "first pair"),
                "{separator:?}"
            );
            assert!(
                spans.iter().any(|span| span == "second pair"),
                "{separator:?}"
            );
            assert!(
                !spans.iter().any(|span| span.contains("pair second")),
                "{separator:?}"
            );
        }
    }

    #[test]
    fn spans_keep_contractions_and_technical_suffixes() {
        let spans = extract_match_spans("'Don't' (IT’S C++) / [C#]!");
        for expected in ["don't", "it’s", "it’s c++", "c++", "c#"] {
            assert!(spans.iter().any(|span| span == expected), "{expected}");
        }
        for unwanted in ["don", "it", "c", "don't it’s", "c++ c#"] {
            assert!(!spans.iter().any(|span| span == unwanted), "{unwanted}");
        }
    }

    #[test]
    fn spans_use_only_whole_delimited_cjk_runs() {
        for standalone in ["大学", "大学生", "カタカナ", "한글", "か\u{3099}"] {
            assert_eq!(extract_match_spans(standalone), [standalone]);
        }
        let spans = extract_match_spans("我去了 大学。大学生");
        assert!(spans.iter().any(|span| span == "大学"));
        assert!(spans.iter().any(|span| span == "大学生"));
        assert!(!spans.iter().any(|span| span == "大学 大学生"));
        assert!(!spans.iter().any(|span| span == "学生"));
    }

    #[test]
    fn spans_enforce_word_and_candidate_limits() {
        let spans = extract_match_spans("one two three four five six seven");
        assert_eq!(spans.len(), 27);
        assert_eq!(spans[0], "one two three four five six");
        assert!(
            !spans
                .iter()
                .any(|span| span.split_whitespace().count() > MAX_PHRASE_WORDS)
        );

        let text = (0..MAX_MATCH_SPANS + 1)
            .map(|i| format!("word{i}."))
            .collect::<String>();
        let spans = extract_match_spans(&text);
        assert_eq!(spans.len(), MAX_MATCH_SPANS);
        assert_eq!(spans[0], "word0");
        assert_eq!(
            spans[MAX_MATCH_SPANS - 1],
            format!("word{}", MAX_MATCH_SPANS - 1)
        );
    }

    #[test]
    fn spans_cap_input_without_emitting_partial_tokens() {
        let text = format!(
            "{}Keep 大学生",
            " ".repeat(MAX_MATCH_INPUT_BYTES - "Keep 大".len() - 1)
        );
        assert_eq!(extract_match_spans(&text), ["keep"]);

        let text = format!(
            "{}大学。Outside",
            " ".repeat(MAX_MATCH_INPUT_BYTES - "大学".len())
        );
        assert_eq!(extract_match_spans(&text), ["大学"]);
    }
}
