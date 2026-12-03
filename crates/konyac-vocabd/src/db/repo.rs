use crate::db::{ApiError, now_ms};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{
    Serialize, Serializer,
    ser::{Error as _, SerializeSeq},
};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use uuid::Uuid;
use vocab_core::export::{
    AnkiRow, BoundedWriter, write_anki_tsv_header, write_anki_tsv_row, write_export_json,
};
use vocab_core::fsrs::{
    SCHEDULER_POLICY_VERSION, initial_new_review_state, preview_all_ratings, schedule_review,
    unscheduled_review_state,
};
use vocab_core::model::{
    AttachTipRequest, CreateEntryRequest, CreateEntrySense, DueCard, DueReviewsResponse,
    EntryDetail, EntryKind, EntryListResponse, EntryStatus, EntrySummary, ExportEntryRecord,
    LanguagePairSummary, MatchHit, MatchRequest, MatchResponse, PatchEntryRequest, PatchField,
    PatchSenseOp, PatchTipRequest, ReviewLog, ReviewPhase, ReviewState, SavedEntryResponse,
    SavedTipResponse, Sense, SubmitReviewRequest, SubmitReviewResponse, Tip, TipKind, TipSource,
    VocabdHealth,
};
use vocab_core::normalize::{
    extract_match_spans, normalize_lemma, normalize_match_query_lang, normalize_storage_lang,
    validate_bcp47_lang,
};
use vocab_core::schemas::{SUPPORTED_VOCABD_API_VERSION, authoritative_manifest_etag};

const REVIEW_ELIGIBLE_SQL: &str = "\
e.status = 'learning' \
AND rs.state != 'unscheduled' \
AND rs.due_at IS NOT NULL \
AND rs.due_at <= ?1 \
AND EXISTS (SELECT 1 FROM senses s WHERE s.entry_id = e.id)";

#[derive(Debug, Clone)]
pub struct StoredResponse {
    pub status: u16,
    pub body: String,
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(hex, "{b:02x}");
    }
    hex
}

fn check_or_replay(
    tx: &Transaction<'_>,
    scope: &str,
    key: &str,
    request_hash: &str,
) -> Result<Option<StoredResponse>, ApiError> {
    let existing: Option<(String, u16, String)> = tx
        .query_row(
            "SELECT request_hash, response_status, response_body FROM idempotency_keys WHERE scope = ?1 AND key = ?2",
            params![scope, key],
            |r| Ok((r.get(0)?, r.get::<_, u16>(1)?, r.get(2)?)),
        )
        .optional()
        .map_err(|e| ApiError::internal(format!("Failed reading idempotency_keys: {e}")))?;

    match existing {
        None => Ok(None),
        Some((stored_hash, status, body)) => {
            if stored_hash == request_hash {
                Ok(Some(StoredResponse { status, body }))
            } else {
                Err(ApiError::conflict(
                    "Idempotency-Key was already used with a different request payload",
                ))
            }
        }
    }
}

fn store_idempotency(
    tx: &Transaction<'_>,
    scope: &str,
    key: &str,
    request_hash: &str,
    status: u16,
    body: &str,
    now: i64,
) -> Result<(), ApiError> {
    tx.execute(
        "INSERT INTO idempotency_keys(scope, key, request_hash, response_status, response_body, created_at) VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
        params![scope, key, request_hash, status, body, now],
    )
    .map_err(|e| ApiError::internal(format!("Failed storing idempotency_keys: {e}")))?;
    Ok(())
}

fn dedup_clean_strings(items: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for item in items {
        let trimmed = item.trim();
        if trimmed.is_empty() {
            continue;
        }
        let norm = normalize_lemma(trimmed);
        if seen.insert(norm) {
            out.push(trimmed.to_string());
        }
    }
    out
}

pub(super) fn sanitize_forms(forms: &[String], normalized_lemma: &str) -> Vec<String> {
    let mut forms = dedup_clean_strings(forms);
    forms.retain(|form| normalize_lemma(form) != normalized_lemma);
    forms
}

