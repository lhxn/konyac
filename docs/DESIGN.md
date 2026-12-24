# `konyac-tui` 架构与交互设计规范

本文档定义 `konyac-tui` 的统一前端架构（双守护进程 + 单 TUI 前端）、4 视图与浮层交互、统一卡片视觉层次、Wordbook 删除与词条追问闭环、Review 卡片内固定操作栏、本地历史持久化以及与 `konyac` / `konyac-vocabd` 的集成边界。

---

## 1. 定位与 Monorepo 组件职责边界

本系统遵循**双守护进程 + 单统一 TUI 前端（Route 3）**与**契约单一归属原则**：

| Crate | 职责边界 | 存储与依赖 | 角色 |
| :--- | :--- | :--- | :--- |
| **`crates/konyac`** | 纯 UTF-8 翻译与结构化输出网关（`/health`、`/translate` SSE） | 内存 `[cache]` | 翻译后端权威所有者 |
| **`crates/vocab-core` + `konyac-vocabd` + `konyac-vocab`** | **100% 离线、零 LLM 依赖**个人词库中心：`konyac-vocabd`（HTTP-over-UDS）+ 无头 CLI `konyac-vocab`（`export`、`status`） | SQLite WAL（`$XDG_DATA_HOME/konyac-vocab/vocab.db`） | 词库契约权威所有者 |
| **`crates/konyac-tui`** | 跨平台（Linux / macOS）**统一纯 UTF-8 终端前端**：主翻译、翻译追问与词条追问、Vocab Workbench 抽词、Card/Tip 预览入库、单词本（Wordbook）浏览/编辑/删词/删义项与 FSRS-5 复习（Review） | 本地 JSONL 历史（`history.jsonl`）；读 `tui.toml` 与 `konyac/config.toml` `[server]` | 唯一交互式 TUI 前端 |

### Explicit Non-Goals（明确不做清单）

1. **零 GUI 剪贴板与图片/多模态支持**：不集成 Wayland/X11/macOS 原生图形剪贴板库，不接收或编解码图片；复制统一通过终端 **OSC 52**（或可选 `copy_cmd` / `--output-file`）。
2. **不内置合成器 / WM IPC 探测**：来源上下文仅通过 `--context` 显式传入。
3. **不做“单次合并 JSON 流式翻译”**：主翻译永远走纯文本 SSE 流；生词抽取通过 `v`（或可选 `auto_extract`）按需触发。
4. **禁止新建无义项的 Tip-Only 词条**：任何新建入库的词条必须先具备至少 1 条义项；`TipPreview` 遇到未收录词条时先兜底生成完整卡片再原子入库，兜底失败即整体保存失败。
5. **`CardPreview` 不设结构化编辑表单；`TipPreview` 仅提供轻量内联编辑**：词条结构化字段修改、删义项、删词条与手写 Tip 管理在内置 `Wordbook` 视图中完成；`TipPreview` 在 `Idle` 态支持按 `e` 原地微调 `Kind` / `Title` / 多行 `Content`（进入保存/重试锁定期后禁止修改以保障冻结幂等载荷）。

---

## 2. CLI 参数、启动形态、`tui.toml` 与本地历史

### 2.1 CLI 参数与环境变量（`src/cli.rs`, `src/config.rs`）

```text
konyac-tui [OPTIONS] [TEXT]...
```

