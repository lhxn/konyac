# `konyac-vocabd` 与 `konyac-vocab` 规范（`VOCABD_SPEC`）

本文档是 `konyac-vocab` 组件（`crates/vocab-core`、`crates/konyac-vocabd`、`crates/konyac-vocab`）的权威契约规范，定义其核心架构、本地传输安全、SQLite 数据模型、HTTP-over-UDS API 契约、幂等与并发控制、FSRS-5 调度规则、Anki/JSON 导出格式、不可变 LLM Schema 治理以及 `konyac-vocab` 无头 CLI 约定。

---

## 1. 定位、组件结构与传输安全

### 1.1 组件职责

- **核心词库组件**（共享领域模型、规范化、FSRS-5 与 Schema 权威定义），包含三个 crate：
  1. **`vocab-core`**：纯领域模型、规范化/分词、FSRS-5 调度、`api_version = 1` Schema 清单与确定性 ETag、Socket 路径发现及导出序列化（零网络、零 SQLite）。
  2. **`konyac-vocabd`**：纯本地守护进程，持有个人词库 SQLite 数据库、提供 `/v1/match` 查重提示、`GET /v1/schema` 下发、原子入库 CRUD 与 FSRS 间隔重复调度。
  3. **`konyac-vocab`**：轻量无头（Headless）CLI 工具（`export`、`status`/`stats`）；交互式单词本与 FSRS-5 复习 TUI 统一由 `konyac-tui`（`--vocab` / `--review`）提供。
- **100% 纯本地、零 LLM 依赖**：`konyac-vocabd` 与 `konyac-vocab` 绝不主动发起任何外部网络请求或调用 `konyac`；卡片生成与 Tip 提炼均由前端预览完成后再提交入库。

### 1.2 传输安全与持久化路径（v1）

- **传输层（v1 仅 Unix Domain Socket）**：
  - Socket 路径优先级：`--socket <PATH>` > `KONYAC_VOCABD_SOCKET`（非空且去空白）> `$XDG_RUNTIME_DIR/konyac-vocabd/vocabd.sock` > `/tmp/konyac-vocabd-<geteuid>/vocabd.sock`（**Linux 与 macOS 均使用 `/tmp`，不使用 `$TMPDIR`**）。
  - Socket 规范路径长度必须 `< 104` 字节（上限 `103` 字节，兼容 macOS `sun_path`）。
  - 父目录权限严格为 `0700`（禁止 symlink，属主须为当前 euid），Socket 文件权限为 `0600`；通过先建原始 `FD_CLOEXEC` socket 再 `bind -> chmod 0600 -> listen(128)` 消除权限竞态。
  - 客户端连接前校验 Socket 路径非 symlink，并通过 `SO_PEERCRED` 验证服务端 UID 等于当前 `geteuid()`。
  - 进程启动持有双 OS 文件锁（`<db>.lock` 与 `<sock>.lock`，`O_NOFOLLOW | O_NONBLOCK`，`0600`，`File::try_lock()`，无 PID 文件）；存在旧同 UID socket 时以 `1s` 超时探测连接，仅在 `ConnectionRefused` 且 `(dev, ino)` 匹配时清理 stale socket。
  - **v1 不开放 TCP 监听**；若未来扩展 loopback TCP 给跨进程/浏览器桥接场景，必须强制启用独立的 `KONYAC_VOCABD_TOKEN` Bearer 恒定时间校验。
- **持久化数据库路径**：
  - 默认路径：`$XDG_DATA_HOME/konyac-vocab/vocab.db`（回退 `$HOME/.local/share/konyac-vocab/vocab.db`），可通过 `--db <PATH>` 覆盖。
  - 启动校验（含解析后的符号链接祖先）**严禁存放在 `$XDG_RUNTIME_DIR`、`/tmp`、`/dev/shm` 或 `/private/tmp` 下**。
  - 数据库文件与 `-wal`/`-shm` 边车强制 `0600`、禁止 symlink 且拒绝硬链接数据库（`nlink > 1`）。
  - SQLite v3 运行参数：`journal_mode = WAL`、`synchronous = FULL`、`foreign_keys = ON`、`busy_timeout = 3000ms`、只读连接池 `query_only = ON`；无 SQLite 触发器，FTS5（`entries_fts`）与别名索引（`entry_aliases`）在写事务内显式维护。