pub(super) fn rebuild_aliases(tx: &Transaction<'_>, entry_id: &str) -> Result<(), ApiError> {
    let (source_lang, norm_lemma, forms_json): (String, String, String) = tx
        .query_row(
            "SELECT source_lang, normalized_lemma, forms_json FROM entries WHERE id = ?1",
            [entry_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .map_err(|e| ApiError::internal(e.to_string()))?;

    tx.execute("DELETE FROM entry_aliases WHERE entry_id = ?1", [entry_id])
        .map_err(|e| ApiError::internal(format!("Failed clearing entry_aliases: {e}")))?;

    let forms: Vec<String> = serde_json::from_str(&forms_json).unwrap_or_default();
    let mut alias_set = HashSet::new();
    if !norm_lemma.is_empty() {
        alias_set.insert(norm_lemma);
    }
    for f in &forms {
        let nf = normalize_lemma(f);
        if !nf.is_empty() {
            alias_set.insert(nf);
        }
    }
    for alias in alias_set {
        tx.execute(
            "INSERT OR IGNORE INTO entry_aliases(normalized_alias, source_lang, entry_id) VALUES(?1, ?2, ?3)",
            params![alias, source_lang, entry_id],
        )
        .map_err(|e| ApiError::internal(format!("Failed inserting entry_aliases: {e}")))?;
    }

    Ok(())
}

pub(super) fn rebuild_fts(tx: &Transaction<'_>, entry_id: &str) -> Result<(), ApiError> {
    let (rowid, lemma, forms_json): (i64, String, String) = tx
        .query_row(
            "SELECT fts_rowid, lemma, forms_json FROM entries WHERE id = ?1",
            [entry_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .map_err(|e| ApiError::internal(e.to_string()))?;
    tx.execute("DELETE FROM entries_fts WHERE rowid = ?1", [rowid])
        .map_err(|e| ApiError::internal(format!("Failed clearing entries_fts: {e}")))?;
    let forms: Vec<String> = serde_json::from_str(&forms_json).unwrap_or_default();

    let mut glosses = Vec::new();
    let mut definitions = Vec::new();
    {
        let mut stmt = tx
            .prepare(
                "SELECT gloss, definition FROM senses WHERE entry_id = ?1 ORDER BY created_at, id",
            )
            .map_err(|e| ApiError::internal(format!("Failed querying senses for FTS: {e}")))?;
        let rows = stmt
            .query_map(params![entry_id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })
            .map_err(|e| ApiError::internal(format!("Failed mapping senses for FTS: {e}")))?;
        for row in rows {
            let (g, d) = row.map_err(|e| ApiError::internal(e.to_string()))?;
            glosses.push(g);
            definitions.push(d);
        }
    }

    let mut tip_texts = Vec::new();
    {
        let mut stmt = tx
            .prepare("SELECT COALESCE(title, ''), content FROM tips WHERE entry_id = ?1 ORDER BY created_at, id")
            .map_err(|e| ApiError::internal(format!("Failed querying tips for FTS: {e}")))?;
        let rows = stmt
            .query_map(params![entry_id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })
            .map_err(|e| ApiError::internal(format!("Failed mapping tips for FTS: {e}")))?;
        for row in rows {
            let (t, c) = row.map_err(|e| ApiError::internal(e.to_string()))?;
            if !t.is_empty() {
                tip_texts.push(t);
            }
            tip_texts.push(c);
        }
    }

    tx.execute(
        "INSERT INTO entries_fts(rowid, entry_id, lemma, forms, glosses, definitions, tips) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            rowid,
            entry_id,
            lemma,
            forms.join(" "),
            glosses.join(" "),
            definitions.join(" "),
            tip_texts.join(" "),
        ],
    )
    .map_err(|e| ApiError::internal(format!("Failed inserting entries_fts: {e}")))?;

    Ok(())
}

fn placeholders(count: usize) -> String {
    vec!["?"; count].join(", ")
}

fn read_review(row: &rusqlite::Row<'_>, start: usize) -> rusqlite::Result<ReviewState> {
    let Some(algorithm) = row.get(start)? else {
        return Ok(unscheduled_review_state());
    };
    Ok(ReviewState {
        algorithm,
        state: read_enum(row, start + 1)?,
        due_at: row.get(start + 2)?,
        stability: row.get(start + 3)?,
        difficulty: row.get(start + 4)?,
        reps: row.get(start + 5)?,
        lapses: row.get(start + 6)?,
        last_reviewed_at: row.get(start + 7)?,
    })
}

fn read_enum<T: std::str::FromStr<Err = String>>(
    row: &rusqlite::Row<'_>,
    index: usize,
) -> rusqlite::Result<T> {
    let text: String = row.get(index)?;
    text.parse().map_err(|err: String| {
        rusqlite::Error::FromSqlConversionFailure(index, rusqlite::types::Type::Text, err.into())
    })
}

fn read_json<T: serde::de::DeserializeOwned + Default>(
    row: &rusqlite::Row<'_>,
    index: usize,
) -> rusqlite::Result<T> {
    let json: String = row.get(index)?;
    Ok(serde_json::from_str(&json).unwrap_or_default())
}

const REVIEW_COLUMNS: &str = "rs.algorithm, rs.state, rs.due_at, rs.stability, rs.difficulty, rs.reps, rs.lapses, rs.last_reviewed_at";

fn load_entry_detail_conn(
    conn: &Connection,
    entry_id: &str,
) -> Result<Option<EntryDetail>, ApiError> {
    Ok(load_entry_details(conn, &[entry_id])?.remove(entry_id))
}

fn load_entry_details(
    conn: &Connection,
    ids: &[&str],
) -> Result<HashMap<String, EntryDetail>, ApiError> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let sql = format!(
        "SELECT e.id, e.schema_version, e.revision, e.source_lang, e.target_lang, e.lemma,
                e.normalized_lemma, e.kind, e.phonetic, e.forms_json, e.status, e.tags_json,
                e.lookup_count, e.created_at, e.updated_at, {REVIEW_COLUMNS}
         FROM entries e LEFT JOIN review_states rs ON rs.entry_id = e.id
         WHERE e.id IN ({})",
        placeholders(ids.len())
    );
    let mut senses = load_senses(conn, ids)?;
    let mut tips = load_tips(conn, ids)?;
    let mut stmt = conn.prepare_cached(&sql).map_err(sql_error)?;
    stmt.query_map(rusqlite::params_from_iter(ids), |row| {
        let id: String = row.get(0)?;
        let normalized_lemma: String = row.get(6)?;
        let mut forms: Vec<String> = read_json(row, 9)?;
        forms.retain(|form| normalize_lemma(form) != normalized_lemma);
        Ok((
            id.clone(),
            EntryDetail {
                senses: senses.remove(&id).unwrap_or_default(),
                tips: tips.remove(&id).unwrap_or_default(),
                id,
                schema_version: row.get(1)?,
                revision: row.get(2)?,
                source_lang: row.get(3)?,
                target_lang: row.get(4)?,
                lemma: row.get(5)?,
                normalized_lemma,
                kind: read_enum(row, 7)?,
                phonetic: row.get(8)?,
                forms,
                status: read_enum(row, 10)?,
                tags: read_json(row, 11)?,
                lookup_count: row.get(12)?,
                created_at: row.get(13)?,
                updated_at: row.get(14)?,
                review: read_review(row, 15)?,
            },
        ))
    })
    .and_then(Iterator::collect)
    .map_err(sql_error)
}

fn sql_error(err: rusqlite::Error) -> ApiError {
    ApiError::internal(err.to_string())
}

fn load_children<T>(
    conn: &Connection,
    ids: &[&str],
    sql: &str,
    read: impl FnMut(&rusqlite::Row<'_>) -> rusqlite::Result<(String, T)>,
) -> Result<HashMap<String, Vec<T>>, ApiError> {
    let sql = sql.replace("{ids}", &placeholders(ids.len()));
    let mut stmt = conn.prepare_cached(&sql).map_err(sql_error)?;
    let mut groups: HashMap<String, Vec<T>> = HashMap::new();
    for row in stmt
        .query_map(rusqlite::params_from_iter(ids), read)
        .map_err(sql_error)?
    {
        let (id, child) = row.map_err(sql_error)?;
        groups.entry(id).or_default().push(child);
    }
    Ok(groups)
}

fn load_senses(conn: &Connection, ids: &[&str]) -> Result<HashMap<String, Vec<Sense>>, ApiError> {
    load_children(conn, ids,
        "SELECT id, entry_id, pos, gloss, definition, usage_note, collocations_json, examples_json, created_at
         FROM senses WHERE entry_id IN ({ids}) ORDER BY entry_id, created_at, id",
        |row| {
            let entry_id: String = row.get(1)?;
            Ok((entry_id.clone(), Sense {
                id: row.get(0)?,
                entry_id,
                pos: row.get(2)?,
                gloss: row.get(3)?,
                definition: row.get(4)?,
                usage_note: row.get(5)?,
                collocations: read_json(row, 6)?,
                examples: read_json(row, 7)?,
                created_at: row.get(8)?,
            }))
        },
    )
}

fn load_tips(conn: &Connection, ids: &[&str]) -> Result<HashMap<String, Vec<Tip>>, ApiError> {
    load_children(
        conn,
        ids,
        "SELECT id, entry_id, sense_id, kind, title, content, source, created_at
         FROM tips WHERE entry_id IN ({ids}) ORDER BY entry_id, created_at, id",
        |row| {
            let entry_id: String = row.get(1)?;
            Ok((
                entry_id.clone(),
                Tip {
                    id: row.get(0)?,
                    entry_id,
                    sense_id: row.get(2)?,
                    kind: read_enum(row, 3)?,
                    title: row.get(4)?,
                    content: row.get(5)?,
                    source: read_enum(row, 6)?,
                    created_at: row.get(7)?,
                },
            ))
        },
    )
}

pub fn get_health(conn: &mut Connection) -> Result<VocabdHealth, ApiError> {
    let sql = format!(
        "SELECT e.source_lang, e.target_lang, COUNT(*),
                COUNT(CASE WHEN {REVIEW_ELIGIBLE_SQL} THEN 1 END), MAX(e.updated_at),
                SUM(e.status = 'learning'), SUM(e.status = 'mastered'), SUM(e.status = 'suspended')
         FROM entries e LEFT JOIN review_states rs ON rs.entry_id = e.id
         GROUP BY e.source_lang, e.target_lang
         ORDER BY MAX(e.updated_at) DESC, e.source_lang ASC, e.target_lang ASC"
    );
    let mut stmt = conn.prepare_cached(&sql).map_err(sql_error)?;
    let rows = stmt
        .query_map([now_ms()], |row| {
            Ok((
                LanguagePairSummary {
                    source_lang: row.get(0)?,
                    target_lang: row.get(1)?,
                    total_entries: row.get(2)?,
                    due_count: row.get(3)?,
                    last_updated_at: row.get(4)?,
                },
                row.get::<_, u64>(5)?,
                row.get::<_, u64>(6)?,
                row.get::<_, u64>(7)?,
            ))
        })
        .map_err(sql_error)?;

    let mut health = VocabdHealth {
        status: "ok".into(),
        version: env!("CARGO_PKG_VERSION").into(),
        api_version: SUPPORTED_VOCABD_API_VERSION,
        schema_manifest_etag: authoritative_manifest_etag().into(),
        due_count: 0,
        total_entries: 0,
        learning_entries: 0,
        mastered_entries: 0,
        suspended_entries: 0,
        language_pairs: Vec::new(),
    };
    for row in rows {
        let (pair, learning, mastered, suspended) = row.map_err(sql_error)?;
        health.total_entries += pair.total_entries;
        let due =
            u32::try_from(pair.due_count).map_err(|err| ApiError::internal(err.to_string()))?;
        health.due_count = health
            .due_count
            .checked_add(due)
            .ok_or_else(|| ApiError::internal("Due count exceeds supported range"))?;
        health.learning_entries += learning;
        health.mastered_entries += mastered;
        health.suspended_entries += suspended;
        health.language_pairs.push(pair);
    }
    Ok(health)
}

pub fn match_text(conn: &mut Connection, req: &MatchRequest) -> Result<MatchResponse, ApiError> {
    let source_lang = normalize_match_query_lang(&req.source_lang)
        .map_err(|e| ApiError::invalid_request(e.to_string()))?;
    let limit = req.limit.clamp(1, 100);
    let spans = extract_match_spans(&req.text);
    if spans.is_empty() {
        return Ok(MatchResponse { matches: vec![] });
    }

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Deferred)
        .map_err(|e| ApiError::internal(e.to_string()))?;

    let whole_norm = normalize_lemma(&req.text);
    let mut sql = String::from(
        "SELECT a.normalized_alias, e.id, e.lemma, e.normalized_lemma, e.status \
         FROM entry_aliases a \
         JOIN entries e ON e.id = a.entry_id \
         WHERE a.normalized_alias IN (",
    );
    let mut params_vec: Vec<rusqlite::types::Value> = Vec::with_capacity(spans.len() + 1);
    for (idx, span) in spans.iter().enumerate() {
        if idx > 0 {
            sql.push_str(", ");
        }
        sql.push('?');
        sql.push_str(&(idx + 1).to_string());
        params_vec.push(span.clone().into());
    }
    sql.push(')');
    if source_lang != "auto" {
        sql.push_str(" AND a.source_lang = ?");
        params_vec.push(source_lang.into());
    }

    struct RawHit {
        is_whole: bool,
        word_count: usize,
        entry_id: String,
        lemma: String,
        normalized_lemma: String,
        status: EntryStatus,
        gloss_count: usize,
    }

    let mut by_entry: HashMap<String, RawHit> = HashMap::new();
    {
        let mut stmt = tx
            .prepare(&sql)
            .map_err(|e| ApiError::internal(format!("Failed preparing /v1/match query: {e}")))?;
        let rows = stmt
            .query_map(rusqlite::params_from_iter(params_vec.iter()), |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                ))
            })
            .map_err(|e| ApiError::internal(e.to_string()))?;

        for row in rows {
            let (alias, entry_id, lemma, norm_lemma, status_s) =
                row.map_err(|e| ApiError::internal(e.to_string()))?;
            let status = status_s
                .parse::<EntryStatus>()
                .map_err(ApiError::internal)?;
            let is_whole = !whole_norm.is_empty() && alias == whole_norm;
            let word_count = alias.split_whitespace().count();
            let entry = by_entry.entry(entry_id.clone()).or_insert_with(|| RawHit {
                is_whole,
                word_count,
                entry_id,
                lemma,
                normalized_lemma: norm_lemma,
                status,
                gloss_count: 0,
            });
            if is_whole {
                entry.is_whole = true;
            }
            if word_count > entry.word_count {
                entry.word_count = word_count;
            }
        }
    }

    if by_entry.is_empty() {
        tx.commit().map_err(|e| ApiError::internal(e.to_string()))?;
        return Ok(MatchResponse { matches: vec![] });
    }

    let mut hits: Vec<RawHit> = by_entry.into_values().collect();
    for chunk in hits.chunks_mut(200) {
        let sql = format!(
            "SELECT entry_id, COUNT(DISTINCT gloss) FROM senses
             WHERE entry_id IN ({}) AND gloss != '' GROUP BY entry_id",
            placeholders(chunk.len())
        );
        let mut stmt = tx.prepare_cached(&sql).map_err(sql_error)?;
        let rows = stmt
            .query_map(
                rusqlite::params_from_iter(chunk.iter().map(|hit| &hit.entry_id)),
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, usize>(1)?)),
            )
            .map_err(sql_error)?;
        let counts = rows
            .collect::<rusqlite::Result<HashMap<_, _>>>()
            .map_err(sql_error)?;
        for hit in chunk {
            hit.gloss_count = counts.get(&hit.entry_id).copied().unwrap_or(0);
        }
    }

    // Prioritize exact whole-input matches and multi-word phrases, then truncate to limit.
    hits.sort_by(|a, b| {
        b.is_whole
            .cmp(&a.is_whole)
            .then_with(|| b.word_count.cmp(&a.word_count))
            .then_with(|| b.gloss_count.cmp(&a.gloss_count))
            .then_with(|| a.normalized_lemma.cmp(&b.normalized_lemma))
            .then_with(|| a.entry_id.cmp(&b.entry_id))
    });
    hits.truncate(limit);

    // Final deterministic order: whole-input matches first, then normalized_lemma ASC
    hits.sort_by(|a, b| {
        b.is_whole
            .cmp(&a.is_whole)
            .then_with(|| a.normalized_lemma.cmp(&b.normalized_lemma))
            .then_with(|| a.entry_id.cmp(&b.entry_id))
    });

    let ids: Vec<_> = hits.iter().map(|hit| hit.entry_id.as_str()).collect();
    let mut glosses = load_children(
        &tx,
        &ids,
        "SELECT entry_id, gloss FROM senses WHERE entry_id IN ({ids}) AND gloss != ''
         ORDER BY entry_id, created_at, id",
        |row| Ok((row.get(0)?, row.get::<_, String>(1)?)),
    )?;
    tx.commit().map_err(sql_error)?;

    Ok(MatchResponse {
        matches: hits
            .into_iter()
            .map(|h| {
                let mut ordered = glosses.remove(&h.entry_id).unwrap_or_default();
                let mut seen = HashSet::new();
                ordered.retain(|gloss| seen.insert(gloss.clone()));
                MatchHit {
                    entry_id: h.entry_id,
                    lemma: h.lemma,
                    status: h.status,
                    glosses: ordered,
                }
            })
            .collect(),
    })
}