| 参数 | 环境变量 | 说明 |
| :--- | :--- | :--- |
| `--endpoint <URL>` | `KONYAC_ENDPOINT` | 覆盖 `konyac` 网关地址（`unix:/path` 或 `http(s)://host[:port]`，无回退） |
| `--config <FILE>` | `KONYAC_CONFIG` | 指定 `konyac` 配置文件路径以读取 `[server]` |
| `--tui-config <FILE>` | `KONYAC_TUI_CONFIG` | 指定 `konyac-tui` 配置文件路径（默认 `$XDG_CONFIG_HOME/konyac/tui.toml`） |
| `--vocab` | — | 直接以独立词库模式启动到 `Wordbook` 视图（与 `--review`、`[TEXT]...` 互斥） |
| `--review` | — | 直接以独立词库模式启动到 `Review` 视图（与 `--vocab`、`[TEXT]...` 互斥） |
| `--vocabd-socket <PATH>` | `KONYAC_VOCABD_SOCKET` | 覆盖 `konyac-vocabd` UDS 路径（空串回退配置/默认路径） |
| `--popup` | — | 以紧凑弹窗样式启动 |
| `--output-file <PATH>` | — | 配合 `Y`（复制并退出）在剪贴板写入成功后原子写入最终译文 |
| `--context <STR>` | — | 外部脚本传入的来源应用/窗口上下文（不可信文本，仅作分隔用户数据） |
| `--extra <STR>` | — | 本次启动附加指令（合并于配置 `default_extra` 之后） |
| `--target-lang <LANG>` | — | 覆盖本次会话目标语言（校验 BCP-47，2..32 字符） |
| `--service <NAME>` | — | 覆盖本次会话默认服务 |
| `--model <NAME>` | — | 覆盖本次会话默认模型 |
| `--thinking <LEVEL>` | — | 覆盖推理深度（`minimal` / `low` / `medium` / `high`） |
| `[TEXT]...` / `stdin` | — | 非空位置参数或非 TTY `stdin` 管道（上限 `12 MiB` UTF-8）作为初始待翻译文本 |

### 2.2 启动形态与离线容错

1. **翻译模式（默认）**：无初始文本时进入 `View::Translate` `Mode::Insert`；捕获到非空初始文本时自动发起翻译并进入 `Mode::Normal`。
2. **直达词库 / 复习模式（`--vocab` / `--review`）**：`standalone_vocab_mode = true`，直接进入 `View::Wordbook` 或 `View::Review`；即使 `konyac` 离线，词库浏览、编辑、删词、手写 Tip 与 FSRS-5 复习依然 100% 可用（仅 AI 追问提示 `konyac` 离线）。

### 2.3 `tui.toml` 配置与默认值（`src/config.rs`, `src/keymap.rs`）

读取 `$KONYAC_TUI_CONFIG` > `$XDG_CONFIG_HOME/konyac/tui.toml` > `~/.config/konyac/tui.toml`（`#[serde(default, deny_unknown_fields)]`，`1 MiB` 上限）。关键默认值：
- `secondary_lang = "en"`、`cefr_level = "B2"`、`default_extra = None`、`accent_color = "cyan"`、`theme = "dark"`（`"dark" | "light" | "ansi"`）、`mouse = true`、`icons = "nerd"`、`auto_extract = false`、`vocab_card_concurrency = 4`（`1..=8`）、`structured_thinking = "minimal"`、`history_max_entries = 200`（`0` 不触碰磁盘）、`vocabd_socket = None`、`copy_cmd = None`。
- 向后兼容垫片：`tui.toml` 静默容忍已废弃字段 `vocab_bin`、`[keybindings.insert].paste`、`[keybindings.translate_normal].{remove_last_image, preview_cand_1..3, launch_vocab}`，以及部分 `[keybindings.insert]` 覆盖的 `Alt+Enter` 兼容解析。

### 2.4 本地 JSONL 翻译历史（`src/history.rs`）

- 路径：`KONYAC_HISTORY_PATH` > `$XDG_STATE_HOME/konyac/history.jsonl` > `~/.local/state/konyac/history.jsonl`。
- 专有阻塞工作线程批量落盘，持有 `.<filename>.lock` `flock(LOCK_EX)`、`O_NOFOLLOW`、`0o600` 原子写 + `fsync`，`16 KiB`/字段上限、`4 MiB` 文件上限，`(id | (source_text, target_lang))` 去重。

---

## 3. 3 主工作区 Tab + 1 上下文追问子视图架构

