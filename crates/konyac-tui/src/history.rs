use serde::{Deserialize, Serialize};
use std::fs::{DirBuilder, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;

pub const MAX_HISTORY_FILE_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_ENTRY_TEXT_BYTES: usize = 16 * 1024;

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HistoryEntry {
    pub id: String,
    pub timestamp_secs: i64,
    pub source_text: String,
    pub translation_text: String,
    pub target_lang: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default)]
    pub followup_turns: Vec<(String, String)>,
    #[serde(default = "default_true")]
    pub translation_complete: bool,
}

impl HistoryEntry {
    pub fn clamp_for_storage(mut self) -> Self {
        self.source_text = truncate_utf8_bytes(&self.source_text, MAX_ENTRY_TEXT_BYTES);
        self.translation_text = truncate_utf8_bytes(&self.translation_text, MAX_ENTRY_TEXT_BYTES);
        self.followup_turns = self
            .followup_turns
            .into_iter()
            .map(|(q, a)| {
                (
                    truncate_utf8_bytes(&q, MAX_ENTRY_TEXT_BYTES),
                    truncate_utf8_bytes(&a, MAX_ENTRY_TEXT_BYTES),
                )
            })
            .collect();
        self
    }

    pub fn should_dedup_against(&self, other: &Self) -> bool {
        if self.id == other.id {
            return true;
        }
        self.source_text == other.source_text && self.target_lang == other.target_lang
    }
}

fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = s[..end].to_string();
    out.push('…');
    out
}

pub fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub fn format_relative_time(ts_secs: i64, now_secs: i64) -> String {
    let diff = (now_secs - ts_secs).max(0);
    if diff < 60 {
        "just now".to_string()
    } else if diff < 3600 {
        format!("{}m ago", diff / 60)
    } else if diff < 86_400 {
        format!("{}h ago", diff / 3600)
    } else {
        format!("{}d ago", diff / 86_400)
    }
}

pub fn load_history(path: &Path, max_entries: usize) -> Vec<HistoryEntry> {
    load_history_result(path, max_entries).unwrap_or_default()
}

/// Reads JSONL history newest-first from `path`. Refuses symlinks and propagates I/O or size errors
/// so mutations never silently overwrite unread history.
pub fn load_history_result(path: &Path, max_entries: usize) -> Result<Vec<HistoryEntry>, String> {
    if max_entries == 0 {
        return Ok(Vec::new());
    }
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => {
            return Err(format!(
                "Failed to read history file '{}': {e}",
                path.display()
            ));
        }
    };
    let meta = file
        .metadata()
        .map_err(|e| format!("Failed to stat history '{}': {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!(
            "History path '{}' is not a regular file",
            path.display()
        ));
    }
    let mut buf = Vec::new();
    file.take((MAX_HISTORY_FILE_BYTES as u64) + 1)
        .read_to_end(&mut buf)
        .map_err(|e| format!("Failed to read history '{}': {e}", path.display()))?;
    if buf.len() > MAX_HISTORY_FILE_BYTES {
        return Err(format!(
            "History file '{}' exceeds {} MiB limit",
            path.display(),
            MAX_HISTORY_FILE_BYTES / (1024 * 1024)
        ));
    }
    let raw = String::from_utf8(buf).map_err(|e| {
        format!(
            "History file '{}' contains invalid UTF-8: {e}",
            path.display()
        )
    })?;
    let mut entries: Vec<HistoryEntry> = raw
        .lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|line| serde_json::from_str::<HistoryEntry>(line).ok())
        .collect();
    entries.sort_by_key(|a| std::cmp::Reverse(a.timestamp_secs));
    entries.truncate(max_entries);
    Ok(entries)
}