pub fn save_entry(
    conn: &mut Connection,
    idempotency_key: &str,
    req: &CreateEntryRequest,
) -> Result<StoredResponse, ApiError> {
    let source_lang = normalize_storage_lang(&req.source_lang)
        .map_err(|e| ApiError::invalid_request(e.to_string()))?;
    let target_lang = validate_bcp47_lang(&req.target_lang)
        .map_err(|e| ApiError::invalid_request(e.to_string()))?;
    let lemma = req.lemma.trim();
    if lemma.is_empty() {
        return Err(ApiError::invalid_request("lemma cannot be empty"));
    }
    let normalized_lemma = normalize_lemma(lemma);
    if normalized_lemma.is_empty() {
        return Err(ApiError::invalid_request(
            "normalized lemma cannot be empty",
        ));
    }

    let senses = || req.sense.iter().chain(&req.extra_senses);
    let has_new_senses = req.sense.is_some() || !req.extra_senses.is_empty();
    let attach_to_sense_id = req.attach_to_sense_id.as_deref().map(str::trim);
    if attach_to_sense_id == Some("") {
        return Err(ApiError::invalid_request(
            "attach_to_sense_id cannot be empty",
        ));
    }
    if attach_to_sense_id.is_some() && !req.extra_senses.is_empty() {
        return Err(ApiError::invalid_request(
            "attach_to_sense_id cannot be combined with extra_senses",
        ));
    }
    for t in &req.tips {
        if t.content.trim().is_empty() {
            return Err(ApiError::invalid_request("tip content cannot be empty"));
        }
    }

    let req_bytes = serde_json::to_vec(req).map_err(|e| ApiError::internal(e.to_string()))?;
    let req_hash = sha256_hex(&req_bytes);
    let scope = "POST:/v1/entries";
    let now = now_ms();

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| ApiError::internal(format!("Failed starting save transaction: {e}")))?;

    for s in senses() {
        if s.pos.trim().is_empty() || s.gloss.trim().is_empty() || s.definition.trim().is_empty() {
            return Err(ApiError::invalid_request(
                "sense pos, gloss, and definition must be non-empty",
            ));
        }
    }

    if let Some(replay) = check_or_replay(&tx, scope, idempotency_key, &req_hash)? {
        return Ok(replay);
    }

    struct ExistingEntryRow {
        id: String,
        revision: u64,
        target_lang: String,
        lemma: String,
        kind: String,
        phonetic: Option<String>,
        forms_json: String,
        status: String,
        lookup_count: u32,
    }

    let existing_row: Option<ExistingEntryRow> = tx
        .query_row(
            "SELECT id, revision, target_lang, lemma, kind, phonetic, forms_json, status, lookup_count \
             FROM entries WHERE source_lang = ?1 AND normalized_lemma = ?2",
            params![source_lang, normalized_lemma],
            |r| {
                Ok(ExistingEntryRow {
                    id: r.get(0)?,
                    revision: r.get(1)?,
                    target_lang: r.get(2)?,
                    lemma: r.get(3)?,
                    kind: r.get(4)?,
                    phonetic: r.get(5)?,
                    forms_json: r.get(6)?,
                    status: r.get(7)?,
                    lookup_count: r.get(8)?,
                })
            },
        )
        .optional()
        .map_err(|e| ApiError::internal(e.to_string()))?;

    let resp_obj = match existing_row {
        None => {
            if !has_new_senses {
                return Err(ApiError::invalid_request(
                    "New entry must include at least one sense",
                ));
            }
            if attach_to_sense_id.is_some() {
                return Err(ApiError::invalid_request(
                    "attach_to_sense_id requires an existing entry",
                ));
            }
            let entry_id = Uuid::now_v7().to_string();
            let forms = sanitize_forms(&req.forms, &normalized_lemma);
            let forms_json =
                serde_json::to_string(&forms).map_err(|e| ApiError::internal(e.to_string()))?;
            let phonetic = req
                .phonetic
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            tx.execute(
                "INSERT INTO entries(id, schema_version, revision, source_lang, target_lang, lemma, normalized_lemma, kind, phonetic, forms_json, status, tags_json, lookup_count, created_at, updated_at, fts_rowid) \
                 VALUES(?1, 1, 1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, '[]', 1, ?10, ?10, (SELECT COALESCE(MAX(fts_rowid), 0) + 1 FROM entries))",
                params![
                    entry_id,
                    source_lang,
                    target_lang,
                    lemma,
                    normalized_lemma,
                    req.kind.as_str(),
                    phonetic,
                    forms_json,
                    req.status.as_str(),
                    now,
                ],
            )
            .map_err(|e| ApiError::internal(format!("Failed inserting entry: {e}")))?;

            merge_senses(&tx, &entry_id, senses(), now)?;

            for tip in &req.tips {
                insert_tip(
                    &tx,
                    &entry_id,
                    None,
                    tip.kind,
                    tip.title.as_deref(),
                    &tip.content,
                    tip.source,
                    now,
                )?;
            }

            upsert_review_state(&tx, &entry_id, &initial_new_review_state(now))?;
            rebuild_aliases(&tx, &entry_id)?;
            rebuild_fts(&tx, &entry_id)?;

            SavedEntryResponse {
                id: entry_id,
                revision: 1,
                lemma: lemma.to_string(),
                status: req.status,
                merged: false,
            }
        }
        Some(ExistingEntryRow {
            id: existing_id,
            revision: existing_rev,
            target_lang: existing_target_lang,
            lemma: existing_lemma,
            kind: existing_kind_s,
            phonetic: existing_phonetic,
            forms_json: existing_forms_json,
            status: existing_status_s,
            lookup_count: existing_lookup,
        }) => {
            if attach_to_sense_id.is_none() && !has_new_senses && req.tips.is_empty() {
                return Err(ApiError::invalid_request(
                    "Entry must contain either a sense or at least one tip",
                ));
            }
            if let Some(target_sid) = attach_to_sense_id {
                let exists: bool = tx
                    .query_row(
                        "SELECT EXISTS (SELECT 1 FROM senses WHERE id = ?1 AND entry_id = ?2)",
                        params![target_sid, existing_id],
                        |r| r.get(0),
                    )
                    .map_err(|e| ApiError::internal(e.to_string()))?;
                if !exists {
                    return Err(ApiError::invalid_request(
                        "attach_to_sense_id must identify a sense belonging to the entry",
                    ));
                }
            }
            let has_sense = attach_to_sense_id.is_some() || has_new_senses;
            if has_sense && existing_target_lang != target_lang {
                return Err(ApiError::conflict(format!(
                    "Entry '{}' already uses target_lang '{}' (cannot merge sense for '{}')",
                    existing_lemma, existing_target_lang, target_lang
                )));
            }

            let existing_sense_count: u32 = tx
                .query_row(
                    "SELECT COUNT(*) FROM senses WHERE entry_id = ?1",
                    params![existing_id],
                    |r| r.get(0),
                )
                .map_err(|e| ApiError::internal(e.to_string()))?;

            let existing_kind = existing_kind_s
                .parse::<EntryKind>()
                .map_err(ApiError::internal)?;
            let existing_status = existing_status_s
                .parse::<EntryStatus>()
                .map_err(ApiError::internal)?;
            let mut merged_forms: Vec<String> =
                serde_json::from_str(&existing_forms_json).unwrap_or_default();
            merged_forms.extend(req.forms.iter().cloned());
            let merged_forms = sanitize_forms(&merged_forms, &normalized_lemma);
            let forms_json = serde_json::to_string(&merged_forms)
                .map_err(|e| ApiError::internal(e.to_string()))?;

            let next_phonetic = match existing_phonetic.filter(|p| !p.trim().is_empty()) {
                Some(p) => Some(p),
                None => req
                    .phonetic
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
            };

            // Tip-only defaults (`word` / `learning`) NEVER downgrade mastered/suspended or overwrite real kind!
            let next_kind = if existing_sense_count == 0 && has_new_senses {
                req.kind
            } else {
                existing_kind
            };
            let next_status = if existing_status == EntryStatus::Learning
                && req.status == EntryStatus::Mastered
            {
                EntryStatus::Mastered
            } else {
                existing_status
            };
            let next_lookup = if has_sense {
                existing_lookup.saturating_add(1)
            } else {
                existing_lookup
            };
            let next_rev = existing_rev.saturating_add(1);

            tx.execute(
                "UPDATE entries SET revision = ?2, kind = ?3, phonetic = ?4, forms_json = ?5, status = ?6, lookup_count = ?7, updated_at = ?8 WHERE id = ?1",
                params![
                    existing_id,
                    next_rev,
                    next_kind.as_str(),
                    next_phonetic,
                    forms_json,
                    next_status.as_str(),
                    next_lookup,
                    now,
                ],
            )
            .map_err(|e| ApiError::internal(format!("Failed updating merged entry: {e}")))?;

            let senses_changed = if attach_to_sense_id.is_none() && has_new_senses {
                let inserted = merge_senses(&tx, &existing_id, senses(), now)?;

                if existing_sense_count == 0 {
                    let cur_phase_s: Option<String> = tx
                        .query_row(
                            "SELECT state FROM review_states WHERE entry_id = ?1",
                            params![existing_id],
                            |r| r.get(0),
                        )
                        .optional()
                        .map_err(|e| ApiError::internal(e.to_string()))?;
                    if cur_phase_s.as_deref() == Some("unscheduled") || cur_phase_s.is_none() {
                        upsert_review_state(&tx, &existing_id, &initial_new_review_state(now))?;
                    }
                }
                inserted
            } else {
                false
            };

            for tip in &req.tips {
                insert_tip(
                    &tx,
                    &existing_id,
                    None,
                    tip.kind,
                    tip.title.as_deref(),
                    &tip.content,
                    tip.source,
                    now,
                )?;
            }

            let forms_changed = forms_json != existing_forms_json;
            if forms_changed {
                rebuild_aliases(&tx, &existing_id)?;
            }
            if forms_changed || senses_changed || !req.tips.is_empty() {
                rebuild_fts(&tx, &existing_id)?;
            }

            SavedEntryResponse {
                id: existing_id,
                revision: next_rev,
                lemma: existing_lemma,
                status: next_status,
                merged: true,
            }
        }
    };

    let body = serde_json::to_string(&resp_obj).map_err(|e| ApiError::internal(e.to_string()))?;
    store_idempotency(&tx, scope, idempotency_key, &req_hash, 200, &body, now)?;
    tx.commit().map_err(|e| ApiError::internal(e.to_string()))?;
    Ok(StoredResponse { status: 200, body })
}

