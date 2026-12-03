# `konyac-vocab` Workspace Architecture & Invariants

Internal architecture, SQLite concurrency model, headless CLI, and test invariants for `crates/vocab-core`, `crates/konyac-vocabd`, and `crates/konyac-vocab` (part of the unified Konyac monorepo).

---

## 1. Crate Boundaries (`Cargo.toml`)

Workspace resolver `3`, Rust edition `2024`, version `0.1.0`:

| Crate | Role | Key Modules |
| :--- | :--- | :--- |
| **`crates/vocab-core`** | Pure domain, normalization, FSRS-5, immutable `v1` schemas, export, socket path resolution (zero network, zero SQLite) | `error.rs`, `model.rs`, `normalize.rs`, `socket.rs` (`#[cfg(unix)]`), `fsrs.rs`, `schemas.rs`, `export.rs` |
| **`crates/konyac-vocabd`** | Offline HTTP-over-UDS daemon backed by SQLite WAL + FTS5 | `main.rs`, `unix.rs`, `server.rs`, `db/mod.rs`, `db/migrations.rs`, `db/repo.rs` |
| **`crates/konyac-vocab`** | Headless CLI (`export`, `status`/`stats`) over UDS (interactive Wordbook/Review TUI lives in `konyac-tui`) | `lib.rs`, `main.rs`, `client.rs` |

---

## 2. `konyac-vocabd` Internals (`crates/konyac-vocabd/src/`)

### 2.1 Startup, Locks & Shutdown (`main.rs`, `unix.rs`)
1. `DataDirLock::acquire_and_prepare(&db_path)`: validates persistent path (rejects `$XDG_RUNTIME_DIR`, `/tmp`, `/dev/shm`, `/private/tmp`, and symlink escapes), ensures `0700` dir, locks `<db>.lock` (`O_NOFOLLOW | O_NONBLOCK`, `0600`), validates regular non-hard-linked DB (`nlink <= 1`, `0600`) and `-wal`/`-shm` sidecar modes.
2. `DbPool::open`: opens 1 dedicated writer + 4 `query_only` readers, runs migrations (`CURRENT_SCHEMA_VERSION = 4`).
3. `SocketGuard::bind`: ensures `< 104`-byte path, locks `<sock>.lock`, probes/cleans stale socket (`dev`/`ino` check on `ConnectionRefused`), binds raw `FD_CLOEXEC` UDS → `chmod 0600` → `listen(128)`.
4. `axum::serve` with graceful `SIGINT`/`SIGTERM` shutdown → `db.shutdown_drain()` (`PRAGMA wal_checkpoint(PASSIVE)`) → drops `SocketGuard` → drops `DataDirLock`.

### 2.2 SQLite Concurrency, Validation & Schema v4 (`db/mod.rs`, `db/migrations.rs`, `db/repo.rs`)
- **Single writer thread** (`vocabd-sqlite-writer`): bounded `SyncSender` (`WRITER_QUEUE_CAP = 64`), `WriteLifecycle` (`Queued | Started | Expired`), per-op `InterruptHandle` cancellation on timeout (`WRITE_TIMEOUT = 4s`).
- **4-connection reader pool**: `Semaphore(4)` + `ReaderSlotGuard` (`query_only = ON`), per-reader `InterruptHandle` (`READ_TIMEOUT = 2s`, `MATCH_TIMEOUT = 350ms`, `EXPORT_TIMEOUT = 10s`).
- **Migrations**: monotonic `CURRENT_SCHEMA_VERSION = 4` (fails fast if DB schema > 4; v4 re-normalizes word-internal hyphens `-`/`‐`/`‑` in `entries.normalized_lemma`, deduplicates `forms_json`, and rebuilds `entry_aliases`) inside `TransactionBehavior::Immediate`, verifies `ENABLE_FTS5`.
- **At-least-one-sense invariant**: `save_entry` rejects new entries without `sense` or non-empty `extra_senses` (`400 invalid_request`), and `patch_entry` rolls back and rejects deleting the last remaining sense of an entry (`400 invalid_request`). Legacy `unscheduled` rows remain readable/deletable for backward compatibility.
- **Imperative FTS5 & Alias Sync (No Triggers)**:
  - There are **no SQLite triggers** maintaining `entries_fts` or `entry_aliases`.
  - Every write path mutating `entries`, `senses`, `tips`, or `forms` must explicitly call `rebuild_aliases` and/or `rebuild_fts` (or delete from `entries_fts WHERE rowid = ?1`) in the same `IMMEDIATE` transaction. `entries.fts_rowid` is allocated via `COALESCE(MAX(fts_rowid), 0) + 1`.
- **Idempotency Ordering**: `check_or_replay` executes inside the write transaction **before** revision/state checks, ensuring network-lost retries replay their original `200` response even after later edits or daemon restarts.

---

## 3. `konyac-vocab` Headless CLI (`crates/konyac-vocab/src/`)

- **UDS Client (`client.rs`)**: `hyper` HTTP/1.1 over `UnixStream` with single idle connection reuse (reconnect+retry on `GET` only), symlink rejection, and `SO_PEERCRED` UID verification (`peer_cred().uid() == geteuid()`). Enforces `MAX_EXPORT_BYTES = 64 MiB`.
- **CLI Commands (`main.rs`)**: Requires a subcommand (`export` or `status`/`stats`); no ratatui/crossterm/TTY dependencies. `export` enforces target safety guards (blocks DB/WAL/shm/lock suffixes, symlinks, SQLite/WAL magic headers, and `-wal`/`-shm`/`.lock` sidecars) and writes atomically via `0600` temp files.

---

## 4. Key Invariants & Test Pitfalls

1. **`docs/VOCABD_SPEC.md` is a compile-time test fixture**: `crates/vocab-core/src/schemas.rs` runs `include_str!("../../../docs/VOCABD_SPEC.md")` and parses the `extract_vocab_v1` JSON block. Never edit that JSON block without updating `vocab-core` and `konyac-tui` in lockstep.
2. **Socket path `< 104` bytes**: Integration tests in `crates/konyac-vocabd/tests/adversarial.rs` use `tempdir_in("/tmp")` to stay below `sun_path` limits.
3. **Unix-only assumptions**: `vocab-core::socket`, `konyac-vocabd/src/unix.rs`, and `konyac-vocab/src/main.rs` (`O_NOFOLLOW`) require Unix/POSIX APIs.
4. **Known edge quirks to keep in mind**:
   - `server.rs` ignores empty `source_lang=` on `GET /v1/entries` while validating empty `target_lang=` (and empty `source_lang=`/`target_lang=` on `GET /v1/reviews/due`) with `400`.
   - `konyac-vocab` CLI uses clap `env = "KONYAC_VOCABD_SOCKET"`, so passing an empty string env var differs from `vocab_core::socket::resolve_socket_path`.