---

## 2. 权威数据模型、SQLite 表与 FSRS-5 调度

### 2.1 核心实体关系

采用 **`Entry -> Senses + Tips + ReviewState`** 聚合模型：

1. **`Entry`（词条主实体）**
   - `id`: `String`（UUIDv7，稳定主键）
   - `schema_version`: `u32`（`1`）
   - `revision`: `u64`（每次实质变更自增，用于乐观并发校验）
   - `source_lang`: `String`（归一化小写 BCP-47，如 `"en"`、`"fr"`、`"ja"`；允许 `"und"`，写接口拒绝 `"auto"`）
   - `target_lang`: `String`（归一化小写 BCP-47，如 `"zh-cn"`）
   - `lemma`: `String`（展示用原形，如 `"charge"`、`"put up with"`）
   - `normalized_lemma`: `String`（将字母/数字之间的词内连字符 `-`/`‐`/`‑` 转为空格、按 Unicode 空白折叠为单空格并执行 **ASCII 小写转换** `.to_ascii_lowercase()`；唯一索引 `(source_lang, normalized_lemma)`）
   - `kind`: `word | phrasal_verb | idiom | collocation | term`
   - `phonetic`: `Option<String>`
   - `forms`: `Vec<String>`（已知屈折/变形表，驱动 `/v1/match` 精准匹配；入库时自动剔除与 `normalized_lemma` 相同的项）
   - `status`: `learning | mastered | suspended`
   - `tags`: `Vec<String>`
   - `lookup_count`: `u32`
   - `created_at` / `updated_at`: `i64`（Unix 毫秒时间戳）

2. **`Sense`（义项分组）**
   - `id`: `String`（UUIDv7）
   - `entry_id`: `String`（外键级联删除）
   - `pos`: `String`（如 `"v."`、`"n."`、`"phr. v."`）
   - `gloss`: `String`（简短语境释义，用于列表展示与 `/v1/match` 提示如 `charge[充电]`）
   - `definition`: `String`（1~2 句完整释义）
   - `usage_note`: `Option<String>`
   - `collocations`: `Vec<String>`
   - `examples`: `Vec<{ source: String, translation: String }>`
   - `created_at`: `i64`（Unix 毫秒时间戳）

3. **`Tip`（助记、词根、辨析与追问沉淀笔记）**
   - `id`: `String`（UUIDv7）
   - `entry_id`: `String`
   - `sense_id`: `Option<String>`（`None` 表示词条级 Tip；`Some` 表示绑定到特定 `Sense`）
   - `kind`: `mnemonic | etymology | contrast | usage | note`
   - `title`: `Option<String>`
   - `content`: `String`（Markdown 纯文本）
   - `source`: `manual | follow_up`
   - `created_at`: `i64`