fn merge_senses<'a>(
    tx: &Transaction<'_>,
    entry_id: &str,
    senses: impl Iterator<Item = &'a CreateEntrySense>,
    now: i64,
) -> Result<bool, ApiError> {
    let mut stmt = tx
        .prepare("SELECT pos, gloss FROM senses WHERE entry_id = ?1")
        .map_err(|e| ApiError::internal(e.to_string()))?;
    let rows = stmt
        .query_map([entry_id], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(|e| ApiError::internal(e.to_string()))?;
    let mut existing: HashMap<String, Vec<NormalizedGloss>> = HashMap::new();
    for row in rows {
        let (pos, gloss) = row.map_err(|e| ApiError::internal(e.to_string()))?;
        existing
            .entry(normalize_lemma(&pos))
            .or_default()
            .push(NormalizedGloss::new(&gloss));
    }

    let mut seen = HashSet::new();
    let mut inserted = false;
    for sense in senses {
        let pos = normalize_lemma(&sense.pos);
        let gloss = NormalizedGloss::new(&sense.gloss);
        // Stored senses merge by gloss. Incoming senses also compare definitions.
        let duplicate = existing.get(&pos).is_some_and(|stored| {
            stored
                .iter()
                .any(|stored_gloss| stored_gloss.overlaps(&gloss))
        });
        if !duplicate && seen.insert((pos, gloss.text, normalize_lemma(&sense.definition))) {
            insert_sense(tx, entry_id, sense, now)?;
            inserted = true;
        }
    }
    Ok(inserted)
}

struct NormalizedGloss {
    text: String,
    clauses: HashSet<String>,
    base_clauses: HashSet<String>,
    qualifiers: HashSet<String>,
}

fn split_parentheticals(raw: &str) -> (String, HashSet<String>) {
    let mut base = String::with_capacity(raw.len());
    let mut qualifiers = HashSet::new();
    let mut current_qual = String::new();
    let mut depth = 0usize;

    for ch in raw.chars() {
        match ch {
            '(' | '（' => {
                if depth == 0 {
                    if !base.ends_with(char::is_whitespace) {
                        base.push(' ');
                    }
                    current_qual.clear();
                } else {
                    current_qual.push(ch);
                }
                depth += 1;
            }
            ')' | '）' if depth > 0 => {
                depth -= 1;
                if depth == 0 {
                    let norm = normalize_lemma(&current_qual);
                    if !norm.is_empty() {
                        qualifiers.insert(norm);
                    }
                    current_qual.clear();
                    if !base.ends_with(char::is_whitespace) {
                        base.push(' ');
                    }
                } else {
                    current_qual.push(ch);
                }
            }
            _ if depth > 0 => current_qual.push(ch),
            _ => base.push(ch),
        }
    }
    if depth > 0 {
        let norm = normalize_lemma(&current_qual);
        if !norm.is_empty() {
            qualifiers.insert(norm);
        }
    }
    (base, qualifiers)
}

impl NormalizedGloss {
    fn split_clauses(raw: &str) -> HashSet<String> {
        const DELIMITERS: [char; 6] = [';', '；', ',', '，', '/', '、'];
        if raw.contains(DELIMITERS) {
            raw.split(DELIMITERS)
                .map(normalize_lemma)
                .filter(|clause| !clause.is_empty())
                .collect()
        } else {
            Some(normalize_lemma(raw))
                .filter(|text| !text.is_empty())
                .into_iter()
                .collect()
        }
    }

    fn new(raw: &str) -> Self {
        let text = normalize_lemma(raw);
        let clauses = Self::split_clauses(raw);
        let (stripped, qualifiers) = split_parentheticals(raw);
        let base_clauses = Self::split_clauses(&stripped);
        Self {
            text,
            clauses,
            base_clauses,
            qualifiers,
        }
    }

    fn overlaps(&self, other: &Self) -> bool {
        if self.text == other.text
            || (!self.clauses.is_empty()
                && !other.clauses.is_empty()
                && (self.clauses.is_subset(&other.clauses)
                    || other.clauses.is_subset(&self.clauses)))
        {
            return true;
        }
        !self.base_clauses.is_empty()
            && !other.base_clauses.is_empty()
            && (self.base_clauses.is_subset(&other.base_clauses)
                || other.base_clauses.is_subset(&self.base_clauses))
            && (self.qualifiers.is_empty()
                || other.qualifiers.is_empty()
                || !self.qualifiers.is_disjoint(&other.qualifiers))
    }
}

fn insert_sense(
    tx: &Transaction<'_>,
    entry_id: &str,
    s: &CreateEntrySense,
    now: i64,
) -> Result<(), ApiError> {
    let sid = Uuid::now_v7().to_string();
    let pos = s.pos.trim();
    let gloss = s.gloss.trim();
    let definition = s.definition.trim();
    let usage_note = s
        .usage_note
        .as_deref()
        .map(str::trim)
        .filter(|u| !u.is_empty())
        .map(str::to_string);
    let col_json =
        serde_json::to_string(&s.collocations).map_err(|e| ApiError::internal(e.to_string()))?;
    let ex_json =
        serde_json::to_string(&s.examples).map_err(|e| ApiError::internal(e.to_string()))?;

    tx.execute(
        "INSERT INTO senses(id, entry_id, pos, gloss, definition, usage_note, collocations_json, examples_json, created_at) \
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            sid,
            entry_id,
            pos,
            gloss,
            definition,
            usage_note,
            col_json,
            ex_json,
            now,
        ],
    )
    .map_err(|e| ApiError::internal(format!("Failed inserting sense: {e}")))?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn insert_tip(
    tx: &Transaction<'_>,
    entry_id: &str,
    sense_id: Option<&str>,
    kind: TipKind,
    title: Option<&str>,
    content: &str,
    source: TipSource,
    now: i64,
) -> Result<String, ApiError> {
    let tid = Uuid::now_v7().to_string();
    let title_clean = title
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_string);
    tx.execute(
        "INSERT INTO tips(id, entry_id, sense_id, kind, title, content, source, created_at) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            tid,
            entry_id,
            sense_id,
            kind.as_str(),
            title_clean,
            content.trim(),
            source.as_str(),
            now,
        ],
    )
    .map_err(|e| ApiError::internal(format!("Failed inserting tip: {e}")))?;
    Ok(tid)
}

fn upsert_review_state(
    tx: &Transaction<'_>,
    entry_id: &str,
    rs: &ReviewState,
) -> Result<(), ApiError> {
    tx.execute(
        "INSERT INTO review_states(entry_id, algorithm, state, due_at, stability, difficulty, reps, lapses, last_reviewed_at) \
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9) \
         ON CONFLICT(entry_id) DO UPDATE SET \
           algorithm = excluded.algorithm, \
           state = excluded.state, \
           due_at = excluded.due_at, \
           stability = excluded.stability, \
           difficulty = excluded.difficulty, \
           reps = excluded.reps, \
           lapses = excluded.lapses, \
           last_reviewed_at = excluded.last_reviewed_at",
        params![
            entry_id,
            rs.algorithm,
            rs.state.as_str(),
            rs.due_at,
            rs.stability,
            rs.difficulty,
            rs.reps,
            rs.lapses,
            rs.last_reviewed_at,
        ],
    )
    .map_err(|e| ApiError::internal(format!("Failed writing review_states: {e}")))?;
    Ok(())
}

