# konyac

**English** | [简体中文](README.zh-CN.md)

[![CI](https://github.com/lhxn/konyac/actions/workflows/ci.yml/badge.svg)](https://github.com/lhxn/konyac/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/lhxn/konyac)](https://github.com/lhxn/konyac/releases/latest)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)
![Platform](https://img.shields.io/badge/platform-Linux%20%7C%20macOS-lightgrey)

A fast, pure UTF-8 Rust suite for AI translation, unified terminal workflow, and 100% offline personal vocabulary management & spaced repetition (`FSRS-5`) across Linux and macOS.

## Architecture Overview (Dual Daemons + Unified TUI)

```text
  konyac (CLI / Gateway Daemon)          konyac-vocabd (100% Offline Daemon)
  ├─ HTTP/SSE (/health, /translate)      ├─ HTTP-over-UDS (api_version = 1)
  ├─ OpenAI / Chat / Anthropic / Gemini  ├─ SQLite WAL + FTS5 + FSRS-5
  └─ In-memory [cache] & SIGHUP reload   └─ Zero network / zero LLM calls
              ▲                                      ▲
              │ Unix Socket / TCP (SSE)              │ Unix Socket (0600, SO_PEERCRED)
              └──────────────────┬───────────────────┘
                                 │
                        konyac-tui (Unified TUI)
                        ├─ Translate (streaming + Follow-up)
                        ├─ Vocab Workbench + Card/Tip Preview
                        └─ Offline Wordbook + FSRS-5 Review
                                 │
                        konyac-vocab (Headless CLI: export / status)
```

- **`konyac`**: Stateless, pure UTF-8 AI translation & structured-output daemon and CLI supporting OpenAI Responses (`openai`), OpenAI Chat Completions (`openai-chat`), Anthropic Messages (`anthropic`), and Google Gemini Interactions (`gemini`).
- **`konyac-tui`**: Cross-platform pure UTF-8 terminal UI combining live streaming translation, dual-origin AI follow-up, Vocab Workbench extraction, Card/Tip previews (with inline Tip editing), offline Wordbook management, and FSRS-5 flashcard review.
- **`konyac-vocabd`**: 100% offline, zero-LLM vocabulary daemon over Unix Domain Socket backed by SQLite WAL + FTS5 (`vocab.db`).
- **`konyac-vocab`**: Headless CLI for scripting exports (`Anki TSV` / `JSON`) and database status checks against `konyac-vocabd`.

## Key Features

### Translation Gateway (`konyac`)
- **4 Native LLM Protocols**: `openai`, `openai-chat`, `anthropic`, and `gemini`, with unified `thinking`, `max_tokens`, `prompt_cache`, `json_schema`, and custom `headers` (`${ENV_VAR}` expansion).
- **Dual-Stack & Resilience**: Listens on Unix socket, TCP, or both (clients try Unix socket first and fall back cleanly to TCP); automatic backoff retries for transient failures (`429`/`502`/`503`/`504`/`529` and pre-first-byte drops), `[limits].max_concurrent` admission control, optional LRU+TTL `[cache]` (with `no_cache` retry support and valid-JSON schema gating), `SIGHUP` hot reload, and systemd `Type=notify`.

### Unified Terminal UI (`konyac-tui`)
- **3 Primary Tabs**: Switch cleanly between **Translate**, **Wordbook**, and **Review** with `Tab` / `Shift+Tab` in Normal mode. Standalone `--vocab` and `--review` modes run completely offline even when `konyac` is down.
- **Dual-Origin Follow-up**: Press `f` from Translate, a Wordbook entry, or a revealed Review card to ask contextual follow-up questions without overwriting your translation follow-up history (`Esc` returns to the exact origin view).
- **Vocab Workbench & Previews**: Press `v` (or enable `auto_extract`) to extract candidate terms filtered by CEFR level (`A1`–`C2`). Preview generated cards (`CardPreview`) or distilled notes (`TipPreview`), including fallback full-card creation so no tip-only orphan entry is created.
- **Inline Tip Editing**: Inside `TipPreview`, press `e` to adjust `Kind`, `Title`, and multi-line Markdown `Content` (`Tab` switches fields, `←`/`→`/`Space` cycles `Kind`, `Enter` inserts newlines, `Ctrl+S` or `Alt+Enter` applies, `Esc` cancels edit without closing the preview).
- **Wordbook & FSRS-5 Review**: Live prefix/FTS5 search (`/`), status & kind filters, entry metadata & Tip management (`e`/`t`/`T`/`{`/`}`/`x`), safe entry (`d`) and non-last sense (`D`) deletion, and fixed-frame FSRS-5 review (`Space` reveal, `1`–`4` Again/Hard/Good/Easy with idempotency keys).
- **Terminal-Native I/O**: `/dev/tty` isolation (supports piped `stdin` and redirected `stdout`), `dark` / `light` / `ansi` theme presets + Nerd/Unicode/ASCII icons, optional SGR mouse support (`mouse = true`), and pure UTF-8 clipboard integration via **OSC 52** (with GNU Screen DCS chunking), optional `copy_cmd`, or `--output-file`.

### Offline Storage & CLI (`konyac-vocabd`, `konyac-vocab`)
- **Local Security**: Unix socket only (`$XDG_RUNTIME_DIR/konyac-vocabd/vocabd.sock` or `/tmp/konyac-vocabd-<uid>/vocabd.sock`), `0700`/`0600` permissions, `SO_PEERCRED` same-UID verification, and persistent storage checks for `vocab.db`.
- **Safe Export**: Atomic Anki TSV (stable UUIDv7 `entry.id` first column, multi-sense formatted cards) and full JSON backup exports (`konyac-vocab export`), refusing symlink or database/WAL overwrites.

## Installation

### Homebrew (macOS / Linux)

```bash
brew install lhxn/tap/konyac
brew services start konyac
```

### Arch Linux (AUR)

```bash
git clone https://github.com/lhxn/konyac.git
cd konyac/packaging/aur && makepkg -si
systemctl --user enable --now konyac konyac-vocabd
```

### Prebuilt Binaries

Download prebuilt archives (`konyac`, `konyac-tui`, `konyac-vocabd`, `konyac-vocab`) from [Releases](https://github.com/lhxn/konyac/releases/latest).

### Build from Source (Cargo Workspace)

```bash
cargo install --path crates/konyac --root "$HOME/.local"
cargo install --path crates/konyac-tui --root "$HOME/.local"
cargo install --path crates/konyac-vocabd --root "$HOME/.local"
cargo install --path crates/konyac-vocab --root "$HOME/.local"
```

## Quick Start

### 1. Configure & Start Daemons

```bash
mkdir -p ~/.config/konyac
cp config.example.toml ~/.config/konyac/config.toml

# Start translation gateway (or via systemd/brew services)
konyac serve

# Start offline vocabulary daemon (in another terminal or systemd user unit)
konyac-vocabd
```

### 2. CLI & Unified TUI Usage

```bash
# Quick CLI translation
konyac ephemeral
konyac -t ja "Hello world"
git log -1 --pretty=%B | konyac
konyac -- health                        # translate a word matching a subcommand
konyac health                           # inspect daemon status & models

# Unified TUI modes
konyac-tui "Concurrency is not parallelism."
konyac-tui --popup "Hello world"
konyac-tui --vocab                      # offline Wordbook view
konyac-tui --review                     # offline FSRS-5 Review view

# Headless vocabulary operations
konyac-vocab status --json
konyac-vocab export --format anki_tsv --output vocab.tsv
konyac-vocab export --format json --output vocab.json
```

### 3. External Clipboard & OCR Pipelines

```bash
# Wayland primary selection -> popup TUI (copies via OSC 52; optional copy_cmd / --output-file)
wl-paste --primary | konyac-tui --popup

# Wayland OCR screenshot -> konyac-tui
grim -g "$(slurp)" - | tesseract stdin stdout -l eng+chi_sim | konyac-tui --popup

# macOS clipboard -> popup TUI -> sync back via pbcopy on copy-and-quit (`Y`)
tmp=$(mktemp)
pbpaste | konyac-tui --popup --output-file "$tmp"
[ -s "$tmp" ] && pbcopy < "$tmp"
rm -f "$tmp"
```

### 4. Persistent selection popup

Run the first command in a terminal and the second from a shortcut. The socket must live in a private directory owned by your user (mode `0700`). Each accepted request opens a session, including repeated selections. With multiple sessions, a tab bar shows short source titles and labels unsent text as `Draft`. Click a tab or scroll over it to switch. **Ctrl+Tab** and **Ctrl+Shift+Tab** cycle forward and backward. **Ctrl+1–9** jumps to a numbered session. In Translate and Follow-up Normal mode, **h/l** move left/right and **1–9** jump directly. Existing custom bindings take priority. The Ghostty popup forwards these Ctrl shortcuts locally. Other terminals must pass them through to the TUI. In Normal mode, **q** closes the current session and the last one exits. At 12 sessions, close one before sending more. Drafts live in memory until closed.

For Hyprland with Ghostty, install [the launcher](packaging/omarchy/konyac-popup) as `~/.local/bin/konyac-popup`. Bind `konyac-popup` to toggle the window and `konyac-popup --selection` to translate the Wayland primary selection. Only the second command sends selected text and the active window label to your configured translation service.

```bash
konyac-tui --popup --listen "$XDG_RUNTIME_DIR/konyac-popup.sock"
# From another terminal or shortcut
wl-paste --primary --no-newline --type text | konyac-tui --send-selection "$XDG_RUNTIME_DIR/konyac-popup.sock"
```

## Configuration

### `konyac` (`~/.config/konyac/config.toml`)

See [`config.example.toml`](config.example.toml) for all options (`[server]`, `[limits]`, `[cache]`, `[[service]]`, `[prompt]`).

```toml
[[service]]
name = "deepseek"
protocol = "openai-chat"
base_url = "https://api.deepseek.com"
api_key = "${DEEPSEEK_API_KEY}"
models = ["deepseek-flash"]

[prompt]
target_lang = "zh-CN"
```

- Setting `KONYAC_TCP_TOKEN` enforces `Authorization: Bearer <token>` on all TCP requests (required when binding non-loopback addresses).

### `konyac-tui` (`~/.config/konyac/tui.toml`, optional)

Common options in `tui.toml`: `secondary_lang`, `cefr_level` (`A1`–`C2`), `theme` (`"dark"` | `"light"` | `"ansi"`), `accent_color`, `icons` (`"nerd"` | `"unicode"` | `"ascii"`), `mouse` (`true` | `false`), `auto_extract`, `history_max_entries` (`0` disables history writes while preserving existing disk entries), `copy_cmd`, `vocabd_socket`, and custom `[keybindings.*]`.

## Workspace Layout & Documentation

| Path | Description |
| :--- | :--- |
| [`crates/konyac`](crates/konyac) | Translation HTTP/SSE daemon & CLI |
| [`crates/konyac-tui`](crates/konyac-tui) | Unified pure UTF-8 TUI (Translate, Follow-up, Workbench, Wordbook, Review) |
| [`crates/vocab-core`](crates/vocab-core) | Pure vocabulary domain models, normalization, FSRS-5, immutable `v1` schemas, exporters |
| [`crates/konyac-vocabd`](crates/konyac-vocabd) | Offline SQLite WAL + FTS5 HTTP-over-UDS daemon |
| [`crates/konyac-vocab`](crates/konyac-vocab) | Headless CLI (`export`, `status`) |
| [`docs/API_SPEC.md`](docs/API_SPEC.md) | `konyac` HTTP/SSE API, discovery, auth & cache contract |
| [`docs/DESIGN.md`](docs/DESIGN.md) | `konyac-tui` UI architecture, keymaps, `Esc` ladder & `/dev/tty` design |
| [`docs/VOCABD_SPEC.md`](docs/VOCABD_SPEC.md) | `konyac-vocabd` UDS API, SQLite schema, FSRS-5 & immutable `v1` schemas |
| [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) | `konyac` gateway internals, drivers & `SIGHUP` reload |
| [`docs/VOCAB_ARCHITECTURE.md`](docs/VOCAB_ARCHITECTURE.md) | `vocab-core` / `konyac-vocabd` / `konyac-vocab` internals |
| [`packaging/`](packaging) | Systemd user units and AUR `PKGBUILD` |

## License

[MIT](LICENSE)