4. **`ReviewState`（单条词条的间隔重复调度状态，FSRS-5）**
   - **策略版本与常量**：`scheduler_policy_version = "fsrs5-v1"`，`algorithm = "fsrs"`，`desired_retention = 0.90`，`learning_step = 10 min`，`relearning_step = 10 min`，`max_interval_days = 36500.0`，官方 19 参数权重 `w0..=w18`。
   - **调度粒度约定（v1）**：以 **`Entry` 为单位**维护一张合并复习卡（复习背面聚合展示所有 `senses` 与 `tips`，避免同一多义词短期内轰炸队列；已知权衡：对多义词按某一义项评分会更新整词词条的到期时间）。
   - 字段：`algorithm`（`"fsrs"`）、`state`（`new | learning | review | relearning | unscheduled`）、`due_at`（`Option<i64>`）、`stability`（`f64`）、`difficulty`（`f64`）、`reps`（`u32`）、`lapses`（`u32`）、`last_reviewed_at`（`Option<i64>`）。
   - **状态转换规则**：
     - `unscheduled` 拒绝评分；
     - `(new | learning, again)` → `learning`（`interval_days = 0`，延迟 `10 min`，`lapses` 不变）；
     - `(review | relearning, again)` → `relearning`（`interval_days = 0`，延迟 `10 min`，仅当原状态为 `review` 时 `lapses += 1`）；
     - 任意可复习状态评 `hard | good | easy` 均直接进入 `review`（`interval_days >= 1` 天；当日内重评采用 FSRS-5 short-term stability 公式）；
   - **至少一条义项不变量（禁止新建 Tip-Only 词条）**：所有新建词条必须包含至少一条合法义项（`sense` 或非空 `extra_senses`），使每条入库词条都以 `ReviewState.state = new` 进入正常复习队列；不允许创建 `senses = []` 的空义项新词条，也不允许通过 `PATCH` 删除词条的最后一条义项。`ReviewPhase::Unscheduled` 仅保留用于安全读取/导出/删除历史遗留数据库中的空义项记录。

5. **幂等与审计表**
   - `review_logs`：`id`、`entry_id`、`rating`、`reviewed_at`、`prev_state_json`、`next_state_json`、`scheduler_policy_version`、`idempotency_key`。
   - `idempotency_keys`：`scope`、`key`、`request_hash`、`response_status`、`response_body`、`created_at`（v1 永久保留，不做过期清理）。

---

## 3. HTTP-over-UDS API 契约（`api_version = 1`）

### 3.1 `GET /health`

返回守护进程状态、写 API 版本、Schema manifest ETag、各状态计数与语言对汇总：

```json
{
  "status": "ok",
  "version": "0.1.0",
  "api_version": 1,
  "schema_manifest_etag": "v1-be0345d3c5dea19e",
  "due_count": 12,
  "total_entries": 18,
  "learning_entries": 14,
  "mastered_entries": 3,
  "suspended_entries": 1,
  "language_pairs": [
    {
      "source_lang": "en",
      "target_lang": "zh-cn",
      "total_entries": 18,
      "due_count": 12,
      "last_updated_at": 1760000000000
    }
  ]
}
```

`language_pairs` 按 `(source_lang, target_lang)` 分组，先按最近更新时间（Unix 毫秒）降序排列，同一时间按 `source_lang`、`target_lang` 升序排列。每组的 `due_count` 使用与待复习队列相同的到期条件。

### 3.2 `GET /v1/schema`

下发 `api_version`、确定性 `manifest_etag`（计算方式：将 `{"api_version": 1, "schemas": schemas}` 递归按对象键字典序排列后以紧凑 JSON 做 SHA-256，取前 8 字节格式化为 `"v1-<16 hex>"`）与 **3 个不可变词库侧 LLM Schema**（不含任何翻译侧 Schema）。为兼容 `konyac` 全部上游驱动（OpenAI / Anthropic / Gemini），所有 JSON Schema 严格遵守最小兼容子集：**所有对象 `additionalProperties: false`、全属性列于 `required`、不使用 `["string", "null"]` 联合类型（可选标量用空字符串 `""`，可选集合用空数组 `[]`）**。

