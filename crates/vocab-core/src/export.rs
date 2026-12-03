//! Pure Anki TSV (UTF-8 no BOM, `#separator:tab`, `#html:true`) and JSON snapshot formatters.

use crate::model::{ExportSnapshot, Sense, Tip};
use serde::Serialize;
use std::io::{self, Write};

pub const MAX_EXPORT_BYTES: usize = 64 * 1024 * 1024;

const ANKI_HEADER: &str =
    "#separator:tab\n#html:true\n#columns:id\tlemma\tphonetic\tsenses\texamples\ttips\ttags\n";

pub fn escape_anki_html(raw: &str) -> String {
    // Scan the raw characters once so only line endings can generate HTML markup.
    let mut escaped = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#39;"),
            '\t' => escaped.push(' '),
            '\r' => {
                chars.next_if_eq(&'\n');
                escaped.push_str("<br>");
            }
            '\n' => escaped.push_str("<br>"),
            ch => escaped.push(ch),
        }
    }
    escaped
}

pub fn render_anki_tsv(snapshot: &ExportSnapshot) -> Result<String, String> {
    let mut entries: Vec<_> = snapshot
        .entries
        .iter()
        .map(|record| &record.entry)
        .collect();
    entries.sort_by_key(|entry| {
        (
            entry.normalized_lemma.as_str(),
            entry.source_lang.as_str(),
            entry.id.as_str(),
        )
    });

    let mut out = BoundedWriter::new(Vec::new());
    write_anki_tsv_header(&mut out).map_err(|err| err.to_string())?;
    for entry in entries {
        write_anki_tsv_row(
            &mut out,
            AnkiRow {
                id: &entry.id,
                lemma: &entry.lemma,
                phonetic: entry.phonetic.as_deref(),
                senses: &entry.senses,
                tips: &entry.tips,
                tags: &entry.tags,
            },
        )
        .map_err(|err| err.to_string())?;
    }
    String::from_utf8(out.into_inner()).map_err(|err| err.to_string())
}

pub fn render_export_json(snapshot: &ExportSnapshot) -> Result<String, String> {
    let mut out = BoundedWriter::new(Vec::new());
    write_export_json(&mut out, snapshot).map_err(|err| err.to_string())?;
    String::from_utf8(out.into_inner()).map_err(|err| err.to_string())
}

pub struct BoundedWriter<W> {
    inner: W,
    written: usize,
}

impl<W: Write> BoundedWriter<W> {
    pub fn new(inner: W) -> Self {
        Self { inner, written: 0 }
    }

    pub fn into_inner(self) -> W {
        self.inner
    }
}

impl<W: Write> Write for BoundedWriter<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > MAX_EXPORT_BYTES - self.written {
            return Err(io::Error::other(format!(
                "export exceeds {MAX_EXPORT_BYTES} bytes"
            )));
        }
        let count = self.inner.write(bytes)?;
        self.written += count;
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

pub fn write_export_json<W: Write>(
    out: &mut BoundedWriter<W>,
    snapshot: &impl Serialize,
) -> serde_json::Result<()> {
    serde_json::to_writer_pretty(out, snapshot)
}

pub struct AnkiRow<'a> {
    pub id: &'a str,
    pub lemma: &'a str,
    pub phonetic: Option<&'a str>,
    pub senses: &'a [Sense],
    pub tips: &'a [Tip],
    pub tags: &'a [String],
}

pub fn write_anki_tsv_header(out: &mut impl Write) -> io::Result<()> {
    out.write_all(ANKI_HEADER.as_bytes())
}

pub fn write_anki_tsv_row(out: &mut impl Write, row: AnkiRow<'_>) -> io::Result<()> {
    if row.id.contains(['\t', '\r', '\n']) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "entry ID contains a TSV delimiter",
        ));
    }
    write!(
        out,
        "{}\t{}\t{}",
        row.id,
        escape_anki_html(row.lemma),
        escape_anki_html(row.phonetic.unwrap_or(""))
    )?;
    let examples = row
        .senses
        .iter()
        .flat_map(|sense| &sense.examples)
        .map(|example| escape_anki_html(&format!("{} — {}", example.source, example.translation)));
    write_anki_column(out, row.senses.iter().map(render_sense), "<br>")?;
    write_anki_column(out, examples, "<br>")?;
    write_anki_column(out, row.tips.iter().map(render_tip), "<br>")?;
    write_anki_column(out, row.tags.iter().map(|tag| escape_anki_html(tag)), " ")?;
    out.write_all(b"\n")
}

fn write_anki_column(
    out: &mut impl Write,
    fields: impl Iterator<Item = String>,
    separator: &str,
) -> io::Result<()> {
    out.write_all(b"\t")?;
    for (index, field) in fields.enumerate() {
        if index != 0 {
            out.write_all(separator.as_bytes())?;
        }
        out.write_all(field.as_bytes())?;
    }
    Ok(())
}