/// Replaces all entries with the same ID or source and target language, newest write first.
pub fn apply_history_upsert(entries: &mut Vec<HistoryEntry>, entry: HistoryEntry) {
    entries.retain(|existing| !existing.should_dedup_against(&entry));
    entries.insert(0, entry);
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HistoryMutation {
    Upsert(HistoryEntry),
    Delete(String),
    Clear,
}

/// Applies mutations in order under one lock and atomically persists the final snapshot.
/// The entry count limit applies after each upsert and the byte limit applies at write time.
pub fn apply_history_mutations(
    path: &Path,
    ops: &[HistoryMutation],
    max_entries: usize,
) -> Result<Vec<HistoryEntry>, String> {
    let _lock = acquire_history_lock(path)?;
    let mut entries = load_history_result(path, max_entries)?;
    for op in ops {
        match op {
            HistoryMutation::Upsert(entry) if max_entries > 0 => {
                apply_history_upsert(&mut entries, entry.clone().clamp_for_storage());
                entries.truncate(max_entries);
            }
            HistoryMutation::Upsert(_) => {}
            HistoryMutation::Delete(id) => entries.retain(|entry| entry.id != *id),
            HistoryMutation::Clear => entries.clear(),
        }
    }
    if !ops.is_empty() {
        write_history_atomic(path, &mut entries)?;
    }
    Ok(entries)
}

/// Atomically locks and merges `entry` onto disk while enforcing `max_entries` and the 4 MiB cap.
pub fn upsert_history_on_disk(
    path: &Path,
    entry: HistoryEntry,
    max_entries: usize,
) -> Result<Vec<HistoryEntry>, String> {
    if max_entries == 0 {
        return Ok(Vec::new());
    }
    let _lock = acquire_history_lock(path)?;
    let entry = entry.clamp_for_storage();
    let mut entries = load_history_result(path, max_entries)?;

    apply_history_upsert(&mut entries, entry);
    entries.truncate(max_entries);
    write_history_atomic(path, &mut entries)?;
    Ok(entries)
}

pub fn delete_history_on_disk(
    path: &Path,
    id: &str,
    max_entries: usize,
) -> Result<Vec<HistoryEntry>, String> {
    let _lock = acquire_history_lock(path)?;
    let mut entries = load_history_result(path, max_entries)?;
    entries.retain(|e| e.id != id);
    write_history_atomic(path, &mut entries)?;
    Ok(entries)
}

pub fn clear_history_on_disk(path: &Path) -> Result<(), String> {
    let _lock = acquire_history_lock(path)?;
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("Failed to clear history '{}': {e}", path.display())),
    }
}

struct HistoryLockGuard {
    file: File,
}

impl Drop for HistoryLockGuard {
    fn drop(&mut self) {
        unsafe {
            libc::flock(self.file.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

fn lock_path_for(path: &Path) -> PathBuf {
    let file_name = path
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "history.jsonl".to_string());
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    parent.join(format!(".{file_name}.lock"))
}

fn acquire_history_lock(path: &Path) -> Result<HistoryLockGuard, String> {
    ensure_private_parent(path)?;
    let lock_path = lock_path_for(path);
    if let Ok(meta) = std::fs::symlink_metadata(&lock_path)
        && meta.file_type().is_symlink()
    {
        return Err(format!(
            "Refusing symlink history lock file '{}'",
            lock_path.display()
        ));
    }
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .custom_flags(libc::O_NOFOLLOW)
        .mode(0o600)
        .open(&lock_path)
        .map_err(|e| format!("Failed to open history lock '{}': {e}", lock_path.display()))?;
    loop {
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) };
        if rc == 0 {
            break;
        }
        let err = std::io::Error::last_os_error();
        if err.kind() == ErrorKind::Interrupted {
            continue;
        }
        return Err(format!(
            "Failed to lock history '{}': {err}",
            path.display()
        ));
    }
    Ok(HistoryLockGuard { file })
}

fn ensure_private_parent(path: &Path) -> Result<(), String> {
    let Some(parent) = path.parent() else {
        return Err(format!(
            "History path '{}' has no parent dir",
            path.display()
        ));
    };
    if !parent.as_os_str().is_empty() && !parent.exists() {
        // Apply 0o700 only to directories newly created by konyac; never chmod existing parent dirs
        // such as a custom shared directory specified via KONYAC_HISTORY_PATH.
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)
            .map_err(|e| format!("Failed to create history dir '{}': {e}", parent.display()))?;
    }
    if let Ok(meta) = std::fs::symlink_metadata(parent)
        && meta.file_type().is_symlink()
    {
        return Err(format!(
            "History dir '{}' cannot be a symlink",
            parent.display()
        ));
    }
    Ok(())
}

fn truncate_chars_with_ellipsis(s: &mut String, max_bytes: usize) {
    if s.len() <= max_bytes {
        return;
    }
    if max_bytes <= 3 {
        let mut end = max_bytes.min(s.len());
        while end > 0 && !s.is_char_boundary(end) {
            end -= 1;
        }
        s.truncate(end);
        return;
    }
    let mut end = (max_bytes - 3).min(s.len());
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s.truncate(end);
    s.push_str("...");
}