```json
{
  "api_version": 1,
  "manifest_etag": "v1-be0345d3c5dea19e",
  "schemas": {
    "extract_vocab_v1": {
      "type": "object",
      "additionalProperties": false,
      "required": ["vocab"],
      "properties": {
        "vocab": {
          "type": "array",
          "description": "0 to 3 high-value unfamiliar words, phrasal verbs, idioms, or collocations in the source text that are not already covered by the skip list. Return [] if none.",
          "items": {
            "type": "object",
            "additionalProperties": false,
            "required": ["lemma", "gloss"],
            "properties": {
              "lemma": {
                "type": "string",
                "description": "Canonical dictionary form (e.g. 'turn down', 'put up with')."
              },
              "gloss": {
                "type": "string",
                "description": "Concise contextual meaning in the target language."
              }
            }
          }
        }
      }
    },
    "vocab_card_v1": {
      "type": "object",
      "additionalProperties": false,
      "required": [
        "lemma",
        "kind",
        "phonetic",
        "pos",
        "gloss",
        "definition",
        "usage_note",
        "collocations",
        "examples",
        "forms"
      ],
      "properties": {
        "lemma": {
          "type": "string",
          "description": "Canonical dictionary form."
        },
        "kind": {
          "type": "string",
          "enum": ["word", "phrasal_verb", "idiom", "collocation", "term"]
        },
        "phonetic": {
          "type": "string",
          "description": "Standard IPA pronunciation if certain, otherwise empty string."
        },
        "pos": {
          "type": "string",
          "description": "Part of speech in context (e.g. 'v.', 'n.', 'phr. v.', 'idiom')."
        },
        "gloss": {
          "type": "string",
          "description": "Short contextual meaning for card list and skip-list hints."
        },
        "definition": {
          "type": "string",
          "description": "Concise contextual explanation in 1 to 2 sentences."
        },
        "usage_note": {
          "type": "string",
          "description": "Register, grammar pattern, or nuance tip; empty string if unnecessary."
        },
        "collocations": {
          "type": "array",
          "items": {
            "type": "string"
          },
          "description": "2 to 4 natural collocations."
        },
        "examples": {
          "type": "array",
          "description": "1 to 2 short bilingual example sentences matching this sense.",
          "items": {
            "type": "object",
            "additionalProperties": false,
            "required": ["source", "translation"],
            "properties": {
              "source": {
                "type": "string"
              },
              "translation": {
                "type": "string"
              }
            }
          }
        },
        "forms": {
          "type": "array",
          "items": {
            "type": "string"
          },
          "description": "Key inflections or spelling variants for local matching."
        }
      }
    },
    "extract_tip_v1": {
      "type": "object",
      "additionalProperties": false,
      "required": ["target_lemma", "kind", "title", "content"],
      "properties": {
        "target_lemma": {
          "type": "string",
          "description": "Suggested canonical word or phrase this tip belongs to, or empty string if unclear."
        },
        "kind": {
          "type": "string",
          "enum": ["mnemonic", "etymology", "contrast", "usage", "note"]
        },
        "title": {
          "type": "string",
          "description": "Short descriptive title (e.g. 'Word root: ubique' or 'vs prohibit')."
        },
        "content": {
          "type": "string",
          "description": "Distilled, concise tip content in Markdown without conversational filler."
        }
      }
    }
  }
}
```

### 3.3 `POST /v1/match`（只读启发式匹配服务）

- **定位**：只读（不增加 `lookup_count`），供前端查重与提示；匹配失败或超时由前端降级忽略，入库时仍在服务端事务内重新去重校验。
- **请求**：`{ "source_lang": "en", "text": "...", "limit": 20 }`（`source_lang` 必填，支持 `"auto"` 跨语种精确匹配；`limit` 默认 `20`，截断至 `1..=100`）。
- **分词、限制与排序规则**：
  1. 输入按 UTF-8 边界截断至 `16 KiB`（不发射截断残词）；拆句切词（保留词内撇号 `'`/`’`/`＇` 与后缀 `+`/`#`，不切分 CJK 连续串），最多提取 `256` 个候选 span（n-gram 窗口 `1..=6` 词，若单行输入 `<= 6` 词则整串优先作为首候选）；
  2. 通过 `entry_aliases` 精确匹配词形/原形，返回 `status`（`learning` / `mastered` / `suspended`）与已有义项 `glosses`；
  3. 排序规则：**整输入命中优先（`is_whole DESC`）→ `normalized_lemma ASC` → `entry_id ASC`**，再截断至 `limit`。