pub fn attach_tip(
    conn: &mut Connection,
    entry_id: &str,
    idempotency_key: &str,
    req: &AttachTipRequest,
) -> Result<StoredResponse, ApiError> {
    if req.content.trim().is_empty() {
        return Err(ApiError::invalid_request("tip content cannot be empty"));
    }
    let scope = format!("POST:/v1/entries/{entry_id}/tips");
    let req_bytes = serde_json::to_vec(req).map_err(|e| ApiError::internal(e.to_string()))?;
    let req_hash = sha256_hex(&req_bytes);
    let now = now_ms();

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| ApiError::internal(e.to_string()))?;

    if let Some(replay) = check_or_replay(&tx, &scope, idempotency_key, &req_hash)? {
        return Ok(replay);
    }

    let current_rev: Option<u64> = tx
        .query_row(
            "SELECT revision FROM entries WHERE id = ?1",
            params![entry_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| ApiError::internal(e.to_string()))?;
    let Some(cur_rev) = current_rev else {
        return Err(ApiError::not_found(format!("Entry '{entry_id}' not found")));
    };

    if let Some(ref sid) = req.sense_id {
        let owns_sense: Option<String> = tx
            .query_row(
                "SELECT id FROM senses WHERE id = ?1 AND entry_id = ?2",
                params![sid, entry_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| ApiError::internal(e.to_string()))?;
        if owns_sense.is_none() {
            return Err(ApiError::not_found(format!(
                "Sense '{sid}' not found on entry '{entry_id}'"
            )));
        }
    }

    let tip_id = insert_tip(
        &tx,
        entry_id,
        req.sense_id.as_deref(),
        req.kind,
        req.title.as_deref(),
        &req.content,
        req.source,
        now,
    )?;
    let next_rev = cur_rev.saturating_add(1);
    tx.execute(
        "UPDATE entries SET revision = ?2, updated_at = ?3 WHERE id = ?1",
        params![entry_id, next_rev, now],
    )
    .map_err(|e| ApiError::internal(e.to_string()))?;

    rebuild_fts(&tx, entry_id)?;

    let resp = SavedTipResponse {
        id: tip_id,
        entry_id: entry_id.to_string(),
        entry_revision: next_rev,
    };
    let body = serde_json::to_string(&resp).map_err(|e| ApiError::internal(e.to_string()))?;
    store_idempotency(&tx, &scope, idempotency_key, &req_hash, 200, &body, now)?;
    tx.commit().map_err(|e| ApiError::internal(e.to_string()))?;
    Ok(StoredResponse { status: 200, body })
}

#[derive(Debug, Default)]
pub struct ListEntriesQuery {
    pub q: Option<String>,
    pub status: Option<EntryStatus>,
    pub kind: Option<EntryKind>,
    pub source_lang: Option<String>,
    pub target_lang: Option<String>,
    pub limit: usize,
    pub cursor: Option<String>,
    pub include_total: Option<bool>,
}

fn contains_cjk(s: &str) -> bool {
    s.chars().any(|c| {
        matches!(
            c as u32,
            0x3040..=0x30FF // Hiragana & Katakana
            | 0x3400..=0x4DBF // CJK Ext A
            | 0x4E00..=0x9FFF // CJK Unified Ideographs
            | 0xAC00..=0xD7AF // Hangul Syllables
            | 0xF900..=0xFAFF // CJK Compatibility Ideographs
            | 0x20000..=0x2CEAF // CJK Ext B..F
        )
    })
}

fn fts_prefix_query(raw: &str) -> Option<String> {
    let mut prefixes = Vec::new();
    for token in raw.split_whitespace() {
        // Keep punctuation literal in substring queries.
        if !token.chars().all(char::is_alphanumeric) {
            return None;
        }
        prefixes.push(format!(r#""{token}"*"#));
    }
    (!prefixes.is_empty()).then(|| prefixes.join(" "))
}

fn substring_like_pattern(text: &str) -> String {
    format!(
        "%{}%",
        text.replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_")
    )
}

pub fn list_entries(
    conn: &mut Connection,
    query: &ListEntriesQuery,
) -> Result<EntryListResponse, ApiError> {
    let limit = query.limit.clamp(1, 200);
    let q_trim = query.q.as_deref().map(str::trim).unwrap_or("");
    let char_count = q_trim.chars().count();

    let mut filter_clauses = Vec::new();
    let mut filter_params: Vec<rusqlite::types::Value> = Vec::new();

    if let Some(status) = query.status {
        filter_params.push(status.as_str().to_string().into());
        filter_clauses.push(format!("e.status = ?{}", filter_params.len()));
    }
    if let Some(kind) = query.kind {
        filter_params.push(kind.as_str().to_string().into());
        filter_clauses.push(format!("e.kind = ?{}", filter_params.len()));
    }
    let source_lang = validate_filter_lang(query.source_lang.as_deref())?;
    let target_lang = validate_filter_lang(query.target_lang.as_deref())?;
    for (column, lang) in [("source_lang", &source_lang), ("target_lang", &target_lang)] {
        if let Some(lang) = lang {
            filter_params.push(lang.clone().into());
            filter_clauses.push(format!("e.{column} = ?{}", filter_params.len()));
        }
    }
    let mut search_cte = String::new();
    if !q_trim.is_empty() {
        let mut search_clauses = Vec::new();
        let fts_query = (!contains_cjk(q_trim))
            .then(|| fts_prefix_query(q_trim))
            .flatten();
        if char_count <= 2 || fts_query.is_none() {
            filter_params.push(substring_like_pattern(q_trim).into());
            let like_idx = filter_params.len();
            search_clauses.push(format!(
                "(e.lemma LIKE ?{like_idx} ESCAPE '\\' OR e.forms_json LIKE ?{like_idx} ESCAPE '\\' OR e.tags_json LIKE ?{like_idx} ESCAPE '\\' OR EXISTS(SELECT 1 FROM senses s WHERE s.entry_id = e.id AND (s.gloss LIKE ?{like_idx} ESCAPE '\\' OR s.definition LIKE ?{like_idx} ESCAPE '\\' OR COALESCE(s.usage_note,'') LIKE ?{like_idx} ESCAPE '\\')) OR EXISTS(SELECT 1 FROM tips t WHERE t.entry_id = e.id AND (t.content LIKE ?{like_idx} ESCAPE '\\' OR COALESCE(t.title,'') LIKE ?{like_idx} ESCAPE '\\')))"
            ));
        }

        let normalized = normalize_lemma(q_trim);
        filter_params.push(substring_like_pattern(&normalized).into());
        let alias_like = format!("normalized_alias LIKE ?{} ESCAPE '\\'", filter_params.len());
        let alias_substring =
            format!("e.id IN (SELECT entry_id FROM entry_aliases WHERE {alias_like})");

        if let Some(fts_expr) = fts_query {
            filter_params.push(fts_expr.into());
            let fts_idx = filter_params.len();
            let mut indexed_sources = format!(
                "SELECT e.id FROM entries_fts JOIN entries e ON e.fts_rowid = entries_fts.rowid
                 WHERE entries_fts MATCH ?{fts_idx}"
            );
            let scope = if filter_clauses.is_empty() {
                String::new()
            } else {
                format!(" AND {}", filter_clauses.join(" AND "))
            };
            indexed_sources.push_str(&scope);
            if let Some((prefix, upper)) = alias_prefix_range(&normalized) {
                filter_params.push(prefix.into());
                let lower_idx = filter_params.len();
                filter_params.push(upper.into());
                let upper_idx = filter_params.len();
                indexed_sources.push_str(&format!(
                    " UNION ALL SELECT e.id FROM entry_aliases a JOIN entries e ON e.id = a.entry_id
                      WHERE a.normalized_alias >= ?{lower_idx} AND a.normalized_alias < ?{upper_idx}{scope}"
                ));
            }
            search_cte = format!("WITH indexed_hits AS MATERIALIZED ({indexed_sources})");
            if char_count <= 2 {
                search_clauses.push("e.id IN (SELECT id FROM indexed_hits)".into());
                search_clauses.push(alias_substring);
            } else {
                // Mid-token aliases remain searchable when the indexed lookup has no hits.
                search_clauses.push(format!(
                    "e.id IN (
                        SELECT id FROM indexed_hits
                        UNION ALL
                        SELECT entry_id FROM entry_aliases
                        WHERE NOT EXISTS (SELECT 1 FROM indexed_hits) AND {alias_like}
                    )"
                ));
            }
        } else {
            search_clauses.push(alias_substring);
        }
        filter_clauses.push(format!("({})", search_clauses.join(" OR ")));
    }

    let filter_sig = format!(
        "{}|{}|{}|{}|{}",
        q_trim,
        query.status.map(|s| s.as_str()).unwrap_or(""),
        query.kind.map(|k| k.as_str()).unwrap_or(""),
        source_lang.as_deref().unwrap_or(""),
        target_lang.as_deref().unwrap_or("")
    );

    let filter_where = if filter_clauses.is_empty() {
        "1=1".to_string()
    } else {
        filter_clauses.join(" AND ")
    };

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Deferred)
        .map_err(|e| ApiError::internal(e.to_string()))?;

    let total_count = if query.include_total.unwrap_or(true) {
        tx.query_row(
            &format!("{search_cte} SELECT COUNT(*) FROM entries e WHERE {filter_where}"),
            rusqlite::params_from_iter(&filter_params),
            |row| row.get(0),
        )
        .map_err(sql_error)?
    } else {
        0
    };

    let mut page_clauses = vec![filter_where];
    let mut page_params = filter_params;

    if let Some(ref cur) = query.cursor {
        let Some((cur_updated_s, cur_rest)) = cur.split_once('|') else {
            return Err(ApiError::invalid_request("Invalid pagination cursor"));
        };
        let Some((cur_id, cur_sig_hash)) = cur_rest.split_once('|') else {
            return Err(ApiError::invalid_request("Invalid pagination cursor"));
        };
        if cur_sig_hash != sha256_hex(filter_sig.as_bytes()) {
            return Err(ApiError::invalid_request(
                "Pagination cursor does not match active query/filters",
            ));
        }
        let cur_updated: i64 = cur_updated_s
            .parse()
            .map_err(|_| ApiError::invalid_request("Invalid cursor timestamp"))?;
        page_params.push(cur_updated.into());
        let p_upd = page_params.len();
        page_params.push(cur_id.to_string().into());
        let p_id = page_params.len();
        page_clauses.push(format!("(e.updated_at, e.id) < (?{p_upd}, ?{p_id})"));
    }

    page_params.push(((limit + 1) as i64).into());
    let limit_idx = page_params.len();

    let mut ids = {
        let sql = format!(
            "{search_cte} SELECT e.id FROM entries e WHERE {}
             ORDER BY e.updated_at DESC, e.id DESC LIMIT ?{limit_idx}",
            page_clauses.join(" AND ")
        );
        let mut stmt = tx.prepare_cached(&sql).map_err(sql_error)?;
        stmt.query_map(rusqlite::params_from_iter(&page_params), |row| {
            row.get::<_, String>(0)
        })
        .and_then(Iterator::collect::<rusqlite::Result<Vec<_>>>)
        .map_err(sql_error)?
    };
    let has_next = ids.len() > limit;
    ids.truncate(limit);
    let items = load_entry_summaries(&tx, &ids)?;
    tx.commit().map_err(sql_error)?;

    let next_cursor = items.last().filter(|_| has_next).map(|last| {
        format!(
            "{}|{}|{}",
            last.updated_at,
            last.id,
            sha256_hex(filter_sig.as_bytes())
        )
    });

    Ok(EntryListResponse {
        items,
        next_cursor,
        total_count,
    })
}

fn alias_prefix_range(prefix: &str) -> Option<(String, String)> {
    for (index, ch) in prefix.char_indices().rev() {
        let next = u32::from(ch) + 1;
        // Unicode scalar values skip the surrogate interval.
        if let Some(next) = char::from_u32(if next == 0xD800 { 0xE000 } else { next }) {
            return Some((prefix.to_owned(), format!("{}{next}", &prefix[..index])));
        }
    }
    None
}

fn load_entry_summaries(conn: &Connection, ids: &[String]) -> Result<Vec<EntrySummary>, ApiError> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let sql = format!(
        "WITH page(id) AS MATERIALIZED (SELECT id FROM entries WHERE id IN ({})),
              sense_counts AS (
                  SELECT s.entry_id, COUNT(*) AS total FROM page CROSS JOIN senses s ON s.entry_id = page.id
                  GROUP BY s.entry_id
              ),
              tip_counts AS (
                  SELECT t.entry_id, COUNT(*) AS total FROM page CROSS JOIN tips t ON t.entry_id = page.id
                  GROUP BY t.entry_id
              )
         SELECT e.id, e.revision, e.source_lang, e.target_lang, e.lemma, e.kind, e.phonetic,
                e.status, e.tags_json, e.lookup_count, e.updated_at,
                COALESCE(sc.total, 0), COALESCE(tc.total, 0),
                (SELECT gloss FROM senses WHERE entry_id = e.id ORDER BY created_at, id LIMIT 1),
                COALESCE(rs.state, 'unscheduled'), rs.due_at
         FROM page JOIN entries e ON e.id = page.id
         LEFT JOIN sense_counts sc ON sc.entry_id = page.id
         LEFT JOIN tip_counts tc ON tc.entry_id = page.id
         LEFT JOIN review_states rs ON rs.entry_id = page.id
         ORDER BY e.updated_at DESC, e.id DESC", placeholders(ids.len())
    );
    let mut stmt = conn.prepare_cached(&sql).map_err(sql_error)?;
    stmt.query_map(rusqlite::params_from_iter(ids), |row| {
        Ok(EntrySummary {
            id: row.get(0)?,
            revision: row.get(1)?,
            source_lang: row.get(2)?,
            target_lang: row.get(3)?,
            lemma: row.get(4)?,
            kind: read_enum(row, 5)?,
            phonetic: row.get(6)?,
            status: read_enum(row, 7)?,
            tags: read_json(row, 8)?,
            lookup_count: row.get(9)?,
            updated_at: row.get(10)?,
            sense_count: row.get(11)?,
            tip_count: row.get(12)?,
            primary_gloss: row.get(13)?,
            review_state: read_enum(row, 14)?,
            due_at: row.get(15)?,
        })
    })
    .and_then(Iterator::collect)
    .map_err(sql_error)
}

pub fn get_entry(conn: &mut Connection, entry_id: &str) -> Result<EntryDetail, ApiError> {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Deferred)
        .map_err(|e| ApiError::internal(e.to_string()))?;
    let detail = load_entry_detail_conn(&tx, entry_id)?
        .ok_or_else(|| ApiError::not_found(format!("Entry '{entry_id}' not found")))?;
    tx.commit().map_err(|e| ApiError::internal(e.to_string()))?;
    Ok(detail)
}