系统采用**3 个并列一级工作区（`Translate` │ `Wordbook` │ `Review`）+ 1 个上下文钻取子视图（`Followup`）**的一级扁平导航模型：
- **Topbar 左导航右状态分区与统一 `▎` 竖条 Tab**：顶栏采用画布原生底色（Dark/Light/ANSI 均与终端背景无缝融合）与严格左右语义分离——**左侧放模式指示 + `▎` 左竖条激活 Tab**（`NORMAL` 采用轻盈 `● NORMAL` 状态灯以免与激活 Tab 竞争，`INSERT`/`SEARCH` 保持醒目实色药丸，激活 Tab 采用 `▎` accent 竖条配 `capsule_active_bg` 柔光底面，ASCII 回退为 `[...]`；剩余宽度充足时在 `>= 64` 列展示全部 3 项 `Translate Wordbook Review (N)`，否则平滑折叠为单激活项；`--popup` 的 `Translate` 保留 `Translate[Pop]`，`Followup` 显示来源面包屑；多会话 `--popup` 模式下顶部渲染 **1 行会话栏**，同样使用 `▎` 竖条激活项与水池宽度分配，矮终端自动回退到底部状态栏 `N/M` 计数）；**右侧集中展示全部状态与上下文**（目标语言 / `Wordbook` 语言对与 `status/kind` 筛选状态 / 历史计数 / 模型 / `konyac` 与 `vocabd` 在线与读写健康 / 后台活动微调器），按优先级自适应裁剪并保留 1 列右边距。双栏工作区（`Translate` / `Wordbook`）之间留出 1 列呼吸间距，列表选中行统一采用 `▎` 左竖条，命令面板右侧实时展示当前值与生效勾标，`Translate` 底部 Workbench 状态条配备细分割线与 `Open` 键位提示，底栏与弹窗底栏使用去方括号排版快捷键提示（弹窗底栏上方配细分割线），空态文案在卡片内水平/垂直居中。
- **Vocab Workbench 统一保存快捷键**：在 `VocabWorkbench` 中取消冗余的 `S`（Batch）独立快捷键，统一由 `Enter`（`Save` / `Save sel`，入库为 `learning`）与 `m`（`Master` / `Master sel`，入库为 `mastered`）自动适配当前是否有 `Space` 勾选词条：有勾选项时批量顺序保存所有待入库勾选项，无勾选项时保存当前光标所在词条。
- **`Tab` / `Shift+Tab` 同级循环切换**：在任意一级工作区的 `Normal` 态（且无浮层、无 Wordbook 搜索聚焦、非 Review `Submitting` 提交中）下，按 `Tab` 向前循环 `Translate -> Wordbook -> Review -> Translate`，按 `Shift+Tab`（`BackTab`）反向循环。`--vocab` / `--review` 仅决定初始落点并跳过 stdin/自动翻译，同样可通过 `Tab` / `Shift+Tab` 切到 `Translate`。
- **动作标签区分**：`Translate` Normal 底栏统一使用 `[v] Extract`（打开 `VocabWorkbench` 抽词）、`[f] Ask`（进入追问）与 `[Tab] Wordbook`（切往词库），消除旧版 `[o] Vocab` 与 `[v] Vocab` 重名冲突；`Wordbook` 底栏显示 `[Tab] Review`，`Review` 底栏显示 `[Tab] Translate`。

### 3.1 四个视图（`View`）

1. **`View::Translate`（`src/ui/translate.rs`）**：`>= 90` 列左右分栏（42%/58%），`< 90` 列上下堆叠；按 `Tab` 切入 `View::Wordbook`，`Shift+Tab` 切入 `View::Review`。
2. **`View::Followup`（`src/ui/followup.rs`）**：从当前工作区按 `f`（Ask）钻取进入的上下文追问子视图，顶栏显示来源面包屑（`Translate › Ask` / `Wordbook › Ask` / `Review › Ask`），支持两种追问来源（`FollowupOrigin`）：
   - **翻译追问（`Translate`）**：围绕当前译文追问（`translate_followup` 独立历史，最多 6 轮非空完成轮次）；按 `t` 提纯 Tip；`Esc` 退回 `View::Translate`；问题折行统一保持 `accent` 粗体，`j/k` 在长轮次内先逐行滚动再切轮（`[`/`]` 直接跳上/下轮），点击对话区可直接选中轮次。
   - **词条追问（`Wordbook { entry_id, lemma }` / `Review { entry_id, lemma }`）**：在 Wordbook 或已翻面的 Review 中按 `f` 切入，将 `EntryDetail`（词头、音标、词类、语言对、全部义项与已有 Tips）以被动 JSON 封装进 `word_followup` 独立会话（绝不覆盖翻译追问历史！）；按 `t` 打开 `TipPreview` 并预加载该 `entry_id` 及其义项作为优先挂载目标，保存成功后自动标记并刷新来源词条；`Esc` 退回来源视图并保留列表光标/复习卡片现场。