fn fit_single_entry_within_limit(entry: &mut HistoryEntry) -> Result<String, String> {
    let mut line = serde_json::to_string(entry)
        .map_err(|e| format!("Failed to serialize history entry: {e}"))?;
    if line.len() + 1 > MAX_HISTORY_FILE_BYTES && !entry.followup_turns.is_empty() {
        let mut line_bytes = line.len() + 1;
        let mut turn_json = Vec::new();
        let mut drop_count = 0;
        for (idx, turn) in entry.followup_turns.iter().enumerate() {
            turn_json.clear();
            serde_json::to_writer(&mut turn_json, turn)
                .map_err(|e| format!("Failed to serialize history turn: {e}"))?;
            // Removing the first array element also removes its comma if another turn remains.
            line_bytes -= turn_json.len() + usize::from(idx + 1 < entry.followup_turns.len());
            drop_count += 1;
            if line_bytes <= MAX_HISTORY_FILE_BYTES {
                break;
            }
        }
        entry.followup_turns.drain(..drop_count);
        line = serde_json::to_string(entry)
            .map_err(|e| format!("Failed to serialize history entry: {e}"))?;
    }
    while line.len() + 1 > MAX_HISTORY_FILE_BYTES && !entry.translation_text.is_empty() {
        let excess = (line.len() + 1) - MAX_HISTORY_FILE_BYTES;
        let next_cap = entry.translation_text.len().saturating_sub(excess.max(64));
        truncate_chars_with_ellipsis(&mut entry.translation_text, next_cap);
        if next_cap == 0 {
            entry.translation_text.clear();
        }
        line = serde_json::to_string(entry)
            .map_err(|e| format!("Failed to serialize history entry: {e}"))?;
    }
    while line.len() + 1 > MAX_HISTORY_FILE_BYTES && !entry.source_text.is_empty() {
        let excess = (line.len() + 1) - MAX_HISTORY_FILE_BYTES;
        let next_cap = entry.source_text.len().saturating_sub(excess.max(64));
        truncate_chars_with_ellipsis(&mut entry.source_text, next_cap);
        if next_cap == 0 {
            entry.source_text.clear();
        }
        line = serde_json::to_string(entry)
            .map_err(|e| format!("Failed to serialize history entry: {e}"))?;
    }
    if line.len() + 1 > MAX_HISTORY_FILE_BYTES {
        return Err("History entry exceeds maximum 4 MiB file limit".into());
    }
    Ok(line)
}