pub fn patch_entry(
    conn: &mut Connection,
    entry_id: &str,
    req: &PatchEntryRequest,
) -> Result<EntryDetail, ApiError> {
    let now = now_ms();
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| ApiError::internal(e.to_string()))?;

    let row = tx
        .query_row(
            "SELECT revision, kind, phonetic, forms_json, tags_json, normalized_lemma FROM entries WHERE id = ?1",
            params![entry_id],
            |r| Ok((
                r.get::<_, u64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
            )),
        )
        .optional()
        .map_err(|e| ApiError::internal(e.to_string()))?;
    let Some((cur_rev, cur_kind_s, cur_phonetic, cur_forms_j, cur_tags_j, normalized_lemma)) = row
    else {
        return Err(ApiError::not_found(format!("Entry '{entry_id}' not found")));
    };
    if cur_rev != req.expected_revision {
        return Err(ApiError::conflict(format!(
            "Revision mismatch for entry '{entry_id}': expected {}, actual {}",
            req.expected_revision, cur_rev
        )));
    }

    let next_kind = req
        .kind
        .map(|k| k.as_str().to_string())
        .unwrap_or(cur_kind_s);
    let next_phonetic = match &req.phonetic {
        PatchField::Omitted => cur_phonetic,
        PatchField::Null => None,
        PatchField::Value(p) => {
            let trimmed = p.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        }
    };
    let next_forms_j = match &req.forms {
        Some(forms) => serde_json::to_string(&sanitize_forms(forms, &normalized_lemma))
            .map_err(|e| ApiError::internal(e.to_string()))?,
        None => cur_forms_j.clone(),
    };
    let next_tags_j = match &req.tags {
        Some(t) => serde_json::to_string(&dedup_clean_strings(t))
            .map_err(|e| ApiError::internal(e.to_string()))?,
        None => cur_tags_j,
    };

    if let Some(status) = req.status {
        tx.execute(
            "UPDATE entries SET status = ?2 WHERE id = ?1",
            params![entry_id, status.as_str()],
        )
        .map_err(|e| ApiError::internal(e.to_string()))?;
    }

    let mut deleted_sense = false;
    for op in &req.senses {
        match op {
            PatchSenseOp::Add { sense } => {
                if sense.pos.trim().is_empty()
                    || sense.gloss.trim().is_empty()
                    || sense.definition.trim().is_empty()
                {
                    return Err(ApiError::invalid_request(
                        "New sense pos, gloss, and definition must be non-empty",
                    ));
                }
                insert_sense(&tx, entry_id, sense, now)?;
                let cur_state: Option<String> = tx
                    .query_row(
                        "SELECT state FROM review_states WHERE entry_id = ?1",
                        params![entry_id],
                        |r| r.get(0),
                    )
                    .optional()
                    .map_err(|e| ApiError::internal(e.to_string()))?;
                if cur_state.as_deref() == Some("unscheduled") || cur_state.is_none() {
                    upsert_review_state(&tx, entry_id, &initial_new_review_state(now))?;
                }
            }
            PatchSenseOp::Update {
                sense_id,
                pos,
                gloss,
                definition,
                usage_note,
                collocations,
                examples,
            } => {
                let cur_sense: Option<(String, String, String, Option<String>, String, String)> = tx
                    .query_row(
                        "SELECT pos, gloss, definition, usage_note, collocations_json, examples_json FROM senses WHERE id = ?1 AND entry_id = ?2",
                        params![sense_id, entry_id],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
                    )
                    .optional()
                    .map_err(|e| ApiError::internal(e.to_string()))?;
                let Some((c_pos, c_gloss, c_def, c_usage, c_col, c_ex)) = cur_sense else {
                    return Err(ApiError::not_found(format!(
                        "Sense '{sense_id}' not found on entry '{entry_id}'"
                    )));
                };
                let n_pos = pos.as_deref().map(str::trim).unwrap_or(&c_pos);
                let n_gloss = gloss.as_deref().map(str::trim).unwrap_or(&c_gloss);
                let n_def = definition.as_deref().map(str::trim).unwrap_or(&c_def);
                if n_pos.is_empty() || n_gloss.is_empty() || n_def.is_empty() {
                    return Err(ApiError::invalid_request(
                        "Sense pos, gloss, and definition cannot be empty",
                    ));
                }
                let n_usage = match usage_note {
                    PatchField::Omitted => c_usage,
                    PatchField::Null => None,
                    PatchField::Value(v) => {
                        let t = v.trim();
                        (!t.is_empty()).then(|| t.to_string())
                    }
                };
                let n_col = match collocations {
                    Some(v) => {
                        serde_json::to_string(v).map_err(|e| ApiError::internal(e.to_string()))?
                    }
                    None => c_col,
                };
                let n_ex = match examples {
                    Some(v) => {
                        serde_json::to_string(v).map_err(|e| ApiError::internal(e.to_string()))?
                    }
                    None => c_ex,
                };
                tx.execute(
                    "UPDATE senses SET pos = ?3, gloss = ?4, definition = ?5, usage_note = ?6, collocations_json = ?7, examples_json = ?8 WHERE id = ?1 AND entry_id = ?2",
                    params![
                        sense_id,
                        entry_id,
                        n_pos,
                        n_gloss,
                        n_def,
                        n_usage,
                        n_col,
                        n_ex,
                    ],
                )
                .map_err(|e| ApiError::internal(e.to_string()))?;
            }
            PatchSenseOp::Delete { sense_id } => {
                // Keep tips on the entry when their sense is deleted.
                tx.execute(
                    "UPDATE tips SET sense_id = NULL WHERE entry_id = ?1 AND sense_id = ?2",
                    params![entry_id, sense_id],
                )
                .map_err(|e| ApiError::internal(e.to_string()))?;
                let deleted = tx
                    .execute(
                        "DELETE FROM senses WHERE id = ?1 AND entry_id = ?2",
                        params![sense_id, entry_id],
                    )
                    .map_err(|e| ApiError::internal(e.to_string()))?;
                if deleted == 0 {
                    return Err(ApiError::not_found(format!(
                        "Sense '{sense_id}' not found on entry '{entry_id}'"
                    )));
                }
                deleted_sense = true;
            }
        }
    }

    if deleted_sense {
        let remaining_senses: u32 = tx
            .query_row(
                "SELECT COUNT(*) FROM senses WHERE entry_id = ?1",
                params![entry_id],
                |r| r.get(0),
            )
            .map_err(|e| ApiError::internal(e.to_string()))?;
        if remaining_senses == 0 {
            return Err(ApiError::invalid_request(
                "Cannot delete the last sense of an entry; delete the entry instead",
            ));
        }
    }

    let next_rev = cur_rev.saturating_add(1);
    tx.execute(
        "UPDATE entries SET revision = ?2, kind = ?3, phonetic = ?4, forms_json = ?5, tags_json = ?6, updated_at = ?7 WHERE id = ?1",
        params![
            entry_id,
            next_rev,
            next_kind,
            next_phonetic,
            next_forms_j,
            next_tags_j,
            now,
        ],
    )
    .map_err(|e| ApiError::internal(e.to_string()))?;

    let forms_changed = next_forms_j != cur_forms_j;
    if forms_changed {
        rebuild_aliases(&tx, entry_id)?;
    }
    if forms_changed || !req.senses.is_empty() {
        rebuild_fts(&tx, entry_id)?;
    }
    let detail = load_entry_detail_conn(&tx, entry_id)?
        .ok_or_else(|| ApiError::internal("Entry missing after patch"))?;
    tx.commit().map_err(|e| ApiError::internal(e.to_string()))?;
    Ok(detail)
}