```json
{
  "matches": [
    {
      "entry_id": "019...",
      "lemma": "charge",
      "status": "learning",
      "glosses": ["充电"]
    },
    {
      "entry_id": "019...",
      "lemma": "put up with",
      "status": "mastered",
      "glosses": ["忍受"]
    }
  ]
}
```

### 3.4 `POST /v1/entries`（单事务原子入库 / 合并）

- **Header**：必须携带有效 UUID `Idempotency-Key: <uuid>`。
- **请求体（`CreateEntryRequest`，`deny_unknown_fields`，无 `tags` 字段）**：
  - 必填：`source_lang`（合法 BCP-47，**拒绝 `"auto"`**）、`target_lang`、`lemma`、`kind`、`status`。
  - 可选：`phonetic`、`forms`、`sense`（单个 `CreateEntrySense`）、`extra_senses`（`Vec<CreateEntrySense>`，默认 `[]`）、`attach_to_sense_id`（`Option<String>`）、`tips`（`Vec<InitialTipPayload>`，默认 `[]`）。
  - 约束：每个义项的 `pos`、`gloss`、`definition` 去首尾空白后须非空；`attach_to_sense_id` 与非空 `extra_senses` 互斥；若同时传入 `attach_to_sense_id` 与 `sense`，将跳过创建 `sense` 并把 `tips` 挂到目标 `sense_id`。
- **原子行为（`200 OK`，返回 `SavedEntryResponse { id, revision, lemma, status, merged }`）**：
  1. 在写事务内**先校验幂等键**（同 key 同 payload 重放原 `200` 响应，同 key 异 payload 返回 `409 conflict`）；
  2. 按 `(source_lang, normalized_lemma)` 查重；不存在则新建 `Entry`（**必须至少提供 `sense` 或非空 `extra_senses`，禁止新建无义项的 Tip-Only 词条；否则返回 `400 invalid_request`**，且支持在同一事务内同时附带初始 `tips` 并以 `ReviewState.state = new` 入库）；
  3. 已存在则按 `sense` → `extra_senses` 顺序合并（基于规范化 `pos` 与分号/逗号/斜杠/顿号子句集合做义项去重，并与已有词条同义项合并），并支持仅挂接 `attach_to_sense_id` 或追加 `tips`；合并目标语冲突（携带新义项或 `attach_to_sense_id` 且请求 `target_lang` 与已有词条不同）返回 `409 conflict`；`attach_to_sense_id` 不存在或不属于该词条返回 `400 invalid_request`；
  4. 已存在词条递增 `lookup_count`、合并 `forms`（剔除 `lemma` 自身）、仅在原有 `senses == 0` 时更新 `kind`、状态绝不从 `mastered`/`suspended` 降级回 `learning`（仅可提升或保持），递增 `revision` 并重建 FTS5 与别名索引。

### 3.5 `POST /v1/entries/{id}/tips`

- **Header**：必须携带有效 UUID `Idempotency-Key: <uuid>`。
- **请求体（`AttachTipRequest`）**：`{ "sense_id": Option<String>, "kind", "title": Option<String>, "content", "source" }`。
- **行为（`200 OK`，返回 `SavedTipResponse { id, entry_id, entry_revision }`）**：在单事务内校验 `entry_id`（不存在返回 `404`）及可选 `sense_id`（不属于该词条返回 `404`），追加 `Tip`、递增 `Entry.revision` 并刷新 FTS5 索引。

### 3.6 词库检索、编辑与删除（主要供 `konyac-tui` 使用）

