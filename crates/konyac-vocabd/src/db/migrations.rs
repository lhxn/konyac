use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use std::collections::HashSet;

pub const CURRENT_SCHEMA_VERSION: u32 = 4;

const FRESH_SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS schema_migrations (
    version INTEGER PRIMARY KEY,
    applied_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS entries (
    id TEXT PRIMARY KEY,
    schema_version INTEGER NOT NULL,
    revision INTEGER NOT NULL,
    source_lang TEXT NOT NULL,
    target_lang TEXT NOT NULL,
    lemma TEXT NOT NULL,
    normalized_lemma TEXT NOT NULL,
    kind TEXT NOT NULL,
    phonetic TEXT,
    forms_json TEXT NOT NULL,
    status TEXT NOT NULL,
    tags_json TEXT NOT NULL,
    lookup_count INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    fts_rowid INTEGER,
    UNIQUE(source_lang, normalized_lemma)
);

CREATE INDEX IF NOT EXISTS idx_entries_norm_lemma
    ON entries(normalized_lemma, source_lang);

CREATE TABLE IF NOT EXISTS senses (
    id TEXT PRIMARY KEY,
    entry_id TEXT NOT NULL REFERENCES entries(id) ON DELETE CASCADE,
    pos TEXT NOT NULL,
    gloss TEXT NOT NULL,
    definition TEXT NOT NULL,
    usage_note TEXT,
    collocations_json TEXT NOT NULL,
    examples_json TEXT NOT NULL,
    created_at INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_senses_entry
    ON senses(entry_id, created_at, id);

CREATE TABLE IF NOT EXISTS tips (
    id TEXT PRIMARY KEY,
    entry_id TEXT NOT NULL REFERENCES entries(id) ON DELETE CASCADE,
    sense_id TEXT REFERENCES senses(id),
    kind TEXT NOT NULL,
    title TEXT,
    content TEXT NOT NULL,
    source TEXT NOT NULL,
    created_at INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_tips_entry
    ON tips(entry_id, created_at, id);

CREATE TABLE IF NOT EXISTS review_states (
    entry_id TEXT PRIMARY KEY REFERENCES entries(id) ON DELETE CASCADE,
    algorithm TEXT NOT NULL,
    state TEXT NOT NULL,
    due_at INTEGER,
    stability REAL NOT NULL,
    difficulty REAL NOT NULL,
    reps INTEGER NOT NULL,
    lapses INTEGER NOT NULL,
    last_reviewed_at INTEGER
);

CREATE INDEX IF NOT EXISTS idx_review_due
    ON review_states(state, due_at, entry_id);

CREATE TABLE IF NOT EXISTS review_logs (
    id TEXT PRIMARY KEY,
    entry_id TEXT NOT NULL REFERENCES entries(id) ON DELETE CASCADE,
    rating TEXT NOT NULL,
    reviewed_at INTEGER NOT NULL,
    scheduler_policy_version TEXT NOT NULL,
    prev_state_json TEXT NOT NULL,
    next_state_json TEXT NOT NULL,
    idempotency_key TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_review_logs_entry
    ON review_logs(entry_id, reviewed_at DESC);

CREATE TABLE IF NOT EXISTS entry_aliases (
    normalized_alias TEXT NOT NULL,
    source_lang TEXT NOT NULL,
    entry_id TEXT NOT NULL REFERENCES entries(id) ON DELETE CASCADE,
    PRIMARY KEY(normalized_alias, source_lang, entry_id)
);

CREATE TABLE IF NOT EXISTS idempotency_keys (
    scope TEXT NOT NULL,
    key TEXT NOT NULL,
    request_hash TEXT NOT NULL,
    response_status INTEGER NOT NULL,
    response_body TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    PRIMARY KEY(scope, key)
);

CREATE VIRTUAL TABLE IF NOT EXISTS entries_fts USING fts5(
    entry_id UNINDEXED,
    lemma,
    forms,
    glosses,
    definitions,
    tips,
    tokenize = 'unicode61 remove_diacritics 2'
);
"#;

const V3_INDEXES_SQL: &str = "
CREATE UNIQUE INDEX IF NOT EXISTS idx_entries_fts_rowid ON entries(fts_rowid);
CREATE INDEX IF NOT EXISTS idx_aliases_entry ON entry_aliases(entry_id);
CREATE INDEX IF NOT EXISTS idx_entries_status_updated ON entries(status, updated_at DESC, id DESC);
CREATE INDEX IF NOT EXISTS idx_entries_updated ON entries(updated_at DESC, id DESC);
CREATE INDEX IF NOT EXISTS idx_entries_lang_updated ON entries(source_lang, target_lang, updated_at DESC, id DESC);
CREATE INDEX IF NOT EXISTS idx_review_due_eligible ON review_states(due_at, entry_id) WHERE state != 'unscheduled';
";

pub fn configure_connection(conn: &Connection, read_only: bool) -> Result<(), String> {
    conn.busy_timeout(std::time::Duration::from_millis(3000))
        .map_err(|e| format!("Failed setting SQLite busy_timeout: {e}"))?;
    conn.execute_batch("PRAGMA foreign_keys = ON;")
        .map_err(|e| format!("Failed enabling SQLite foreign_keys: {e}"))?;
    if read_only {
        conn.execute_batch("PRAGMA query_only = ON;")
            .map_err(|e| format!("Failed enabling SQLite query_only: {e}"))?;
    } else {
        conn.execute_batch("PRAGMA journal_mode = WAL;\nPRAGMA synchronous = FULL;")
            .map_err(|e| format!("Failed configuring WAL/synchronous on SQLite: {e}"))?;
    }
    Ok(())
}

pub fn verify_sqlite_capabilities(conn: &Connection) -> Result<(), String> {
    let version: String = conn
        .query_row("SELECT sqlite_version()", [], |r| r.get(0))
        .map_err(|e| format!("Failed querying sqlite_version(): {e}"))?;
    let fts5_enabled: i64 = conn
        .query_row("SELECT sqlite_compileoption_used('ENABLE_FTS5')", [], |r| {
            r.get(0)
        })
        .map_err(|e| format!("Failed checking SQLite ENABLE_FTS5: {e}"))?;
    if fts5_enabled != 1 {
        return Err(format!(
            "Bundled SQLite {version} was built without ENABLE_FTS5"
        ));
    }
    Ok(())
}

pub fn run_migrations(conn: &Connection, now_ms: i64) -> Result<(), String> {
    verify_sqlite_capabilities(conn)?;
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)
        .map_err(|e| format!("Failed starting migration transaction: {e}"))?;
    let has_table: Option<String> = tx
        .query_row(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'schema_migrations'",
            [],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| format!("Failed probing schema_migrations: {e}"))?;

    let current: u32 = if has_table.is_some() {
        tx.query_row(
            "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
            [],
            |r| r.get(0),
        )
        .map_err(|e| format!("Failed reading schema_migrations version: {e}"))?
    } else {
        0
    };

    if current > CURRENT_SCHEMA_VERSION {
        return Err(format!(
            "Database schema version {current} is newer than supported version {CURRENT_SCHEMA_VERSION}"
        ));
    }
    if current == CURRENT_SCHEMA_VERSION {
        return Ok(());
    }

    if current == 0 {
        tx.execute_batch(FRESH_SCHEMA_SQL)
            .map_err(|e| format!("Failed creating database schema: {e}"))?;
        tx.execute_batch(V3_INDEXES_SQL)
            .map_err(|e| format!("Failed creating v3 indexes: {e}"))?;
    } else {
        if current < 3 {
            if current == 1 {
                tx.execute_batch(
                    "DROP INDEX IF EXISTS idx_occurrences_entry; DROP TABLE IF EXISTS occurrences;",
                )
                .map_err(|e| format!("Failed applying migration v2: {e}"))?;
                tx.execute("INSERT INTO schema_migrations VALUES(2, ?1)", [now_ms])
                    .map_err(|e| format!("Failed recording migration v2: {e}"))?;
            }
            tx.execute_batch(
                "ALTER TABLE senses DROP COLUMN normalized_gloss;
                 ALTER TABLE senses DROP COLUMN normalized_definition;
                 ALTER TABLE entries ADD COLUMN fts_rowid INTEGER;
                 WITH numbered AS MATERIALIZED (
                     SELECT id, ROW_NUMBER() OVER (ORDER BY id) AS fts_rowid FROM entries
                 )
                 UPDATE entries SET fts_rowid = (SELECT fts_rowid FROM numbered WHERE id = entries.id);
                 DROP INDEX IF EXISTS idx_aliases_lookup;
                 DROP INDEX IF EXISTS idx_entries_status_updated;
                 DELETE FROM entries_fts;",
            )
            .map_err(|e| format!("Failed applying migration v3: {e}"))?;

            let mut stmt = tx
                .prepare("SELECT id FROM entries")
                .map_err(|e| e.to_string())?;
            let ids = stmt
                .query_map([], |row| row.get::<_, String>(0))
                .map_err(|e| e.to_string())?;
            for id in ids {
                super::repo::rebuild_fts(&tx, &id.map_err(|e| e.to_string())?).map_err(|e| {
                    format!("Failed rebuilding FTS for migration v3: {}", e.message)
                })?;
            }
            tx.execute_batch(V3_INDEXES_SQL)
                .map_err(|e| format!("Failed creating v3 indexes: {e}"))?;
            tx.execute("INSERT INTO schema_migrations VALUES(3, ?1)", [now_ms])
                .map_err(|e| format!("Failed recording migration v3: {e}"))?;
        }
        if current < 4 {
            migrate_v3_to_v4(&tx)?;
        }
    }

    tx.execute(
        "INSERT INTO schema_migrations(version, applied_at) VALUES(?1, ?2)",
        rusqlite::params![CURRENT_SCHEMA_VERSION, now_ms],
    )
    .map_err(|e| format!("Failed recording migration v{CURRENT_SCHEMA_VERSION}: {e}"))?;
    tx.commit()
        .map_err(|e| format!("Failed committing migration v{CURRENT_SCHEMA_VERSION}: {e}"))?;
    Ok(())
}

fn migrate_v3_to_v4(tx: &Transaction<'_>) -> Result<(), String> {
    struct RowData {
        id: String,
        source_lang: String,
        lemma: String,
        old_norm: String,
        forms_json: String,
    }

    let rows: Vec<RowData> = {
        let mut stmt = tx
            .prepare(
                "SELECT id, source_lang, lemma, normalized_lemma, forms_json
                 FROM entries ORDER BY updated_at DESC, id DESC",
            )
            .map_err(|e| format!("Failed scanning entries for v4 migration: {e}"))?;
        let mapped = stmt
            .query_map([], |r| {
                Ok(RowData {
                    id: r.get(0)?,
                    source_lang: r.get(1)?,
                    lemma: r.get(2)?,
                    old_norm: r.get(3)?,
                    forms_json: r.get(4)?,
                })
            })
            .map_err(|e| format!("Failed querying entries for v4 migration: {e}"))?;
        mapped
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(|e| format!("Failed reading entries for v4 migration: {e}"))?
    };

    let mut occupied: HashSet<(String, String)> = rows
        .iter()
        .map(|row| (row.source_lang.clone(), row.old_norm.clone()))
        .collect();

    for row in rows {
        let desired_norm = vocab_core::normalize::normalize_lemma(&row.lemma);
        let mut effective_norm = row.old_norm.clone();
        let mut norm_changed = false;
        if desired_norm != row.old_norm
            && !occupied.contains(&(row.source_lang.clone(), desired_norm.clone()))
        {
            occupied.remove(&(row.source_lang.clone(), row.old_norm.clone()));
            occupied.insert((row.source_lang.clone(), desired_norm.clone()));
            effective_norm = desired_norm;
            norm_changed = true;
        }

        let forms: Vec<String> = serde_json::from_str(&row.forms_json).unwrap_or_default();
        let sanitized_forms = super::repo::sanitize_forms(&forms, &effective_norm);
        let new_forms_json = serde_json::to_string(&sanitized_forms).map_err(|e| e.to_string())?;
        let forms_changed = new_forms_json != row.forms_json;

        if norm_changed || forms_changed {
            tx.execute(
                "UPDATE entries SET normalized_lemma = ?2, forms_json = ?3 WHERE id = ?1",
                params![row.id, effective_norm, new_forms_json],
            )
            .map_err(|e| format!("Failed updating entry '{}' in v4 migration: {e}", row.id))?;
        }
        super::repo::rebuild_aliases(tx, &row.id)
            .map_err(|e| format!("Failed rebuilding aliases for v4 migration: {}", e.message))?;
        if forms_changed {
            super::repo::rebuild_fts(tx, &row.id)
                .map_err(|e| format!("Failed rebuilding FTS for v4 migration: {}", e.message))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::types::Value;

    fn table_rows(conn: &Connection, table: &str) -> Vec<Vec<Value>> {
        let mut stmt = conn
            .prepare(&format!("SELECT * FROM {table} ORDER BY 1"))
            .unwrap();
        let column_count = stmt.column_count();
        stmt.query_map([], |row| {
            (0..column_count).map(|column| row.get(column)).collect()
        })
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
    }

    fn assert_occurrence_schema_removed(conn: &Connection) {
        let count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE name IN ('occurrences', 'idx_occurrences_entry')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, 0);
    }

    fn create_legacy_schema(conn: &Connection) {
        let legacy_schema = FRESH_SCHEMA_SQL
            .replace("    fts_rowid INTEGER,\n", "")
            .replace("    definition TEXT NOT NULL,", "    normalized_gloss TEXT NOT NULL,\n    definition TEXT NOT NULL,\n    normalized_definition TEXT NOT NULL,");
        conn.execute_batch(&legacy_schema).unwrap();
        conn.execute_batch(
            "CREATE INDEX idx_aliases_lookup ON entry_aliases(normalized_alias, source_lang);
             CREATE INDEX idx_entries_status_updated ON entries(status, updated_at DESC, id);",
        )
        .unwrap();
    }

    fn assert_v3_data(conn: &Connection) {
        let removed_columns = conn
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('senses')
             WHERE name IN ('normalized_gloss', 'normalized_definition')",
                [],
                |row| row.get::<_, usize>(0),
            )
            .unwrap();
        assert_eq!(removed_columns, 0);
        let violations = conn
            .query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |row| {
                row.get::<_, usize>(0)
            })
            .unwrap();
        assert_eq!(violations, 0);
    }

    #[test]
    fn v2_migration_assigns_rowids_and_rebuilds_stale_fts() {
        let conn = Connection::open_in_memory().unwrap();
        configure_connection(&conn, false).unwrap();
        create_legacy_schema(&conn);
        conn.execute_batch("
            INSERT INTO schema_migrations VALUES (2, 100);
            INSERT INTO entries VALUES
                ('b', 1, 1, 'en', 'fr', 'beta', 'beta', 'word', NULL, '[]', 'learning', '[]', 1, 100, 100),
                ('a', 1, 1, 'en', 'fr', 'alpha', 'alpha', 'word', NULL, '[]', 'learning', '[]', 1, 100, 100);
            INSERT INTO senses VALUES
                ('sense', 'a', 'verb', 'graviter', 'graviter', 'To circle.', 'to circle.', NULL, '[]', '[]', 100);
            INSERT INTO tips VALUES ('tip', 'a', 'sense', 'note', NULL, 'Mnemonic', 'manual', 100);
            INSERT INTO entries_fts(rowid, entry_id, lemma) VALUES (42, 'a', 'stale');
        ").unwrap();

        run_migrations(&conn, 200).unwrap();
        assert_v3_data(&conn);
        assert_eq!(
            table_rows(&conn, "schema_migrations"),
            [
                vec![Value::Integer(2), Value::Integer(100)],
                vec![Value::Integer(3), Value::Integer(200)],
                vec![Value::Integer(4), Value::Integer(200)],
            ]
        );
        let mappings = conn
            .prepare(
                "SELECT e.id, e.fts_rowid, f.rowid FROM entries e
             LEFT JOIN entries_fts f ON f.entry_id = e.id ORDER BY e.id",
            )
            .unwrap()
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            })
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert_eq!(mappings, [("a".into(), 1, 1), ("b".into(), 2, 2)]);
        let matched: String = conn
            .query_row(
                "SELECT entry_id FROM entries_fts WHERE entries_fts MATCH 'graviter mnemonic'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(matched, "a");
    }

    #[test]
    fn v3_query_plans_use_targeted_indexes() {
        let conn = Connection::open_in_memory().unwrap();
        run_migrations(&conn, 100).unwrap();
        for (query, index) in [
            ("DELETE FROM entry_aliases WHERE entry_id = 'id'", "idx_aliases_entry"),
            ("SELECT entry_id FROM entry_aliases WHERE normalized_alias >= 'al' AND normalized_alias < 'am'",
             "sqlite_autoindex_entry_aliases_1"),
            ("SELECT id FROM entries WHERE fts_rowid = 5", "idx_entries_fts_rowid"),
            ("SELECT id FROM entries WHERE (updated_at, id) < (100, 'id') ORDER BY updated_at DESC, id DESC LIMIT 30",
             "idx_entries_updated"),
            ("SELECT id FROM entries WHERE status = 'learning' AND (updated_at, id) < (100, 'id')
              ORDER BY updated_at DESC, id DESC LIMIT 30", "idx_entries_status_updated"),
            ("SELECT id FROM entries WHERE source_lang = 'en' AND target_lang = 'fr'
              AND (updated_at, id) < (100, 'id') ORDER BY updated_at DESC, id DESC LIMIT 30",
             "idx_entries_lang_updated"),
            ("SELECT rs.entry_id FROM review_states rs CROSS JOIN entries e ON e.id = rs.entry_id
              WHERE rs.state != 'unscheduled' AND rs.due_at <= 100 AND e.status = 'learning'
              AND e.source_lang = 'en' AND e.target_lang = 'fr'
              ORDER BY rs.due_at, rs.entry_id LIMIT 30", "idx_review_due_eligible"),
        ] {
            let plan = conn.prepare(&format!("EXPLAIN QUERY PLAN {query}")).unwrap()
                .query_map([], |row| row.get::<_, String>(3)).unwrap()
                .collect::<rusqlite::Result<Vec<_>>>().unwrap();
            assert!(plan.iter().any(|step| step.contains(index)), "{query}: {plan:?}");
            assert!(!plan.iter().any(|step| step.contains("TEMP B-TREE")), "{query}: {plan:?}");
        }
    }

    #[test]
    fn fresh_database_starts_at_v4() {
        let conn = Connection::open_in_memory().unwrap();
        configure_connection(&conn, false).unwrap();
        run_migrations(&conn, 100).unwrap();

        assert_eq!(
            table_rows(&conn, "schema_migrations"),
            [vec![Value::Integer(4), Value::Integer(100)]]
        );
        assert_occurrence_schema_removed(&conn);
    }

    #[test]
    fn v1_migration_drops_occurrences_and_preserves_other_data() {
        let conn = Connection::open_in_memory().unwrap();
        configure_connection(&conn, false).unwrap();
        create_legacy_schema(&conn);
        conn.execute_batch(r#"
CREATE TABLE IF NOT EXISTS occurrences (
    id TEXT PRIMARY KEY,
    entry_id TEXT NOT NULL REFERENCES entries(id) ON DELETE CASCADE,
    sense_id TEXT REFERENCES senses(id),
    quote TEXT NOT NULL,
    source_sentence TEXT NOT NULL,
    translated_sentence TEXT NOT NULL,
    source_context TEXT,
    seen_at INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_occurrences_entry
    ON occurrences(entry_id, seen_at DESC, id);

INSERT INTO schema_migrations VALUES (1, 100);
INSERT INTO entries VALUES
    ('entry', 1, 3, 'en', 'fr', 'orbit', 'orbit', 'word', NULL, '["orbited"]', 'learning', '[]', 2, 100, 110);
INSERT INTO senses VALUES
    ('sense', 'entry', 'verb', 'graviter', 'graviter', 'To circle.', 'to circle.', NULL, '[]', '[]', 100);
INSERT INTO occurrences VALUES
    ('first', 'entry', 'sense', 'orbit', 'They orbit Earth.', 'Ils gravitent autour de la Terre.', NULL, 100),
    ('second', 'entry', NULL, 'orbit', 'I saw its orbit.', 'J’ai vu son orbite.', NULL, 105);
INSERT INTO tips VALUES ('tip', 'entry', 'sense', 'note', NULL, 'Think of a circle.', 'manual', 105);
INSERT INTO review_states VALUES ('entry', 'fsrs', 'review', 1000, 2.0, 5.0, 1, 0, 110);
INSERT INTO review_logs VALUES ('review', 'entry', 'good', 110, 'v1', '{}', '{}', 'review-key');
INSERT INTO entry_aliases VALUES ('orbit', 'en', 'entry'), ('orbited', 'en', 'entry');
INSERT INTO idempotency_keys VALUES ('POST:/v1/entries', 'save-key', 'hash', 200, '{}', 100);
INSERT INTO entries_fts VALUES ('entry', 'orbit', 'orbited', 'graviter', 'To circle.', 'Think of a circle.');
"#).unwrap();

        let retained_tables = [
            "tips",
            "review_states",
            "review_logs",
            "entry_aliases",
            "idempotency_keys",
            "entries_fts",
        ];
        let before = retained_tables.map(|table| table_rows(&conn, table));

        run_migrations(&conn, 200).unwrap();
        run_migrations(&conn, 300).unwrap();

        assert_occurrence_schema_removed(&conn);
        assert_eq!(
            table_rows(&conn, "schema_migrations"),
            [
                vec![Value::Integer(1), Value::Integer(100)],
                vec![Value::Integer(2), Value::Integer(200)],
                vec![Value::Integer(3), Value::Integer(200)],
                vec![Value::Integer(4), Value::Integer(200)],
            ]
        );
        for (table, rows) in retained_tables.into_iter().zip(before) {
            assert_eq!(table_rows(&conn, table), rows, "{table}");
        }
        assert_v3_data(&conn);
    }

    #[test]
    fn v3_to_v4_migration_normalizes_hyphenated_lemmas_and_aliases() {
        let conn = Connection::open_in_memory().unwrap();
        configure_connection(&conn, false).unwrap();
        conn.execute_batch(FRESH_SCHEMA_SQL).unwrap();
        conn.execute_batch(V3_INDEXES_SQL).unwrap();
        conn.execute_batch(
            "INSERT INTO schema_migrations VALUES (3, 100);
             INSERT INTO entries VALUES
                 ('up-id', 1, 1, 'en', 'zh-cn', 'up-to-date', 'up-to-date', 'word', NULL, '[\"up to date\", \"up-to-dates\", \"up to dates\"]', 'learning', '[]', 1, 100, 100, 1),
                 ('ac-spaced', 1, 1, 'en', 'zh-cn', 'auto complete', 'auto complete', 'term', NULL, '[]', 'learning', '[]', 1, 100, 100, 2),
                 ('ac-hyphen', 1, 1, 'en', 'zh-cn', 'auto-complete', 'auto-complete', 'term', NULL, '[\"auto-completes\"]', 'learning', '[]', 1, 100, 90, 3);
             INSERT INTO entry_aliases VALUES
                 ('up-to-date', 'en', 'up-id'),
                 ('up to date', 'en', 'up-id'),
                 ('auto complete', 'en', 'ac-spaced'),
                 ('auto-complete', 'en', 'ac-hyphen'),
                 ('auto-completes', 'en', 'ac-hyphen');",
        )
        .unwrap();

        run_migrations(&conn, 200).unwrap();

        let (up_norm, up_forms): (String, String) = conn
            .query_row(
                "SELECT normalized_lemma, forms_json FROM entries WHERE id = 'up-id'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(up_norm, "up to date");
        assert_eq!(up_forms, "[\"up-to-dates\"]");

        // Legacy collision between 'auto complete' and 'auto-complete' must not fail UNIQUE constraint,
        // and aliases get re-normalized cleanly.
        let ac_hyphen_norm: String = conn
            .query_row(
                "SELECT normalized_lemma FROM entries WHERE id = 'ac-hyphen'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(ac_hyphen_norm, "auto-complete");

        let mut aliases: Vec<String> = conn
            .prepare("SELECT normalized_alias FROM entry_aliases WHERE entry_id = 'up-id' ORDER BY normalized_alias")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        aliases.sort();
        assert_eq!(aliases, vec!["up to date", "up to dates"]);
    }
}
