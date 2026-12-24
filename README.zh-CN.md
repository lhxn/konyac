# konyac

[English](README.md) | **简体中文**

[![CI](https://github.com/lhxn/konyac/actions/workflows/ci.yml/badge.svg)](https://github.com/lhxn/konyac/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/lhxn/konyac)](https://github.com/lhxn/konyac/releases/latest)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)
![Platform](https://img.shields.io/badge/platform-Linux%20%7C%20macOS-lightgrey)

一套基于 Rust 的轻量级纯 UTF-8 工具套件（支持 Linux / macOS），集成 AI 文本翻译网关、统一终端交互界面（TUI），以及 **100% 离线**个人词库与 `FSRS-5` 间隔重复复习系统。

## 整体架构（双守护进程 + 单统一 TUI）

```text
  konyac (CLI / 翻译网关守护进程)        konyac-vocabd (100% 离线词库守护进程)
  ├─ HTTP/SSE (/health, /translate)      ├─ HTTP-over-UDS (api_version = 1)
  ├─ OpenAI / Chat / Anthropic / Gemini  ├─ SQLite WAL + FTS5 + FSRS-5
  └─ 内存 [cache] 与 SIGHUP 热重载        └─ 零网络请求 / 零 LLM 依赖
              ▲                                      ▲
              │ Unix Socket / TCP (SSE)              │ Unix Socket (0600, SO_PEERCRED)
              └──────────────────┬───────────────────┘
                                 │
                        konyac-tui (统一 TUI 前端)
                        ├─ Translate（流式翻译 + 追问）
                        ├─ Vocab Workbench + Card/Tip 预览
                        └─ 离线 Wordbook + FSRS-5 Review
                                 │
                        konyac-vocab (无头 CLI：export / status)
```

- **`konyac`**：无状态、纯 UTF-8 AI 翻译与结构化输出网关守护进程及 CLI，原生支持 OpenAI Responses (`openai`)、OpenAI Chat Completions (`openai-chat`)、Anthropic Messages (`anthropic`) 与 Google Gemini Interactions (`gemini`)。
- **`konyac-tui`**：跨平台纯 UTF-8 统一终端界面，整合实时流式翻译、双来源 AI 追问、Vocab Workbench 生词抽取、卡片与笔记预览（含 Tip 内联编辑）、离线单词本（Wordbook）和 FSRS-5 复习（Review）。
- **`konyac-vocabd`**：100% 纯本地、零 LLM 依赖的词库守护进程，通过 Unix Domain Socket 读写 SQLite WAL + FTS5 数据库（`vocab.db`）。
- **`konyac-vocab`**：轻量无头命令行工具，用于面向脚本的词库导出（`Anki TSV` / `JSON`）与状态查询。

## 核心特性

### 翻译网关（`konyac`）
- **原生多协议支持**：适配 `openai`、`openai-chat`、`anthropic`、`gemini`，统一支持 `thinking`、`max_tokens`、`prompt_cache`、`json_schema` 以及自定义 `headers`（支持 `${ENV_VAR}` 环境变量展开）。
- **双栈监听与高可用**：支持 Unix Socket、TCP 或同时监听（客户端优先连接 Unix Socket 并自动回退 TCP）；支持 `429`/`502`/`503`/`504`/`529` 与首字节前断连自动退避重试、并发准入控制（`[limits].max_concurrent`）、可选 LRU+TTL 内存缓存（`[cache]`，支持 `no_cache` 显式绕过缓存与 JSON Schema 校验保护）、`SIGHUP` 热重载及 systemd `Type=notify`。

### 统一终端界面（`konyac-tui`）
- **三视图无缝切换**：Normal 模式下按 `Tab` / `Shift+Tab` 在 **Translate**、**Wordbook**、**Review** 之间同级循环；`--vocab` 与 `--review` 模式在 `konyac` 离线时仍可完整使用。
- **双来源独立追问**：可在译文界面、Wordbook 词条详情或已翻面的 Review 卡片按 `f` 进入上下文追问，翻译追问与词条追问会话相互隔离（按 `Esc` 精确退回来源视图）。
- **Vocab Workbench 与入库预览**：按 `v`（或配置 `auto_extract`）按 CEFR 等级（`A1`–`C2`）抽取生词与搭配；支持 `CardPreview` 卡片预览与 `TipPreview` 笔记提纯，遇到未收录词条时先兜底生成完整卡片再原子入库，杜绝空义项词条。
- **`TipPreview` 原地内联编辑**：在 `TipPreview` 就绪状态下按 `e` 可直接微调 `Kind`、`Title` 与多行 Markdown `Content`（`Tab` 切字段、`←`/`→`/`Space` 切类型、`Enter` 正文换行、`Ctrl+S` 或 `Alt+Enter` 应用、`Esc` 放弃本次修改并返回预览）。
- **单词本与 FSRS-5 复习**：支持 `/` 实时检索、状态/词类过滤、元数据与 Tip 增删改（`e`/`t`/`T`/`{`/`}`/`x`）、整词（`d`）与多义项单删（`D`），以及固定边框 FSRS-5 复习卡片（`Space` 翻面、`1`–`4` 评分，内置幂等重放）。
- **纯粹终端集成**：独占 `/dev/tty` I/O（完整支持 `stdin` 管道输入与 `stdout` 重定向）；提供 `dark` / `light` / `ansi` 三套主题与 Nerd/Unicode/ASCII 图标、可选 SGR 鼠标交互（`mouse = true`），以及基于 **OSC 52**（含 GNU Screen DCS 分块）、可选 `copy_cmd` 与 `--output-file` 的纯 UTF-8 剪贴板支持。

### 离线词库与无头 CLI（`konyac-vocabd`, `konyac-vocab`）
- **本地传输安全**：仅开放 Unix Socket（`$XDG_RUNTIME_DIR/konyac-vocabd/vocabd.sock` 或 `/tmp/konyac-vocabd-<uid>/vocabd.sock`），严格 `0700`/`0600` 权限与同 UID `SO_PEERCRED` 校验，`vocab.db` 拒绝存放在临时内存文件系统。
- **原子导出**：支持导出 Anki TSV（首列固定为 UUIDv7 `entry.id`，兼容多义项与笔记合并排版）及全量 JSON 备份（`konyac-vocab export`），拒绝覆盖符号链接或 SQLite/WAL 相关文件。

## 安装

### Homebrew（macOS / Linux）

```bash
brew install lhxn/tap/konyac
brew services start konyac
```

### Arch Linux（AUR）

```bash
git clone https://github.com/lhxn/konyac.git
cd konyac/packaging/aur && makepkg -si
systemctl --user enable --now konyac konyac-vocabd
```

### 预编译二进制

可在 [Releases](https://github.com/lhxn/konyac/releases/latest) 下载对应平台的压缩包（含 `konyac`、`konyac-tui`、`konyac-vocabd`、`konyac-vocab`）。

### Cargo 源码构建安装

```bash
cargo install --path crates/konyac --root "$HOME/.local"
cargo install --path crates/konyac-tui --root "$HOME/.local"
cargo install --path crates/konyac-vocabd --root "$HOME/.local"
cargo install --path crates/konyac-vocab --root "$HOME/.local"
```

## 快速开始

### 1. 初始化配置并启动守护进程

```bash
mkdir -p ~/.config/konyac
cp config.example.toml ~/.config/konyac/config.toml

# 启动翻译网关（或通过 systemd --user / brew services 启动）
konyac serve

# 启动纯离线词库守护进程（另一终端或使用 systemd 用户服务）
konyac-vocabd
```

### 2. 常用命令与启动模式

```bash
# CLI 快速查词 / 翻译
konyac ephemeral
konyac -t ja "Hello world"
git log -1 --pretty=%B | konyac
konyac -- health                        # 翻译与子命令同名的单词
konyac health                           # 查看守护进程健康状态与模型列表

# 统一 TUI 模式
konyac-tui "Concurrency is not parallelism."
konyac-tui --popup "Hello world"
konyac-tui --vocab                      # 直接进入离线单词本
konyac-tui --review                     # 直接进入离线 FSRS-5 复习

# 无头词库 CLI
konyac-vocab status --json
konyac-vocab export --format anki_tsv --output vocab.tsv
konyac-vocab export --format json --output vocab.json
```

### 3. 与桌面剪贴板 / OCR 组合

```bash
# Wayland 主选区取词 -> 弹窗 TUI（通过 OSC 52 复制，或搭配 copy_cmd / --output-file）
wl-paste --primary | konyac-tui --popup

# Wayland 截图 OCR -> konyac-tui
grim -g "$(slurp)" - | tesseract stdin stdout -l eng+chi_sim | konyac-tui --popup

# macOS 剪贴板 -> 弹窗 TUI -> 按 Y 复制退出并写回 pbcopy
tmp=$(mktemp)
pbpaste | konyac-tui --popup --output-file "$tmp"
[ -s "$tmp" ] && pbcopy < "$tmp"
rm -f "$tmp"
```

### 4. 常驻翻译浮层

在终端运行第一条命令，用另一终端或快捷键发送选区。套接字须位于当前用户拥有的私有目录（权限 `0700`）。每次发送都会新建会话，即使两次选中的文字相同。有多个会话时才显示标签栏。标签显示原文摘要，未提交的内容只显示 `Draft`。点击标签或在标签上滚动即可切换。**Ctrl+Tab** 切到下一个会话，**Ctrl+Shift+Tab** 切到上一个，**Ctrl+1–9** 跳到对应编号。翻译和追问的普通模式下，也可以按 **h/l** 左右切换或直接按 **1–9** 跳转。自定义绑定优先。Ghostty 浮窗会单独转发上述 Ctrl 组合键，其他终端需确保将按键传给 TUI。普通模式按 **q** 关闭当前会话，关闭最后一个才会退出。最多同时保留 12 个会话，满额需先关闭一个。未提交的草稿只保留在内存中。

在 Hyprland 和 Ghostty 下，可把[启动脚本](packaging/omarchy/konyac-popup)安装为 `~/.local/bin/konyac-popup`。将 `konyac-popup` 绑定到窗口显隐快捷键，将 `konyac-popup --selection` 绑定到划词翻译快捷键。只有后者会读取 Wayland 主选区，并将选中文字和活动窗口标签交给配置的翻译服务。

```bash
konyac-tui --popup --listen "$XDG_RUNTIME_DIR/konyac-popup.sock"
# 在另一终端或通过快捷键执行
wl-paste --primary --no-newline --type text | konyac-tui --send-selection "$XDG_RUNTIME_DIR/konyac-popup.sock"
```

## 配置说明

### `konyac`（`~/.config/konyac/config.toml`）

完整配置项（`[server]`、`[limits]`、`[cache]`、`[[service]]`、`[prompt]`）见 [`config.example.toml`](config.example.toml)。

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

- 设置环境变量 `KONYAC_TCP_TOKEN` 后，所有 TCP 请求均须携带 `Authorization: Bearer <token>`（监听非回环地址时必须设置）。

### `konyac-tui`（`~/.config/konyac/tui.toml`，可选）

常用可选项：`secondary_lang`、`cefr_level`（`A1`–`C2`）、`theme`（`"dark"` | `"light"` | `"ansi"`）、`accent_color`、`icons`（`"nerd"` | `"unicode"` | `"ascii"`）、`mouse`（`true` | `false`）、`auto_extract`、`history_max_entries`（设为 `0` 时停止写入同时保留磁盘已有历史）、`copy_cmd`、`vocabd_socket` 与自定义 `[keybindings.*]`。

## 仓库结构与文档索引

| 路径 | 说明 |
| :--- | :--- |
| [`crates/konyac`](crates/konyac) | 翻译网关守护进程与 CLI |
| [`crates/konyac-tui`](crates/konyac-tui) | 纯 UTF-8 统一终端前端（Translate / Follow-up / Workbench / Wordbook / Review） |
| [`crates/vocab-core`](crates/vocab-core) | 词库领域模型、词形规范化、FSRS-5 调度、不可变 v1 Schema 与导出器 |
| [`crates/konyac-vocabd`](crates/konyac-vocabd) | 纯离线 SQLite WAL + FTS5 HTTP-over-UDS 守护进程 |
| [`crates/konyac-vocab`](crates/konyac-vocab) | 无头 CLI（`export`、`status`） |
| [`docs/API_SPEC.md`](docs/API_SPEC.md) | `konyac` HTTP/SSE 接口、鉴权与缓存规范 |
| [`docs/DESIGN.md`](docs/DESIGN.md) | `konyac-tui` 交互规范、快捷键、`Esc` 阶梯与 `/dev/tty` 架构 |
| [`docs/VOCABD_SPEC.md`](docs/VOCABD_SPEC.md) | `konyac-vocabd` UDS API、SQLite 模型、FSRS-5 与不可变 v1 Schema 规范 |
| [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) | `konyac` 内部驱动、配置热重载与实现细节 |
| [`docs/VOCAB_ARCHITECTURE.md`](docs/VOCAB_ARCHITECTURE.md) | `vocab-core` / `konyac-vocabd` / `konyac-vocab` 内部架构 |
| [`packaging/`](packaging) | systemd 用户单元与 AUR `PKGBUILD` |

## 许可证

[MIT](LICENSE)