pub fn delete_entry(
    conn: &mut Connection,
    entry_id: &str,
    expected_revision: Option<u64>,
) -> Result<(), ApiError> {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| ApiError::internal(e.to_string()))?;

    let entry: Option<(u64, i64)> = tx
        .query_row(
            "SELECT revision, fts_rowid FROM entries WHERE id = ?1",
            params![entry_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(|e| ApiError::internal(e.to_string()))?;
    let Some((cur_rev, fts_rowid)) = entry else {
        return Err(ApiError::not_found(format!("Entry '{entry_id}' not found")));
    };
    if let Some(exp) = expected_revision
        && exp != cur_rev
    {
        return Err(ApiError::conflict(format!(
            "Revision mismatch deleting entry '{entry_id}': expected {exp}, actual {cur_rev}"
        )));
    }

    tx.execute("DELETE FROM entries_fts WHERE rowid = ?1", [fts_rowid])
        .map_err(|e| ApiError::internal(e.to_string()))?;
    tx.execute("DELETE FROM entries WHERE id = ?1", params![entry_id])
        .map_err(|e| ApiError::internal(e.to_string()))?;
    tx.commit().map_err(|e| ApiError::internal(e.to_string()))?;
    Ok(())
}

pub fn patch_tip(
    conn: &mut Connection,
    entry_id: &str,
    tip_id: &str,
    req: &PatchTipRequest,
) -> Result<EntryDetail, ApiError> {
    let now = now_ms();
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| ApiError::internal(e.to_string()))?;

    let cur_rev: Option<u64> = tx
        .query_row(
            "SELECT revision FROM entries WHERE id = ?1",
            params![entry_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| ApiError::internal(e.to_string()))?;
    let Some(cur_rev) = cur_rev else {
        return Err(ApiError::not_found(format!("Entry '{entry_id}' not found")));
    };
    if cur_rev != req.expected_revision {
        return Err(ApiError::conflict(format!(
            "Revision mismatch updating tip '{tip_id}': expected {}, actual {cur_rev}",
            req.expected_revision
        )));
    }

    let tip_row: Option<(Option<String>, String, Option<String>, String)> = tx
        .query_row(
            "SELECT sense_id, kind, title, content FROM tips WHERE id = ?1 AND entry_id = ?2",
            params![tip_id, entry_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()
        .map_err(|e| ApiError::internal(e.to_string()))?;
    let Some((cur_sense_id, cur_kind, cur_title, cur_content)) = tip_row else {
        return Err(ApiError::not_found(format!(
            "Tip '{tip_id}' not found on entry '{entry_id}'"
        )));
    };

    let next_sense_id = match &req.sense_id {
        PatchField::Omitted => cur_sense_id,
        PatchField::Null => None,
        PatchField::Value(sid) => {
            let owns: Option<String> = tx
                .query_row(
                    "SELECT id FROM senses WHERE id = ?1 AND entry_id = ?2",
                    params![sid, entry_id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|e| ApiError::internal(e.to_string()))?;
            if owns.is_none() {
                return Err(ApiError::not_found(format!(
                    "Sense '{sid}' not found on entry '{entry_id}'"
                )));
            }
            Some(sid.clone())
        }
    };
    let next_kind = req.kind.map(|k| k.as_str().to_string()).unwrap_or(cur_kind);
    let next_title = match &req.title {
        PatchField::Omitted => cur_title,
        PatchField::Null => None,
        PatchField::Value(t) => {
            let trimmed = t.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        }
    };
    let next_content = match &req.content {
        Some(c) => {
            let trimmed = c.trim();
            if trimmed.is_empty() {
                return Err(ApiError::invalid_request("tip content cannot be empty"));
            }
            trimmed.to_string()
        }
        None => cur_content,
    };

    tx.execute(
        "UPDATE tips SET sense_id = ?3, kind = ?4, title = ?5, content = ?6 WHERE id = ?1 AND entry_id = ?2",
        params![
            tip_id,
            entry_id,
            next_sense_id,
            next_kind,
            next_title,
            next_content,
        ],
    )
    .map_err(|e| ApiError::internal(e.to_string()))?;

    let next_rev = cur_rev.saturating_add(1);
    tx.execute(
        "UPDATE entries SET revision = ?2, updated_at = ?3 WHERE id = ?1",
        params![entry_id, next_rev, now],
    )
    .map_err(|e| ApiError::internal(e.to_string()))?;

    rebuild_fts(&tx, entry_id)?;
    let detail = load_entry_detail_conn(&tx, entry_id)?
        .ok_or_else(|| ApiError::internal("Entry missing after tip patch"))?;
    tx.commit().map_err(|e| ApiError::internal(e.to_string()))?;
    Ok(detail)
}

pub fn delete_tip(
    conn: &mut Connection,
    entry_id: &str,
    tip_id: &str,
    expected_revision: u64,
) -> Result<EntryDetail, ApiError> {
    let now = now_ms();
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| ApiError::internal(e.to_string()))?;

    let cur_rev: Option<u64> = tx
        .query_row(
            "SELECT revision FROM entries WHERE id = ?1",
            params![entry_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| ApiError::internal(e.to_string()))?;
    let Some(cur_rev) = cur_rev else {
        return Err(ApiError::not_found(format!("Entry '{entry_id}' not found")));
    };
    if cur_rev != expected_revision {
        return Err(ApiError::conflict(format!(
            "Revision mismatch deleting tip '{tip_id}': expected {expected_revision}, actual {cur_rev}"
        )));
    }

    let deleted = tx
        .execute(
            "DELETE FROM tips WHERE id = ?1 AND entry_id = ?2",
            params![tip_id, entry_id],
        )
        .map_err(|e| ApiError::internal(e.to_string()))?;
    if deleted == 0 {
        return Err(ApiError::not_found(format!(
            "Tip '{tip_id}' not found on entry '{entry_id}'"
        )));
    }

    let next_rev = cur_rev.saturating_add(1);
    tx.execute(
        "UPDATE entries SET revision = ?2, updated_at = ?3 WHERE id = ?1",
        params![entry_id, next_rev, now],
    )
    .map_err(|e| ApiError::internal(e.to_string()))?;

    rebuild_fts(&tx, entry_id)?;
    let detail = load_entry_detail_conn(&tx, entry_id)?
        .ok_or_else(|| ApiError::internal("Entry missing after tip delete"))?;
    tx.commit().map_err(|e| ApiError::internal(e.to_string()))?;
    Ok(detail)
}

fn validate_filter_lang(lang: Option<&str>) -> Result<Option<String>, ApiError> {
    lang.map(validate_bcp47_lang)
        .transpose()
        .map_err(|e| ApiError::invalid_request(e.to_string()))
}

pub fn get_due_reviews(
    conn: &mut Connection,
    limit: usize,
    source_lang: Option<&str>,
    target_lang: Option<&str>,
) -> Result<DueReviewsResponse, ApiError> {
    let limit = limit.clamp(1, 200);
    let source_lang = validate_filter_lang(source_lang)?;
    let target_lang = validate_filter_lang(target_lang)?;
    let now = now_ms();
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Deferred)
        .map_err(|e| ApiError::internal(e.to_string()))?;

    // Drive the join in due order even when language filters are selective.
    let mut eligible = format!(
        "FROM review_states rs CROSS JOIN entries e ON e.id = rs.entry_id WHERE {REVIEW_ELIGIBLE_SQL}"
    );
    let mut filters = vec![rusqlite::types::Value::from(now)];
    for (column, lang) in [("source_lang", source_lang), ("target_lang", target_lang)] {
        if let Some(lang) = lang {
            eligible.push_str(&format!(" AND e.{column} = ?"));
            filters.push(lang.into());
        }
    }
    let total_due = tx
        .query_row(
            &format!("SELECT COUNT(*) {eligible}"),
            rusqlite::params_from_iter(&filters),
            |row| row.get(0),
        )
        .map_err(sql_error)?;

    filters.push((limit as i64).into());
    let ids = {
        let sql = format!("SELECT rs.entry_id {eligible} ORDER BY rs.due_at, rs.entry_id LIMIT ?");
        let mut stmt = tx.prepare_cached(&sql).map_err(sql_error)?;
        stmt.query_map(rusqlite::params_from_iter(&filters), |row| {
            row.get::<_, String>(0)
        })
        .and_then(Iterator::collect::<rusqlite::Result<Vec<_>>>)
        .map_err(sql_error)?
    };

    let mut details = load_entry_details(&tx, &ids.iter().map(String::as_str).collect::<Vec<_>>())?;
    let mut items = Vec::with_capacity(ids.len());
    for id in ids {
        let entry = details
            .remove(&id)
            .ok_or_else(|| ApiError::internal("Due entry missing"))?;
        let previews = preview_all_ratings(&entry.review, now).map_err(ApiError::internal)?;
        items.push(DueCard { entry, previews });
    }
    tx.commit().map_err(|e| ApiError::internal(e.to_string()))?;

    Ok(DueReviewsResponse {
        as_of: now,
        scheduler_policy_version: SCHEDULER_POLICY_VERSION.into(),
        items,
        total_due,
    })
}

pub fn submit_review(
    conn: &mut Connection,
    idempotency_key: &str,
    req: &SubmitReviewRequest,
) -> Result<StoredResponse, ApiError> {
    let server_now = now_ms();
    const MAX_CLIENT_CLOCK_LEAD_MS: i64 = 60_000;
    if let Some(client_now) = req.as_of
        && client_now > server_now.saturating_add(MAX_CLIENT_CLOCK_LEAD_MS)
    {
        return Err(ApiError::invalid_request(
            "Review as_of timestamp cannot be in the future",
        ));
    }
    let effective_now = req.as_of.unwrap_or(server_now);
    let scope = "POST:/v1/reviews";
    let req_bytes = serde_json::to_vec(req).map_err(|e| ApiError::internal(e.to_string()))?;
    let req_hash = sha256_hex(&req_bytes);

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| ApiError::internal(e.to_string()))?;

    if let Some(replay) = check_or_replay(&tx, scope, idempotency_key, &req_hash)? {
        return Ok(replay);
    }

    let (revision, status, created_at, has_sense, review): (_, EntryStatus, i64, bool, _) = tx
        .query_row(
            &format!(
                "SELECT e.revision, e.status, e.created_at,
                    EXISTS (SELECT 1 FROM senses s WHERE s.entry_id = e.id), {REVIEW_COLUMNS}
             FROM entries e LEFT JOIN review_states rs ON rs.entry_id = e.id WHERE e.id = ?1"
            ),
            [&req.entry_id],
            |row| {
                Ok((
                    row.get::<_, u64>(0)?,
                    read_enum(row, 1)?,
                    row.get(2)?,
                    row.get(3)?,
                    read_review(row, 4)?,
                ))
            },
        )
        .optional()
        .map_err(sql_error)?
        .ok_or_else(|| ApiError::not_found(format!("Entry '{}' not found", req.entry_id)))?;
    if revision != req.expected_revision {
        return Err(ApiError::conflict(format!(
            "Revision mismatch reviewing entry '{}': expected {}, actual {}",
            req.entry_id, req.expected_revision, revision
        )));
    }
    if status != EntryStatus::Learning
        || !has_sense
        || review.state == ReviewPhase::Unscheduled
        || !review.due_at.is_some_and(|due| due <= server_now)
    {
        return Err(ApiError::conflict(format!(
            "Entry '{}' is not currently due/eligible for review",
            req.entry_id
        )));
    }
    if let Some(client_now) = req.as_of {
        let min_allowed = review.last_reviewed_at.unwrap_or(created_at);
        if client_now < min_allowed {
            return Err(ApiError::invalid_request(
                "Review as_of timestamp cannot precede last review or entry creation",
            ));
        }
    }

    let next_res =
        schedule_review(&review, req.rating, effective_now).map_err(ApiError::invalid_request)?;

    let prev_json =
        serde_json::to_string(&review).map_err(|e| ApiError::internal(e.to_string()))?;
    let next_json = serde_json::to_string(&next_res.next_state)
        .map_err(|e| ApiError::internal(e.to_string()))?;
    let log_id = Uuid::now_v7().to_string();

    tx.execute(
        "INSERT INTO review_logs(id, entry_id, rating, reviewed_at, scheduler_policy_version, prev_state_json, next_state_json, idempotency_key) \
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            log_id,
            req.entry_id,
            req.rating.as_str(),
            effective_now,
            SCHEDULER_POLICY_VERSION,
            prev_json,
            next_json,
            idempotency_key,
        ],
    )
    .map_err(|e| ApiError::internal(format!("Failed writing review_log: {e}")))?;

    upsert_review_state(&tx, &req.entry_id, &next_res.next_state)?;
    let next_rev = revision.saturating_add(1);
    tx.execute(
        "UPDATE entries SET revision = ?2, updated_at = ?3 WHERE id = ?1",
        params![req.entry_id, next_rev, effective_now],
    )
    .map_err(|e| ApiError::internal(e.to_string()))?;

    let resp = SubmitReviewResponse {
        entry_id: req.entry_id.clone(),
        entry_revision: next_rev,
        review_log_id: log_id,
        review: next_res.next_state,
        interval_days: next_res.interval_days,
    };
    let body = serde_json::to_string(&resp).map_err(|e| ApiError::internal(e.to_string()))?;
    store_idempotency(
        &tx,
        scope,
        idempotency_key,
        &req_hash,
        200,
        &body,
        effective_now,
    )?;
    tx.commit().map_err(|e| ApiError::internal(e.to_string()))?;
    Ok(StoredResponse { status: 200, body })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportFormat {
    AnkiTsv,
    Json,
}

const EXPORT_ORDER: &str = "ORDER BY normalized_lemma, source_lang, id";
const EXPORT_CHUNK_SIZE: usize = 16;

pub fn export_snapshot(conn: &mut Connection, format: ExportFormat) -> Result<String, ApiError> {
    let exported_at = now_ms();
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Deferred)
        .map_err(sql_error)?;
    let mut out = BoundedWriter::new(Vec::new());
    match format {
        ExportFormat::AnkiTsv => export_anki(&tx, &mut out)?,
        ExportFormat::Json => {
            #[derive(Serialize)]
            struct Snapshot<'a> {
                export_version: u32,
                exported_at: i64,
                scheduler_policy_version: &'static str,
                entries: ExportEntries<'a>,
            }

            write_export_json(
                &mut out,
                &Snapshot {
                    export_version: 1,
                    exported_at,
                    scheduler_policy_version: SCHEDULER_POLICY_VERSION,
                    entries: ExportEntries(&tx),
                },
            )
            .map_err(|err| ApiError::internal(err.to_string()))?;
        }
    }
    tx.commit().map_err(sql_error)?;
    String::from_utf8(out.into_inner()).map_err(|err| ApiError::internal(err.to_string()))
}

fn export_anki(conn: &Connection, out: &mut BoundedWriter<Vec<u8>>) -> Result<(), ApiError> {
    write_anki_tsv_header(out).map_err(|err| ApiError::internal(err.to_string()))?;
    let mut stmt = conn
        .prepare_cached(&format!(
            "SELECT id, lemma, phonetic, tags_json FROM entries {EXPORT_ORDER}"
        ))
        .map_err(sql_error)?;
    let mut rows = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<String>>(2)?,
                read_json::<Vec<String>>(row, 3)?,
            ))
        })
        .map_err(sql_error)?;
    loop {
        let entries = rows
            .by_ref()
            .take(EXPORT_CHUNK_SIZE)
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(sql_error)?;
        if entries.is_empty() {
            break;
        }
        let ids: Vec<_> = entries.iter().map(|(id, ..)| id.as_str()).collect();
        let mut senses = load_senses(conn, &ids)?;
        let mut tips = load_tips(conn, &ids)?;
        for (id, lemma, phonetic, tags) in entries {
            write_anki_tsv_row(
                out,
                AnkiRow {
                    senses: &senses.remove(&id).unwrap_or_default(),
                    tips: &tips.remove(&id).unwrap_or_default(),
                    id: &id,
                    lemma: &lemma,
                    phonetic: phonetic.as_deref(),
                    tags: &tags,
                },
            )
            .map_err(|err| ApiError::internal(err.to_string()))?;
        }
    }
    Ok(())
}

struct ExportEntries<'a>(&'a Connection);