fn render_sense(sense: &Sense) -> String {
    let mut text = format!("[{}] {} — {}", sense.pos, sense.gloss, sense.definition);
    if let Some(note) = sense.usage_note.as_deref().filter(|note| !note.is_empty()) {
        text.push_str(" (Usage: ");
        text.push_str(note);
        text.push(')');
    }
    if !sense.collocations.is_empty() {
        text.push_str(" (Collocations: ");
        text.push_str(&sense.collocations.join(", "));
        text.push(')');
    }
    escape_anki_html(&text)
}

fn render_tip(tip: &Tip) -> String {
    let text = match tip.title.as_deref().filter(|title| !title.is_empty()) {
        Some(title) => format!("[{}] {}: {}", tip.kind, title, tip.content),
        None => format!("[{}] {}", tip.kind, tip.content),
    };
    escape_anki_html(&text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{
        BilingualExample, EntryDetail, EntryKind, EntryStatus, ExportEntryRecord, ReviewLog,
        ReviewPhase, ReviewRating, ReviewState, TipKind, TipSource,
    };

    const ID: &str = "0193f640-39a0-7000-8000-000000000001";

    fn snapshot() -> ExportSnapshot {
        ExportSnapshot {
            export_version: 1,
            exported_at: 1,
            scheduler_policy_version: "fsrs-test-policy".into(),
            entries: vec![ExportEntryRecord {
                entry: EntryDetail {
                    id: ID.into(),
                    schema_version: 1,
                    revision: 1,
                    source_lang: "ja".into(),
                    target_lang: "en".into(),
                    lemma: "猫".into(),
                    normalized_lemma: "猫".into(),
                    kind: EntryKind::Word,
                    phonetic: None,
                    forms: vec![],
                    status: EntryStatus::Learning,
                    tags: vec![],
                    lookup_count: 0,
                    created_at: 1,
                    updated_at: 1,
                    senses: vec![],
                    tips: vec![],
                    review: ReviewState {
                        algorithm: "fsrs-test-algorithm".into(),
                        state: ReviewPhase::Unscheduled,
                        due_at: None,
                        stability: 0.0,
                        difficulty: 0.0,
                        reps: 0,
                        lapses: 0,
                        last_reviewed_at: None,
                    },
                },
                review_logs: vec![],
            }],
        }
    }

    #[test]
    fn anki_export_has_utf8_header_without_bom_and_empty_optional_columns() {
        let mut snapshot = snapshot();
        let out = render_anki_tsv(&snapshot).unwrap();
        assert!(!out.as_bytes().starts_with(b"\xef\xbb\xbf"));
        assert_eq!(
            out,
            format!(
                "#separator:tab\n#html:true\n#columns:id\tlemma\tphonetic\tsenses\texamples\ttips\ttags\n{ID}\t猫\t\t\t\t\t\n"
            )
        );

        snapshot.entries.clear();
        assert_eq!(render_anki_tsv(&snapshot).unwrap(), ANKI_HEADER);
    }

    #[test]
    fn anki_export_escapes_html_and_inserts_breaks_for_line_endings() {
        assert_eq!(
            escape_anki_html("<script>\"猫\" & 'cat'</script>\r\n<br>\r&amp;\n\t\tlast"),
            "&lt;script&gt;&quot;猫&quot; &amp; &#39;cat&#39;&lt;/script&gt;<br>&lt;br&gt;<br>&amp;amp;<br>  last"
        );
    }

    #[test]
    fn anki_export_sanitizes_all_columns_and_joins_content_across_senses() {
        let mut snapshot = snapshot();
        let entry = &mut snapshot.entries[0].entry;
        entry.lemma = "猫\tcat\r\n<pet>".into();
        entry.phonetic = Some("ne\tko\rねこ".into());
        entry.senses = vec![
            Sense {
                id: "sense-1".into(),
                entry_id: ID.into(),
                pos: "no\tun".into(),
                gloss: "cat\r\n猫".into(),
                definition: "A <pet>\t& companion".into(),
                usage_note: Some("Line\r<code>".into()),
                collocations: vec!["pet\tcat".into(), "black\r\ncat".into()],
                examples: vec![BilingualExample {
                    source: "猫\tです。".into(),
                    translation: "It's\r\na cat.".into(),
                }],
                created_at: 1,
            },
            Sense {
                id: "sense-2".into(),
                entry_id: ID.into(),
                pos: "noun".into(),
                gloss: "feline".into(),
                definition: "A member of the cat family".into(),
                usage_note: None,
                collocations: vec![],
                examples: vec![BilingualExample {
                    source: "猫科".into(),
                    translation: "Cats & relatives".into(),
                }],
                created_at: 1,
            },
        ];
        entry.tips = vec![
            Tip {
                id: "tip-1".into(),
                entry_id: ID.into(),
                sense_id: None,
                kind: TipKind::Mnemonic,
                title: Some("Tip\t\"one\"".into()),
                content: "<script>\r\nalert('cat');</script>".into(),
                source: TipSource::Manual,
                created_at: 1,
            },
            Tip {
                id: "tip-2".into(),
                entry_id: ID.into(),
                sense_id: None,
                kind: TipKind::Note,
                title: None,
                content: "Another tip".into(),
                source: TipSource::Manual,
                created_at: 1,
            },
        ];
        entry.tags = vec!["<tag>\t1\r\n2".into(), "猫&cat".into()];
        let mut other = snapshot.entries[0].clone();
        other.entry.id = "0193f640-39a0-7000-8000-000000000002".into();
        snapshot.entries.push(other);

        let out = render_anki_tsv(&snapshot).unwrap();
        assert!(!out.contains('\r'));
        let lines: Vec<_> = out.lines().skip(3).collect();
        assert_eq!(lines.len(), snapshot.entries.len());
        for line in lines {
            assert_eq!(line.matches('\t').count(), 6);
            let columns: Vec<_> = line.split('\t').collect();
            assert_eq!(
                columns[1..],
                [
                    "猫 cat<br>&lt;pet&gt;",
                    "ne ko<br>ねこ",
                    "[no un] cat<br>猫 — A &lt;pet&gt; &amp; companion (Usage: Line<br>&lt;code&gt;) (Collocations: pet cat, black<br>cat)<br>[noun] feline — A member of the cat family",
                    "猫 です。 — It&#39;s<br>a cat.<br>猫科 — Cats &amp; relatives",
                    "[mnemonic] Tip &quot;one&quot;: &lt;script&gt;<br>alert(&#39;cat&#39;);&lt;/script&gt;<br>[note] Another tip",
                    "&lt;tag&gt; 1<br>2 猫&amp;cat",
                ]
            );
        }
    }

    #[test]
    fn anki_export_rejects_ids_that_would_break_the_tsv_columns() {
        let mut snapshot = snapshot();
        for separator in ['\t', '\r', '\n'] {
            snapshot.entries[0].entry.id = format!("{ID}{separator}");
            assert!(render_anki_tsv(&snapshot).is_err());
        }
    }

    #[test]
    fn anki_export_keeps_original_ids_when_cards_change_or_move() {
        let mut snapshot = snapshot();
        let template = snapshot.entries[0].clone();
        for (suffix, normalized_lemma, source_lang) in
            [('2', "cat", "ja"), ('3', "cat", "en"), ('4', "cat", "en")]
        {
            let mut record = template.clone();
            record.entry.id = format!("{}{suffix}", &ID[..ID.len() - 1]);
            record.entry.normalized_lemma = normalized_lemma.into();
            record.entry.source_lang = source_lang.into();
            snapshot.entries.push(record);
        }
        snapshot.entries.reverse();

        let original = render_anki_tsv(&snapshot).unwrap();
        let original_ids = original
            .lines()
            .skip(3)
            .map(|line| line.split('\t').next().unwrap());
        assert!(original_ids.eq([1, 0, 2, 3].map(|i| snapshot.entries[i].entry.id.as_str())));

        snapshot.entries[3].entry.lemma = "Updated cat".into();
        snapshot.entries[3].entry.normalized_lemma = "aardvark".into();
        snapshot.entries.reverse();
        let updated = render_anki_tsv(&snapshot).unwrap();
        let updated_first_row = updated.lines().nth(3).unwrap();
        assert!(updated_first_row.starts_with(&format!("{ID}\tUpdated cat\t")));
        assert!(
            original
                .lines()
                .last()
                .unwrap()
                .starts_with(&format!("{ID}\t猫\t"))
        );
    }

    #[test]
    fn anki_export_omits_review_state_and_logs_while_json_round_trips_them() {
        let mut snapshot = snapshot();
        let original = render_anki_tsv(&snapshot).unwrap();
        snapshot.scheduler_policy_version = "fsrs-updated-policy".into();
        let record = &mut snapshot.entries[0];
        record.entry.review = ReviewState {
            algorithm: "fsrs-updated-algorithm".into(),
            state: ReviewPhase::Review,
            due_at: Some(12_345),
            stability: 4.25,
            difficulty: 7.5,
            reps: 5,
            lapses: 2,
            last_reviewed_at: Some(100),
        };
        record.review_logs.push(ReviewLog {
            id: "review-log-id".into(),
            entry_id: ID.into(),
            rating: ReviewRating::Good,
            reviewed_at: 100,
            scheduler_policy_version: snapshot.scheduler_policy_version.clone(),
            prev_state_json: "{}".into(),
            next_state_json: "{}".into(),
            idempotency_key: "review-idempotency-key".into(),
        });

        let tsv = render_anki_tsv(&snapshot).unwrap();
        assert_eq!(original, tsv);
        for field in [
            "fsrs",
            "due_at",
            "stability",
            "difficulty",
            "reps",
            "lapses",
            "review",
        ] {
            assert!(!tsv.contains(field), "TSV includes {field}");
        }

        let json = render_export_json(&snapshot).unwrap();
        let decoded: ExportSnapshot = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, snapshot);
    }

    #[test]
    fn export_size_limit_is_inclusive() {
        let mut out = BoundedWriter::new(io::sink());
        let chunk = [0; 4096];
        for _ in 0..MAX_EXPORT_BYTES / chunk.len() {
            out.write_all(&chunk).unwrap();
        }
        assert!(out.write_all(&[0]).is_err());
    }
}