3. **`View::Wordbook`（`src/ui/wordbook.rs`, `src/vocab.rs`）**：
   - `>= 90` 列左右分栏（38% 列表 / 62% 详情），`< 90` 列上下堆叠；统一使用图标化面板标题（`Entries · Page X · Y` / `Entry Detail`）、列表内置搜索栏及带状态徽标的高亮词条行（`status/kind` 筛选状态与语言对统一展示在顶栏）；
   - `/` 实时搜索（`60ms` 防抖，聚焦时顶栏模式徽标切换为 `SEARCH`）、`s` 状态筛选、`K` 词类筛选、`l`/`L` 语言对切换（首次健康检查按 `language_pairs[0]` 自动初始化）、`n`/`]` 与 `p`/`[` 游标翻页（第 2 页起传 `include_total=false`）、`m`/`S` 标熟/暂停、`e` 编辑元数据、`t`/`T` 新增/编辑 Tip（复用多行 Markdown 编辑器：`Kind` / `Title` / 多行 `Content`，`Ctrl+S` 或 `Alt+Enter` 提交）、`{`/`}` 选中 Tip、`x` 删除 Tip；
   - **删除能力**：`d` 触发删除整条词条确认弹窗（底栏显式露出 `[d] Del`）；`D` 触发删除单个义项选择弹窗（仅当 `senses.len() > 1` 时可用，仅剩 1 条义项时在底栏提示禁止删除并引导按 `d` 删词条）；
   - `f` 进入该词条的 AI 追问；`Tab` 切至 `View::Review`，`Shift+Tab` 切至 `View::Translate`；`Esc` 仅取消浮层或退出/清空搜索，**绝不切换主工作区 Tab**。
4. **`View::Review`（`src/ui/review.rs`, `src/vocab.rs`）**：
   - **方案 A（卡片内底部固定操作栏，边框永不跳动）**：`FSRS Review` 卡片恒定占满整个 `workspace` 区域，正面词头在卡片内垂直与水平居中，卡片内部底部固定分割线 + 可点击动作区展示当前状态（`0d` 显示为 `<1d`）：
     - `Hidden`：`[Space] Reveal Answer  [m] Master  [S] Suspend`
     - `Revealed`：分色粗体展示 `[1] Again (Xd)  [2] Hard (Xd)  [3] Good (Xd)  [4] Easy (Xd)`
     - `Submitting`：微调器 + `Saving…`（提交期间锁定 `Tab` / `Shift+Tab` 防止切页竞态）
     - `FailedRetry`：红色错误 + `[Enter/R] Retry`（锁定同一 UUIDv7 `Idempotency-Key` 重试）
   - 全局 Footer 仅展示统一导航快捷键（`↑/↓ Scroll · l/L Lang · [f Ask] · Tab Translate · ? Help`，`Revealed` 时额外显示 `f Ask`）；`Tab` 切至 `View::Translate`，`Shift+Tab` 切至 `View::Wordbook`；`Esc` 仅取消浮层，**绝不切换主工作区 Tab**。

### 3.2 共享卡片视觉层次规范（`src/ui/card.rs`）

`CardPreview`、`VocabWorkbench`、`Wordbook` Detail 与 `Review` Revealed 统一通过 `src/ui/card.rs` 渲染，保持一致的排版与 ANSI 16 色分层：
- **词头行**：`accent` 粗体 `lemma` + `Yellow` 音标 + `DarkGray` 元数据（`kind`、语言对、修订/复习信息）；
- **元数据行**：`Forms:` / `Tags:`（非空时统一位置展示）、`Review:`（Wordbook 详情展示，蓝色）；
- **义项列表（`Senses`）**：多义项间严格空 1 行；编号行 `1. [pos]`（`accent` 粗体）+ `gloss`（`White` 粗体）；下属内容统一 **3 格缩进**消除例句外凸：
  - `definition`：默认正文字体，最高可读性；
  - `Usage:` 标签 `Yellow` 粗体 + 正文 `Gray`；
  - `Collocations:` 标签 `theme.info` 粗体 + `·` 分隔搭配词；
  - `Examples:` 3 格缩进 `Green` 引导符 `•` + 原文默认色，5 格缩进译文 `Gray`；