- `GET /v1/entries?q=&status=&kind=&source_lang=&target_lang=&limit=30&cursor=&include_total=true`：
  - 返回 `EntryListResponse { items: Vec<EntrySummary>, total_count: u64, next_cursor: Option<String> }`。
  - 按 `updated_at DESC, id DESC` 排序；`limit` 截断至 `1..=200`（默认 `30`）；`include_total=false` 时跳过 `COUNT` 查询返回 `total_count: 0`；游标格式 `updated_at|id|<filter_sha256>` 严格绑定当前全部筛选条件（不匹配返回 `400`）。
  - 检索优先级：`entries_fts`（BM25 / FTS5 前缀匹配）、`entry_aliases` 与 `LIKE` 回退（兼容 CJK 子串检索）。
  - 当前代码边界注意：`source_lang=` 空串会被忽略，而 `target_lang=` 空串会进入 BCP-47 校验并返回 `400`。
- `GET /v1/entries/{id}`：返回完整 `EntryDetail`（含 `senses`、`tips`、`review`）。
- `PATCH /v1/entries/{id}`：需携带 `expected_revision`（不匹配返回 `409 conflict`）；支持更新 `kind`、`status`、`tags`、`forms`、三态字段 `phonetic`（省略不变 / `null` 清空 / 字符串更新）以及 `senses` 增量操作（`op = "add" | "update" | "delete"`）。删除非最后一条义项时自动将其关联 `tips.sense_id` 置 `NULL`；**禁止删除词条的最后一条义项**（会触发事务回滚并返回 `400 invalid_request`，如需彻底移除请调用 `DELETE /v1/entries/{id}`）；为历史遗留 `unscheduled` 词条首次添加义项时仍兼容初始化 `ReviewState` 为 `new`。返回 `200 OK` `EntryDetail`。
- `DELETE /v1/entries/{id}[?expected_revision=<u64>]`：级联删除词条（可选携带 `expected_revision` 校验并发冲突），成功返回 **`204 No Content`**。
- `PATCH /v1/entries/{id}/tips/{tip_id}`：需携带 `expected_revision`，支持更新 `kind`、`content` 与三态 `title`、`sense_id`；返回 `200 OK` `EntryDetail`。
- `DELETE /v1/entries/{id}/tips/{tip_id}?expected_revision=<u64>`：**必填**查询参数 `expected_revision`（缺失返回 `400`），成功返回 **`200 OK` 与更新后的 `EntryDetail`**（非 `204`）。

### 3.7 间隔重复复习（主要供 `konyac-tui` 使用）

- `GET /v1/reviews/due?limit=50&source_lang=&target_lang=`：
  - 返回 `DueReviewsResponse { as_of, scheduler_policy_version, items: Vec<DueCard { entry, previews }>, total_due }`（`previews` 预计算 `again`/`hard`/`good`/`easy` 4 档下一状态与间隔天数）。
  - 拉取 `status == learning`、至少有一个义项、`review.state != unscheduled` 且 `due_at <= as_of` 的到期卡片；`limit` 截断至 `1..=200`（默认 `50`）；先按可选 `source_lang`/`target_lang` 过滤再统计 `total_due` 并截断 `items`。注意：此处传递空 `source_lang=` 或 `target_lang=` 均会因 BCP-47 校验返回 `400`。
- `POST /v1/reviews`：
  - 需携带 `Idempotency-Key`、`entry_id`、`expected_revision`、`rating`（`again | hard | good | easy`）与可选 `as_of: Option<i64>`（允许范围 `[max(last_reviewed_at, created_at), server_now + 60_000ms]`，越界返回 `400`）。
  - 卡片不可复习或尚未到期返回 `409 conflict`。成功返回 `200 OK` `SubmitReviewResponse { entry_id, entry_revision, review_log_id, review, interval_days }`。

### 3.8 一致性快照导出（供 `konyac-vocab export` 调用）