fn write_history_atomic(path: &Path, entries: &mut Vec<HistoryEntry>) -> Result<(), String> {
    ensure_private_parent(path)?;
    if let Ok(meta) = std::fs::symlink_metadata(path)
        && meta.file_type().is_symlink()
    {
        return Err(format!(
            "Refusing symlink history file '{}'",
            path.display()
        ));
    }
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let tmp_name = format!(".history.tmp.{}", Uuid::now_v7());
    let tmp_path = parent.join(tmp_name);

    // Enforce MAX_HISTORY_FILE_BYTES strictly before writing (including the first entry) so
    // serialized output never exceeds the reader cap.
    let mut payload = String::new();
    let mut kept = 0usize;
    if let Some(first) = entries.first_mut() {
        let line = fit_single_entry_within_limit(first)?;
        payload.push_str(&line);
        payload.push('\n');
        kept = 1;
    }
    for item in entries.iter().skip(1) {
        let line = serde_json::to_string(item)
            .map_err(|e| format!("Failed to serialize history entry: {e}"))?;
        if payload.len() + line.len() + 1 > MAX_HISTORY_FILE_BYTES {
            break;
        }
        payload.push_str(&line);
        payload.push('\n');
        kept += 1;
    }
    entries.truncate(kept);

    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp_path)
        .map_err(|e| format!("Failed to open temp history file: {e}"))?;
    file.write_all(payload.as_bytes())
        .and_then(|_| file.sync_all())
        .map_err(|e| {
            let _ = std::fs::remove_file(&tmp_path);
            format!("Failed to write history file: {e}")
        })?;
    drop(file);

    std::fs::rename(&tmp_path, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp_path);
        format!("Failed to commit history file '{}': {e}", path.display())
    })?;
    let parent = if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    };
    File::open(parent)
        .and_then(|dir| dir.sync_all())
        .map_err(|e| {
            format!(
                "Failed to sync history directory '{}': {e}",
                parent.display()
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use tempfile::TempDir;

    fn entry(id: &str, ts: i64, src: &str, tr: &str) -> HistoryEntry {
        HistoryEntry {
            id: id.into(),
            timestamp_secs: ts,
            source_text: src.into(),
            translation_text: tr.into(),
            target_lang: "zh-CN".into(),
            model: Some("gemini-2.5-flash".into()),
            followup_turns: Vec::new(),
            translation_complete: true,
        }
    }

    #[test]
    fn canonical_upsert_removes_all_id_and_source_language_matches() {
        let mut other_language = entry("keep", 200, "same", "other language");
        other_language.target_lang = "ja".into();
        let newest = entry("shared-id", 300, "same", "new translation");
        let mut entries = vec![
            other_language.clone(),
            entry("shared-id", 150, "different", "old ID"),
            entry("old-id", 120, "same", "old translation"),
            entry("another-id", 100, "same", "another translation"),
        ];
        apply_history_upsert(&mut entries, newest.clone());
        assert_eq!(entries, [newest, other_language]);
    }

    #[test]
    fn batch_mutations_apply_in_order_and_persist_the_final_state() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("batch.jsonl");
        upsert_history_on_disk(&path, entry("old", 100, "old", "旧"), 3).unwrap();

        let first = entry("first", 200, "same", "一");
        let replacement = entry("replacement", 210, "same", "新");
        let last = entry("last", 210, "last", "末");
        let ops = [
            HistoryMutation::Upsert(entry("before-clear", 180, "discard", "丢")),
            HistoryMutation::Clear,
            HistoryMutation::Upsert(first),
            HistoryMutation::Upsert(replacement.clone()),
            HistoryMutation::Upsert(last.clone()),
            HistoryMutation::Delete("replacement".into()),
            HistoryMutation::Upsert(replacement.clone()),
        ];
        let persisted = apply_history_mutations(&path, &ops, 2).unwrap();
        assert_eq!(persisted, [replacement, last]);
        assert_eq!(load_history_result(&path, 2).unwrap(), persisted);
        assert!(
            apply_history_mutations(&path, &[HistoryMutation::Clear], 2)
                .unwrap()
                .is_empty()
        );
        assert!(load_history_result(&path, 2).unwrap().is_empty());
    }

    #[test]
    fn trims_oldest_turns_using_escaped_json_byte_sizes() {
        let mut oversized = entry("large", 100, "source", "translation");
        oversized.followup_turns = (0..200)
            .map(|i| (format!("Q{i} {}", "\"".repeat(8192)), "\x01".repeat(4096)))
            .collect();
        let original = oversized.followup_turns.clone();
        let line = fit_single_entry_within_limit(&mut oversized).unwrap();
        assert!(line.len() < MAX_HISTORY_FILE_BYTES);
        let dropped = original.len() - oversized.followup_turns.len();
        assert!(dropped > 1 && dropped < original.len());
        assert_eq!(oversized.followup_turns, original[dropped..]);
        assert_eq!(
            serde_json::from_str::<HistoryEntry>(&line).unwrap(),
            oversized
        );
        oversized
            .followup_turns
            .insert(0, original[dropped - 1].clone());
        assert!(serde_json::to_string(&oversized).unwrap().len() >= MAX_HISTORY_FILE_BYTES);
    }

    #[test]
    fn history_upsert_dedups_retranslation_truncates_deletes_and_skips_corrupt_lines() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("history.jsonl");

        let e1 = entry("id-1", 100, "hello", "你好");
        let e2 = entry("id-2", 200, "world", "世界");
        let e3 = entry("id-3", 250, "world", "全球");
        let e4 = entry("id-4", 300, "rust", "生锈");
        upsert_history_on_disk(&path, e1, 2).unwrap();
        upsert_history_on_disk(&path, e2, 2).unwrap();
        let after_dedup = upsert_history_on_disk(&path, e3, 2).unwrap();
        assert_eq!(after_dedup.len(), 2);
        assert_eq!(after_dedup[0].id, "id-3");
        assert_eq!(after_dedup[0].translation_text, "全球");

        let mut f = OpenOptions::new().append(true).open(&path).unwrap();
        writeln!(f, "{{not-valid-json").unwrap();
        drop(f);

        let after_cap = upsert_history_on_disk(&path, e4, 2).unwrap();
        assert_eq!(after_cap.len(), 2);
        assert_eq!(after_cap[0].id, "id-4");
        assert_eq!(after_cap[1].id, "id-3");

        let after_del = delete_history_on_disk(&path, "id-3", 2).unwrap();
        assert_eq!(after_del.len(), 1);
        assert_eq!(after_del[0].id, "id-4");

        clear_history_on_disk(&path).unwrap();
        assert!(load_history(&path, 10).is_empty());
    }

    #[test]
    fn loads_legacy_image_fields_and_preserves_existing_dir_mode() {
        let dir = TempDir::new().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o750)).unwrap();
        let path = dir.path().join("history.jsonl");

        std::fs::write(
            &path,
            "{\"id\":\"legacy-1\",\"timestamp_secs\":100,\"source_text\":\"hello\",\"translation_text\":\"你好\",\"target_lang\":\"zh-CN\",\"image_count\":1,\"image_signature\":\"aaa\"}\n",
        )
        .unwrap();

        let loaded = load_history_result(&path, 10).unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].source_text, "hello");

        upsert_history_on_disk(&path, entry("text-2", 200, "world", "世界"), 10).unwrap();
        let loaded = load_history_result(&path, 10).unwrap();
        assert_eq!(loaded.len(), 2);

        // Existing parent dir permissions (0o750) must NOT be mutated to 0o700
        let mode = std::fs::metadata(dir.path()).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o750);
    }

    #[test]
    fn enforces_max_history_file_bytes_and_handles_concurrent_writers() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("history.jsonl");

        // 150 entries with two 16 KiB fields would exceed 4 MiB (~4.8 MiB) without byte-budget trimming.
        let big_src = "a".repeat(16 * 1024);
        let big_tr = "b".repeat(16 * 1024);
        let mut big_entries = Vec::new();
        for i in 0..150 {
            big_entries.push(entry(&format!("id-{i:03}"), i as i64, &big_src, &big_tr));
        }
        write_history_atomic(&path, &mut big_entries).unwrap();
        let file_len = std::fs::metadata(&path).unwrap().len() as usize;
        assert!(file_len <= MAX_HISTORY_FILE_BYTES);
        assert!(big_entries.len() < 150);
        let loaded = load_history_result(&path, 200).unwrap();
        assert_eq!(loaded.len(), big_entries.len());

        // Concurrent threads upserting + clearing must never corrupt JSONL or drop lock safety.
        let path2 = dir.path().join("concurrent.jsonl");
        std::thread::scope(|s| {
            for t in 0..4 {
                let p = path2.clone();
                s.spawn(move || {
                    for i in 0..10 {
                        let e = entry(
                            &format!("t{t}-{i}"),
                            (t * 100 + i) as i64,
                            &format!("src-{t}-{i}"),
                            &format!("tr-{t}-{i}"),
                        );
                        upsert_history_on_disk(&p, e, 100).unwrap();
                    }
                });
            }
        });
        let all = load_history_result(&path2, 100).unwrap();
        assert_eq!(all.len(), 40);
    }

    #[test]
    fn trims_single_oversized_entry_below_max_history_file_bytes() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("oversized.jsonl");

        let mut giant = entry("giant-1", 500, "huge source", "huge translation");
        for i in 0..128 {
            giant.followup_turns.push((
                format!("Q{i}-{}", "q".repeat(16 * 1024)),
                format!("A{i}-{}", "a".repeat(16 * 1024)),
            ));
        }

        let res = upsert_history_on_disk(&path, giant, 50).unwrap();
        assert_eq!(res.len(), 1);
        let file_len = std::fs::metadata(&path).unwrap().len() as usize;
        assert!(
            file_len <= MAX_HISTORY_FILE_BYTES,
            "file_len={file_len} exceeded {MAX_HISTORY_FILE_BYTES}"
        );
        // Should retain newest follow-up turns within budget and stay readable!
        let loaded = load_history_result(&path, 50).unwrap();
        assert_eq!(loaded.len(), 1);
        assert!(loaded[0].followup_turns.len() < 128);
        assert!(
            loaded[0]
                .followup_turns
                .last()
                .unwrap()
                .0
                .starts_with("Q127-")
        );
    }

    #[test]
    fn relative_time_formats_sensibly() {
        assert_eq!(format_relative_time(1000, 1020), "just now");
        assert_eq!(format_relative_time(1000, 1300), "5m ago");
        assert_eq!(format_relative_time(1000, 8200), "2h ago");
        assert_eq!(format_relative_time(1000, 200_000), "2d ago");
    }
}