- **笔记区（`Tips`）**：与义项区空 1 行隔开，`accent` 粗体标题 `Tips (N)`；每条显示 `Yellow` `[kind]` + `White` 粗体标题 + 正文 + `DarkGray` 来源。

### 3.3 主题系统、纯渲染分离、鼠标命中与统一浮层（`src/ui/`）

- **统一 `Theme` 设计系统（`src/ui/theme.rs`）**：通过 `Theme::resolve(theme, accent_color)` 提供 `dark` / `light` / `ansi` 三套语义调色板（表面底色、面板边框、焦点强调、状态徽标、快捷键键帽、卡片分级配色），生产 UI 模块禁止出现裸 `Color::DarkGray`/`Color::Gray` 字面量。
- **纯渲染分离与交互热区（`src/ui/state.rs`, `src/tty_handoff.rs`）**：`ui::render(frame, &App, &mut UiState)` 对业务状态 `App` 严格只读；Markdown 增量渲染缓存、列表虚拟状态、滚动上限（`LayoutMetrics`）及鼠标热区（`HitMap`：顶栏 Tab、面板焦点、`Translate` 原文滚轮与底部工作台状态条、`Followup` 轮次点击选中、Wordbook 列表行与详情、Review 翻转/`Master`/`Suspend`/`Retry`/评分按钮、浮层外点击关闭、History 搜索栏、`Palette`/`History`/`Workbench` 二次点击确认及 `Workbench` 勾选区）全部保存在 `UiState` 中，绘制结束后由主循环调用 `app.sync_ui_metrics(...)` 回写。`mouse = true` 时启用 SGR 鼠标捕获（退出与 panic 时成对发送 `\x1b[?1006l\x1b[?1000l` 清理）。
- **统一弹窗栈（`Overlay::Vocab`）与声明式提示注册表（`src/ui/overlays/`, `src/ui/hints.rs`, `src/ui/widgets/`）**：所有居中弹窗均对底层背景施加 `Modifier::DIM` 景深压暗并统一使用 `theme.selection_style()` 高亮选中行；`History` 窄屏（`< 72` 列）支持 `Tab` 在列表与译文预览间切换；合并原双重弹窗状态（废除 `VocabState.modal`，统一归入 `App.overlay` 栈：`ManualPhrase`、`VocabWorkbench`、`History`、`CardPreview`、`TipPreview`、`CommandPalette`、`Help` 与 `Overlay::Vocab` 词库子弹窗）；基础表面、居中弹窗、胶囊 Tab、输入栏、键帽与空态均复用 `src/ui/widgets/*`；`src/ui/hints.rs` 作为唯一真值同时驱动底栏键帽、弹窗底栏提示与 `?` 帮助面板（含 `--popup` 多会话快捷键提示）。

---

## 4. 键位体系、`Esc` 分层与输入隔离

- **严格 1-to-1 `KeySpec` 与冲突校验（`src/keymap.rs`）**：支持 `global`、`insert`、`translate_normal`、`followup_normal`、`card_preview`、`tip_preview` 等作用域校验，丢弃 `Release` 并对状态变更动作忽略 `Repeat`。
- **Bracketed Paste 与 Kitty IME 隔离（`src/tty_handoff.rs`）**：`/dev/tty` 独占读取，`\x1b[200~...\x1b[201~`（`4 MiB` 上限）及 `TextInput` 仅写入聚焦输入控件。
- **`Esc` 唯一优先级阶梯（永不退出）**：
  1. 退出 `TipPreview` 内联编辑（恢复未修改的预览正文），或关闭浮层内的聚焦搜索/二级页面/清空二次确认；
  2. 关闭当前浮层（`CardPreview`/`TipPreview` 正在 `Saving` 时阻止关闭；`VocabWorkbench` 取消加载但保留保存队列）；
  3. 取消活跃流式请求（`Followup` / `Translate` / 后台 `Workbench` 加载）；
  4. `Mode::Insert` → 退回当前视图的 `Mode::Normal`；
  5. `View::Followup`（Normal）→ 退回来源视图（`Translate` / `Wordbook` / `Review`）；
  6. 任意一级工作区（`Translate` / `Wordbook` / `Review`）空闲状态 → 取消或清空本地搜索，**永不跨一级 Tab 切换，也永不退出**（切换工作区用 `Tab`/`Shift+Tab`，退出须按 `q` 或 `Y`，有 pending save 或 Review `Submitting` 时阻止退出）。