impl Serialize for ExportEntries<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let conn = self.0;
        let mut stmt = conn
            .prepare_cached(&format!("SELECT id FROM entries {EXPORT_ORDER}"))
            .map_err(S::Error::custom)?;
        let mut rows = stmt
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(S::Error::custom)?;
        let mut seq = serializer.serialize_seq(None)?;
        loop {
            let entries = rows
                .by_ref()
                .take(EXPORT_CHUNK_SIZE)
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(S::Error::custom)?;
            if entries.is_empty() {
                break;
            }
            let ids: Vec<_> = entries.iter().map(String::as_str).collect();
            let mut details =
                load_entry_details(conn, &ids).map_err(|err| S::Error::custom(err.message))?;
            let mut logs = load_children(
                conn,
                &ids,
                "SELECT id, entry_id, rating, reviewed_at, scheduler_policy_version,
                        prev_state_json, next_state_json, idempotency_key
                 FROM review_logs WHERE entry_id IN ({ids}) ORDER BY entry_id, reviewed_at, id",
                |row| {
                    let entry_id: String = row.get(1)?;
                    Ok((
                        entry_id.clone(),
                        ReviewLog {
                            id: row.get(0)?,
                            entry_id,
                            rating: read_enum(row, 2)?,
                            reviewed_at: row.get(3)?,
                            scheduler_policy_version: row.get(4)?,
                            prev_state_json: row.get(5)?,
                            next_state_json: row.get(6)?,
                            idempotency_key: row.get(7)?,
                        },
                    ))
                },
            )
            .map_err(|err| S::Error::custom(err.message))?;

            for id in ids {
                seq.serialize_element(&ExportEntryRecord {
                    entry: details
                        .remove(id)
                        .ok_or_else(|| S::Error::custom("Export entry missing"))?,
                    review_logs: logs.remove(id).unwrap_or_default(),
                })?;
            }
        }
        seq.end()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streaming_exports_preserve_format_across_chunks() {
        let mut conn = Connection::open_in_memory().unwrap();
        super::super::migrations::run_migrations(&conn, now_ms()).unwrap();

        for index in (0..=EXPORT_CHUNK_SIZE).rev() {
            let request = serde_json::from_value(serde_json::json!({
                "lemma": format!("Lesson {index:02}"),
                "source_lang": "en",
                "target_lang": "fr",
                "kind": "word",
                "status": "learning",
                "sense": { "pos": "noun", "gloss": "meaning", "definition": "A definition." }
            }))
            .unwrap();
            save_entry(&mut conn, &index.to_string(), &request).unwrap();
        }

        let json = export_snapshot(&mut conn, ExportFormat::Json).unwrap();
        let snapshot: vocab_core::ExportSnapshot = serde_json::from_str(&json).unwrap();
        assert_eq!(snapshot.entries.len(), EXPORT_CHUNK_SIZE + 1);
        assert_eq!(snapshot.entries[0].entry.lemma, "Lesson 00");
        assert_eq!(
            json,
            vocab_core::export::render_export_json(&snapshot).unwrap()
        );
        let tsv = export_snapshot(&mut conn, ExportFormat::AnkiTsv).unwrap();
        assert_eq!(tsv, vocab_core::export::render_anki_tsv(&snapshot).unwrap());
    }

    #[test]
    fn language_scope_counts_and_limits_use_the_same_eligible_rows() {
        let mut conn = Connection::open_in_memory().unwrap();
        super::super::migrations::run_migrations(&conn, now_ms()).unwrap();

        for (lemma, source, target, status, updated, due) in [
            ("outside-target", "en", "fr", "learning", 10, 1),
            ("outside-source", "ja", "de", "learning", 10, 2),
            ("inside-scope", "en", "de", "learning", 20, 3),
            ("inside-mastered", "en", "de", "mastered", 21, 4),
        ] {
            let request = serde_json::from_value(serde_json::json!({
                "lemma": lemma,
                "source_lang": source,
                "target_lang": target,
                "status": status,
                "kind": "word",
                "sense": { "pos": "noun", "gloss": "meaning", "definition": "A definition." }
            }))
            .unwrap();
            save_entry(&mut conn, &Uuid::now_v7().to_string(), &request).unwrap();
            conn.execute(
                "UPDATE entries SET updated_at = ?1 WHERE lemma = ?2",
                params![updated, lemma],
            )
            .unwrap();
            conn.execute(
                "UPDATE review_states SET due_at = ?1 WHERE entry_id IN (SELECT id FROM entries WHERE lemma = ?2)",
                params![due, lemma],
            ).unwrap();
        }
        let health = get_health(&mut conn).unwrap();
        let summaries: Vec<_> = health
            .language_pairs
            .iter()
            .map(|pair| {
                (
                    pair.source_lang.as_str(),
                    pair.target_lang.as_str(),
                    pair.total_entries,
                    pair.due_count,
                    pair.last_updated_at,
                )
            })
            .collect();
        assert_eq!(
            summaries,
            [
                ("en", "de", 2, 1, 21),
                ("en", "fr", 1, 1, 10),
                ("ja", "de", 1, 1, 10)
            ]
        );
        assert_eq!(health.due_count, 3);

        let query = ListEntriesQuery {
            source_lang: Some("EN".into()),
            target_lang: Some("DE".into()),
            limit: 1,
            ..Default::default()
        };
        let page = list_entries(&mut conn, &query).unwrap();
        assert_eq!(page.total_count, 2);
        assert_eq!(page.items[0].lemma, "inside-mastered");
        let without_total = ListEntriesQuery {
            cursor: page.next_cursor.clone(),
            include_total: Some(false),
            ..query
        };
        let next_page = list_entries(&mut conn, &without_total).unwrap();
        assert_eq!(next_page.total_count, 0);
        assert_eq!(next_page.items[0].lemma, "inside-scope");
        assert_eq!(next_page.items[0].sense_count, 1);
        assert_eq!(next_page.items[0].primary_gloss.as_deref(), Some("meaning"));
        assert!(next_page.next_cursor.is_none());

        let wrong_scope = ListEntriesQuery {
            target_lang: Some("fr".into()),
            cursor: page.next_cursor,
            ..without_total
        };
        assert!(list_entries(&mut conn, &wrong_scope).is_err());

        let due = get_due_reviews(&mut conn, 1, Some("EN"), Some("DE")).unwrap();
        assert_eq!(due.total_due, 1);
        assert_eq!(due.items[0].entry.lemma, "inside-scope");
    }

    #[test]
    fn normalized_gloss_strips_parentheticals_without_merging_conflicting_homonyms() {
        let mut conn = Connection::open_in_memory().unwrap();
        super::super::migrations::run_migrations(&conn, now_ms()).unwrap();

        let first = serde_json::from_value(serde_json::json!({
            "lemma": "package manager",
            "source_lang": "en",
            "target_lang": "zh-cn",
            "status": "learning",
            "kind": "term",
            "sense": {
                "pos": "n.",
                "gloss": "包管理器",
                "definition": "A software tool that automates package management."
            }
        }))
        .unwrap();
        let saved1: SavedEntryResponse = serde_json::from_str(
            &save_entry(&mut conn, &Uuid::now_v7().to_string(), &first)
                .unwrap()
                .body,
        )
        .unwrap();
        assert!(!saved1.merged);

        // Merging a qualified variant whose base matches the stored bare gloss must not add a duplicate sense.
        let dup_variant = serde_json::from_value(serde_json::json!({
            "lemma": "package manager",
            "source_lang": "en",
            "target_lang": "zh-cn",
            "status": "learning",
            "kind": "term",
            "sense": {
                "pos": "n.",
                "gloss": "（随编程语言工具链提供的）包管理器，用于自动下载依赖",
                "definition": "Another wording for package manager."
            }
        }))
        .unwrap();
        let saved2: SavedEntryResponse = serde_json::from_str(
            &save_entry(&mut conn, &Uuid::now_v7().to_string(), &dup_variant)
                .unwrap()
                .body,
        )
        .unwrap();
        assert!(saved2.merged);
        let detail = get_entry(&mut conn, &saved1.id).unwrap();
        assert_eq!(detail.senses.len(), 1);

        // Conflicting parenthetical qualifiers ("river" vs "financial") remain distinct senses.
        let bank_river = serde_json::from_value(serde_json::json!({
            "lemma": "bank",
            "source_lang": "en",
            "target_lang": "zh-cn",
            "status": "learning",
            "kind": "word",
            "sense": {
                "pos": "n.",
                "gloss": "bank (river)",
                "definition": "The land alongside a river."
            }
        }))
        .unwrap();
        let bank1: SavedEntryResponse = serde_json::from_str(
            &save_entry(&mut conn, &Uuid::now_v7().to_string(), &bank_river)
                .unwrap()
                .body,
        )
        .unwrap();
        let bank_fin = serde_json::from_value(serde_json::json!({
            "lemma": "bank",
            "source_lang": "en",
            "target_lang": "zh-cn",
            "status": "learning",
            "kind": "word",
            "sense": {
                "pos": "n.",
                "gloss": "bank (financial)",
                "definition": "A financial institution."
            }
        }))
        .unwrap();
        save_entry(&mut conn, &Uuid::now_v7().to_string(), &bank_fin).unwrap();
        let bank_detail = get_entry(&mut conn, &bank1.id).unwrap();
        assert_eq!(bank_detail.senses.len(), 2);
    }

    #[test]
    fn hyphen_and_space_variants_unify_across_save_merge_match_and_search() {
        let mut conn = Connection::open_in_memory().unwrap();
        super::super::migrations::run_migrations(&conn, now_ms()).unwrap();

        let create = serde_json::from_value(serde_json::json!({
            "lemma": "auto-complete",
            "source_lang": "en",
            "target_lang": "zh-cn",
            "status": "learning",
            "kind": "term",
            "forms": ["auto complete", "auto-completes", "auto completes"],
            "sense": {
                "pos": "n.",
                "gloss": "自动补全",
                "definition": "Automatically completing user input."
            }
        }))
        .unwrap();
        let saved: SavedEntryResponse = serde_json::from_str(
            &save_entry(&mut conn, &Uuid::now_v7().to_string(), &create)
                .unwrap()
                .body,
        )
        .unwrap();
        assert!(!saved.merged);
        let detail = get_entry(&mut conn, &saved.id).unwrap();
        assert_eq!(detail.normalized_lemma, "auto complete");
        assert_eq!(detail.forms, vec!["auto-completes"]);

        let merge_spaced = serde_json::from_value(serde_json::json!({
            "lemma": "auto complete",
            "source_lang": "en",
            "target_lang": "zh-cn",
            "status": "learning",
            "kind": "term",
            "forms": ["auto completes"],
            "sense": {
                "pos": "n.",
                "gloss": "自动补全",
                "definition": "Duplicate wording."
            }
        }))
        .unwrap();
        let merged: SavedEntryResponse = serde_json::from_str(
            &save_entry(&mut conn, &Uuid::now_v7().to_string(), &merge_spaced)
                .unwrap()
                .body,
        )
        .unwrap();
        assert!(merged.merged);
        assert_eq!(merged.id, saved.id);

        for probe in [
            "auto complete",
            "auto-complete",
            "This editor has great auto-complete for Rust.",
            "This editor has great auto completes for Rust.",
        ] {
            let m = match_text(
                &mut conn,
                &MatchRequest {
                    source_lang: "en".into(),
                    text: probe.into(),
                    limit: 10,
                },
            )
            .unwrap();
            assert_eq!(m.matches.len(), 1, "probe={probe:?}");
            assert_eq!(m.matches[0].entry_id, saved.id);
        }

        for q in ["auto complete", "auto-complete"] {
            let page = list_entries(
                &mut conn,
                &ListEntriesQuery {
                    q: Some(q.into()),
                    ..Default::default()
                },
            )
            .unwrap();
            assert_eq!(page.items.len(), 1, "q={q:?}");
            assert_eq!(page.items[0].id, saved.id);
        }
    }
}