- `GET /v1/export[?format=anki_tsv|json]`（默认 `anki_tsv`）：在单次只读快照事务中导出，服务端流式总字节上限为 `64 MiB`（`MAX_EXPORT_BYTES`）：
  - `json`：`ExportSnapshot { export_version: 1, exported_at, scheduler_policy_version, entries }`（完整 `EntryDetail` + `review_logs`）。
  - `anki_tsv`：UTF-8 无 BOM 制表符分隔文本，固定 3 行头声明：
    - `#separator:tab`
    - `#html:true`
    - `#columns:id\tlemma\tphonetic\tsenses\texamples\ttips\ttags`
    按 `(normalized_lemma, source_lang, id)` 升序导出 7 列（单遍 HTML 转义 `& < > " '`，`\t` 转空格，换行转 `<br>`），**不包含任何调度状态或复习日志**。

### 3.9 请求限额、超时与统一错误响应

- **服务端限制（`konyac-vocabd/src/server.rs`）**：请求体上限 `2 MiB`；接口超时 `READ = 2s`、`MATCH = 350ms`、`WRITE = 4s`、`EXPORT = 10s`。
- 所有非 2xx 响应统一返回 JSON：`{"code": "<snake_case>", "error": "<human message>"}`：

| HTTP 状态 | `code` | 含义 |
| :--- | :--- | :--- |
| `400` | `invalid_request` | 缺失字段、未知枚举值、非法语言/UUID/查询参数、非法 `Content-Type`、空请求体或不支持的 HTTP 方法 |
| `404` | `not_found` | 目标 `entry_id` / `sense_id` / `tip_id` 不存在 |
| `409` | `conflict` | `Idempotency-Key` 被不同 payload 复用、`expected_revision` 冲突、合并 `target_lang` 冲突、或卡片当前未到期不可复习 |
| `422` | `unprocessable_entity` | JSON 字段类型错误或包含 `deny_unknown_fields` 拒绝的未知字段 |
| `500` | `internal_error` | SQLite 内部故障、写入队列满或超时 |

---

## 4. Schema 治理与跨 Crate 兼容性约定

1. **API 版本与 Schema ID 严格解耦**：
   - `api_version = 1` 标识 HTTP 写入/查询协议版本；
   - `extract_vocab_v1`、`vocab_card_v1`、`extract_tip_v1` 为不可变（Immutable）契约，随 `GET /v1/schema` 下发；客户端通过 `manifest_etag`（`"v1-be0345d3c5dea19e"`）检测漂移；破坏性字段变更必须升为新 Schema ID 与新 `api_version`。
2. **文档作为编译期 Fixture 契约**：
   - `crates/vocab-core` 与 `crates/konyac-tui` 的单元测试均直接 `include_str!` 本文档 §3.2 的 `extract_vocab_v1` JSON 代码块做一致性断言。任何涉及 §3.2 Schema JSON 块的改动必须严格保持单一真值同步。
3. **前端握手与降级**：
   - 前端收到 `api_version != 1`、非法结构或 `manifest_etag` 与 `/health.schema_manifest_etag` 不一致时，禁用词库写入并提示版本升级；
   - 前端打开预览浮层时锁定当次使用的 Schema 快照直至保存结束。

---

## 5. `konyac-vocab` 无头 CLI 契约

- **CLI 入口与必需子命令**（交互式单词本与 FSRS-5 复习 TUI 位于 `konyac-tui --vocab` / `--review`）：
  - `konyac-vocab [--socket <PATH>] status|stats [--json]`：查询 `GET /health` 并打印统计或 JSON。
  - `konyac-vocab [--socket <PATH>] export --format <anki_tsv|anki-tsv|json> --output/-o <PATH|-> [--force]`：只读流式导出；禁止覆盖/写入 `.db`/`.sqlite`/`.sqlite3`/`-wal`/`-shm`/`.lock`、符号链接、含 SQLite/WAL 魔数头的文件或存在 `-wal`/`-shm`/`.lock` 伴生文件的路径，先写 `0600` 临时文件 `sync_all` 再原子发布。
  - 注意：`konyac-vocab` 通过 `clap(env = "KONYAC_VOCABD_SOCKET")` 读取 socket 覆盖；未传子命令直接退出非零并输出 CLI 用法提示。