---

## 5. 异步流、提示词安全与无 Tip-Only 兜底管线

- **Single-task SSE Drop-to-Cancel & `JobId` 隔离**：`ActiveJobs`（`AbortHandle`）直接持有流式 task；`20ms` 帧合并；单调 `JobId` / `preview_id` / `meta_gen` / 词库请求代际丢弃过期结果。
- **`Untranslatable` 处理**：本地无字母数字预检 + 服务端 `event: untranslatable` + 客户端 `PrefixParser`。
- **Prompt 安全隔离（`src/schemas.rs`）**：`--context`、词库义项/Tips、追问上下文、工作台抽词与 Tip 提纯中的不可信文本一律作为被动 JSON 载荷放进 `text`，严禁裸拼入 `extra`。
- **禁止 Tip-Only 建词与预览内联编辑（`TipPreview` 管线）**：
  - `TipPreview` 在 `Ready` 且 `SaveState::Idle`（未锁定写入/重放）时，支持按 `e` 进入轻量内联编辑（`Tab`/`Shift+Tab` 在 `Kind`/`Title`/多行 `Content` 间切换，`←/→/Space` 切换 `Kind`，`Enter` 在正文换行，`Ctrl+S` 或 `Alt+Enter` 校验非空正文后写回预览并通过 `edit_rev` 刷新 Markdown 缓存；`Esc` 放弃本次编辑退回预览）；
  - `TipAttachTarget` 仅包含 `ExistingEntry`、`ExistingSense` 与 `CreateWithFallbackCard { lemma, source_lang }`；
  - 当选择为未收录词元新建入库时，先调用 `konyac` 生成兜底完整卡片（`build_new_lemma_card_schema`，须包含 `>= 1` 义项），成功后再将卡片义项与该 Tip 通过 `POST /v1/entries` 单事务原子入库并冻结该请求与 UUIDv7 `Idempotency-Key` 供断线重放；
  - 若兜底卡片生成失败或校验失败，整个保存直接失败（允许重试或取消），绝不降级落库空义项词条。

---

## 6. 剪贴板（OSC 52）与 `/dev/tty` 独占架构

- **OSC 52 / `copy_cmd` / `--output-file`（`src/clipboard.rs`）**：向 `/dev/tty` 写原生 OSC 52（GNU Screen 下按 512 字节 DCS 分块）或异步 `copy_cmd`（1500ms）；`Y` 在写入成功且无 pending save 后先原子写 `--output-file`（`0o600`）再退出。
- **`/dev/tty` 独占（`src/tty_handoff.rs`）**：不依赖进程 `stdin`/`stdout`，兼容管道输入与重定向输出（如 `echo "hello" | konyac-tui > out.txt`）；无任何外部 TUI 子进程接力。Linux 端使用 `poll(2)` 等待 `/dev/tty` 与唤醒管道，macOS 端使用 `select(2)` 以规避 XNU `poll(2)` 对 `/dev/tty` 返回 `POLLNVAL` 的问题。

---

## 7. 模块结构与关键踩坑

```text
src/
├── lib.rs                 # 模块导出
├── main.rs                # Tokio 入口、事件循环、ActiveJobs、history worker 与词库异步调度
├── cli.rs                 # clap 参数（含 --vocab / --review / --vocabd-socket）与 12 MiB stdin
├── config.rs              # tui.toml 与 konyac [server] 解析及 XDG 路径
├── clipboard.rs           # OSC 52 / Screen DCS / copy_cmd / --output-file 原子写
├── editor_layout.rs       # grapheme/CJK 折行与光标移动单一真值
├── history.rs             # flock + O_NOFOLLOW + 0o600 JSONL 历史存储
├── keymap.rs              # 1-to-1 KeySpec、作用域冲突校验、旧配置垫片、底栏排版
├── markdown.rs            # 控制符清洗、增量 Markdown 缓存与折行
├── schemas.rs             # 内置 v1 Schema 兜底、工作台/兜底卡片 Schema、Prompt 安全封装
├── tty_handoff.rs         # /dev/tty 后端、TermiosGuard、Kitty/Paste/SGR 鼠标解析器与退出恢复
├── vocab.rs               # Wordbook 与 Review 状态机、词库弹窗 payload、FSRS 重试状态
├── app/                   # 按领域拆分的统一应用状态机（Translate / Followup / Wordbook / Review）
│   ├── mod.rs             # App 核心结构体、构造、导航、sync_ui_metrics 与字段共享状态
│   ├── types.rs           # Mode / View / Overlay / SaveTarget / PrefixParser 等核心类型
│   ├── input.rs           # 全局/视图键位分发与 SGR 鼠标 HitMap 交互
│   ├── translate.rs       # 翻译输入、语言切换、History 与 CommandPalette 逻辑
│   ├── followup.rs        # Translate / Wordbook / Review 三来源追问与 TipPreview 保存管线
│   ├── workbench.rs       # VocabWorkbench 抽词索引、并发预取、单选/多选统一保存与 CardPreview
│   ├── vocab.rs           # Wordbook / Review / Overlay::Vocab 键盘与变更编排
│   ├── events.rs          # AppEvent 异步响应汇总、PendingSave 与 Toast 隔离
│   └── tests.rs           # App 状态机、并发竞态与鼠标交互单元测试
├── client/
│   ├── mod.rs
│   ├── konyac.rs          # Unix->TCP 回退客户端、SSE 流与 complete_structured
│   └── vocabd.rs          # 完整 vocabd UDS 客户端（CRUD / Match / Review）
└── ui/
    ├── mod.rs             # 根布局、Topbar/Footer 分派、Overlay 分派与 Toast 分区
    ├── theme.rs           # Dark / Light / Ansi 语义设计令牌与视觉样式表
    ├── state.rs           # UiState 纯渲染缓存、LayoutMetrics 与 HitMap 交互热区
    ├── hints.rs           # 底栏、弹窗与 ? Help 单一真值提示注册表
    ├── icons.rs           # nerd / unicode / ascii 图标与边框集
    ├── card.rs            # 共享单词卡排版与视觉分层渲染器
    ├── translate.rs       # 主翻译双栏/堆叠视图与工作台状态条
    ├── followup.rs        # 翻译/词条双来源追问视图
    ├── wordbook.rs        # 单词本双栏列表与详情视图
    ├── review.rs          # Review 卡片内固定操作栏视图（方案 A）
    ├── widgets/           # panel / modal / keycaps / tabs / input / empty 可复用组件原语
    ├── overlays/          # manual_phrase / workbench / history / preview / palette / help / vocab
    └── tests.rs           # 主题、布局断点、HitMap、hints 注册表与浮层渲染单测
```

### 关键踩坑
1. **`docs/VOCABD_SPEC.md` 是编译期单元测试 fixture**：`src/schemas.rs` 通过 `include_str!("../docs/VOCABD_SPEC.md")` 校验整段 `extract_vocab_v1` JSON 清单。
2. **禁止依赖进程 `stdin`/`stdout`**：所有终端渲染、窗口尺寸查询、OSC 52 与键盘输入必须绑定 `/dev/tty`。
3. **`history_max_entries = 0` 语义**：必须原样保留磁盘上已有的 `history.jsonl`。
4. **集成测试依赖 `python3`**：`tests/integration.rs` 中的真实二进制 PTY 端到端测试依赖 `PATH` 中的 `python3`（`pty.openpty()`）。
