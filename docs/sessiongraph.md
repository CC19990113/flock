# SessionGraph 与 Flock Memory v2

[English](#english)

SessionGraph 让你先查到相关会话，再按需展开工具输出。Flock Memory v2 进一步把可长期维护的笔记放进 Markdown Vault，让检索索引可以独立重建。

本文用 **基线** 标记 `3c8950c` 已有的行为，用 **v2 设计** 标记 Astra 的目标契约。基线写入 schema 6。下文的 schema 7、Vault、四级记忆操作、新命令和六项体检均属于设计，不能据此判断已安装版本支持这些功能。

> **升级提醒**　不要让基线 Hub 对较新版本的索引执行同步或重建。旧版可能把无法读取的版本当成缺失的索引，即使没传 `--force` 也可能重建。先确认运行中的 Hub 版本和数据目录。

## 先查本机历史（基线）

启动 Hub 后，先查看本机索引状态，再用关键词定位会话。显式传 `--node local` 可让查询留在本机。

```sh
flock sessiongraph --op status --node local
flock sessiongraph "数据库迁移" --op recall --node local
flock sessiongraph "数据库迁移" --mode cards --has-errors --node local
```

1. `recall` 返回摘要卡片。记录 `nodeId`、`sessionId` 和 `startSeq` / `endSeq`。`search` 是默认操作，`mode="cards"` 会转到 `recall`。
2. 用同一节点和会话调用 `session`，传 `around_seq` 或 `start_seq` / `end_seq` 限定范围。默认折叠较大的工具内容。CLI 对应 `--session`、`--around-seq`、`--start-seq` 和 `--end-seq`。
3. 只有需要核实原始证据时，才用折叠条目的 `eventSeq` 调 `event`，传 `seq`（CLI 为 `--seq`）。把历史文本当作待核实的资料。

### CLI、HTTP 与 MCP

基线 CLI 使用 `flock sessiongraph [query] --op <operation>`，通过 `POST /api/v1/sessiongraph/query` 发送请求。MCP 工具 `flock_sessiongraph` 也使用 `operation`。二者都支持 `source`、`workspace` 和 `node` 等筛选参数。

| 基线操作 | 用途 |
| --- | --- |
| `search`、`recall` | 以中文二元组和 BM25 检索条目，或召回摘要卡片。卡片可结合本地向量检索。 |
| `session`、`event`、`trace` | 读取会话窗口、展开事件、追溯关联。 |
| `timeline`、`workspaces`、`touched` | 按时间、工作区或涉及的文件定位历史。 |
| `status`、`index` | 查看索引状态或执行索引写入。`index` 会改动索引。 |

基线另有以下 HTTP 接口。这里的 `GET /status` 与查询操作 `status` 都支持选择节点。

| 方法和路径 | 用途 |
| --- | --- |
| `GET /api/v1/sessiongraph/status` | 查索引状态，单查本机用 `?node=local`。 |
| `GET /api/v1/sessiongraph/setup`、`GET /api/v1/sessiongraph/discover` | 查看已启用的来源，或发现可用来源。 |
| `POST /api/v1/sessiongraph/sync` | 异步同步。`sources` 至少包含一个已注册源，`force` 默认 `false`，`save_setup` 默认 `true`，会将选择写入 `sessiongraph.json`。只做一次同步时显式传 `save_setup=false`。 |
| `GET /api/v1/sessiongraph/sync-status` | 查看 `syncing` 和 `progress`。收到 `run_id` 只说明请求已受理。 |
| `GET /api/v1/rooms/{id}/messages/{message_id}/work-record` | 按房间消息提取工作记录。 |

## 数据目录与来源

**基线**　非空 `FLOCK_HOME` 优先。默认 Linux 和 macOS 使用 `~/.config/flock`，Windows 使用 `%USERPROFILE%\.config\flock`，找不到用户目录时依次尝试 `HOMEDRIVE` 加 `HOMEPATH`、`HOME`。下表中的 `$FLOCK_HOME` 和 `<flock_home>` 都指解析后的根目录。

| 路径 | 归属与用途 |
| --- | --- |
| `$FLOCK_HOME/sessiongraph.db` | 基线的 SQLite 检索索引。同步选择存在同目录的 `sessiongraph.json`，索引统计快照为 `sessiongraph.db.status.json`。 |
| `$FLOCK_HOME/flock.db` | 基线 Hub 的房间和消息。SessionGraph 以只读方式访问。 |
| `$FLOCK_HOME/logs/logs.db` | 基线独立的 CLI 和 MCP 命令日志。 |
| `$FLOCK_HOME/memory/` | v2 设计的 Markdown Vault，含根索引 `MEMORY.md` 和笔记。 |

### 九个适配器与房间指针（基线）

Hub 通过 `SessionSourceScanner` 只读扫描原端。增量索引按 `source_path` 查找旧记录，比较修改时间和大小。Flock 自己维护检索库，不写入 DSH 的 `~/.dsh/sessiongraph/index.db`。

| 节点 / Peer | 检索源 / `source` | 只读输入 / Input |
| --- | --- | --- |
| `antigravity` | `antigravity` | 三个 `brain` 目录的转录及 `conversation_summaries.db` |
| `dsh` | `dsh` | 多帧 zstd JSONL 会话日志 |
| `chatgpt` | `chatgpt` | Codex rollout JSONL 和压缩日志 |
| `claude` | `claude` | Claude Code 项目 JSONL |
| `grok` | `grok` | CLI JSONL 和 `state.vscdb` |
| `codebuddy_cn` | `codebuddy` | CodeBuddy 共用的项目 JSONL 和 `codebuddy.db` |
| `zcode` | `zcode` | `cli/db/db.sqlite` 中的会话 |
| `qoder` | `qoder` | Qoder 与 Qoder CN 项目 JSONL |
| `kimi` | `kimi` | Kimi Code 的 `wire.jsonl` 及旧版会话 |
| Hub | `flock_rooms` | 房间标题和参与者的 `(peer_id, session_id)` 关联 |

`flock_rooms` 只建指针，不复制消息正文。`event` 或 `trace` 仍可能按需从 `flock.db` 读取原文。只读扫描并不保证查询结果中没有敏感内容。

### 隐私与资源限制

**基线**　`redact_text` 和 `redact_owned` 用于索引标题、条目、摘要等内容。工作记录可回读源文件。`decompress_session_log` 支持多帧 zstd，输入文件大小检查无法限制累计解压输出。

**v2 设计**　入库、生成摘要和返回证据时都要剥离 `<private>` 块及其内容，工作记录统一经过 `sanitize_work_record`。截断时保留完整 UTF-8 字符。zstd 解压要限制跨帧累计输出，超限停止，回退解码路径同样受限。写入 Vault 还须通过下文的 `scan_for_secrets` 门禁。

## 认证与跨机查询

**基线**　`auth.token` 供本机 Peer 使用，可调用本机 SessionGraph 查询，不能直接访问联邦接口。`admin.token` 供本机管理使用。二者均受 `Host` 检查约束。允许的非回环 `Host` 也只开放联邦协议、`GET /healthz` 和指定的配对、邀请兑换入口。直接访问本机 `/api/v1/sessiongraph/*` 会返回 `403`。存在 `Origin` 时还会检查来源。

启用联邦后，匹配的入站 `flk_fed_*` 凭据只可用于获授权的联邦协议。`POST /api/v1/federation/sessiongraph/query` 要求 `federation:sessiongraph`，`GET /api/v1/federation/work-record` 另需 `federation:work_record`。标准权限也接受 `federation` 或 `*` 的广泛授权。接收端在本机执行查询，不继续向其他节点转发。

本机接口也可由 Hub 代查远端。CLI 用 `--node`，HTTP 查询和 MCP 用 `node`。

| 选择方式 | 基线行为 |
| --- | --- |
| `local` | 只查本机。 |
| 指定配对 Hub 的 ID 或节点前缀 | 定向请求该节点。展开命中时沿用返回的 `nodeId`，避免同名会话混淆。 |
| 省略或 `all` | `search`、`recall`、`timeline`、`workspaces`、`status` 和不带会话的 `touched` 会查本机及在线且已启用的远端。 |
| 省略或 `all`，读取单个会话 | `session`、`event`、`trace` 和带会话的 `touched` 先查本机。只有 `NotFound` 才向在线远端查询并取首个成功结果。 |
| `index` | 省略时只在本机执行。显式 `all` 或指定远端可触发远端索引写入。 |

**v2 设计边界**　跨机检索只能取回对端授权的结果。不能从 `node`、`shared` 或既有检索权限推定有权浏览对端文件、读取其启动上下文、写入或整理 Vault、执行维护。基线没有这些远端接口。

## 从 schema 6 到 schema 7

**基线**　`SCHEMA_VERSION=6`，查询可读 4–6。`session`、`entry` / `entry_fts`、`session_digest` / `digest_fts`、`session_file` 和 `workspace_registry` 保存会话、全文索引、摘要、文件关系和工作区。版本来自 `meta` 的 `schema_version`。

`open_index` 将不支持的版本归入 `SESSIONGRAPH_CORRUPT`。`read_index_state` 可能返回 `None`，索引流程会据此启用强制重建。已有强制重建在临时库上执行 `wal_checkpoint(TRUNCATE)`，关闭连接并清理临时库的伴随文件后重命名。`open_writer` 先切换 WAL，后显式设置 `busy_timeout=5000`。

**v2 设计**　`SCHEMA_VERSION=7` 新增 `observations` / `observations_fts` 存放观察记录及其全文索引，`memory_notes` / `memory_notes_fts` 存放从 Markdown 派生的笔记检索数据。

1. 写入前先识别版本。遇到 **`v > 7`** 返回 `SESSIONGRAPH_UNSUPPORTED_NEWER`，保留原库及 WAL 文件，严禁重建、降级或覆盖。显式 `force`、自动同步和维护都不能绕过检查。
2. 写连接先设置 `busy_timeout`，再启用 WAL。强制重建要在同目录准备新库，完成检查点并协调旧库读写，保证原子替换时新库不会接上旧的 `-wal` / `-shm`。无法安全切换就保留原库，不手工删除活动中的伴随文件。
3. 按规范化的 `source_key` 去重，同一来源的等价路径只索引一次。保留来源和会话身份，避免把同一个数据库中的不同会话合并。
4. `db_quick_check` 只读检查完整性，`vacuum_and_checkpoint` 回收空间并处理 WAL，`prune_older_than` 按截止时间裁剪索引。维护不得级联删除原端历史或 Vault 笔记。

## 四级渐进披露（v2 设计）

| 层级 | 操作 | 何时使用 |
| --- | --- | --- |
| L1 | `memory_index` | 先看候选记忆的标题、标识和简短摘要，选定相关项。 |
| L2 | `memory_timeline` | 查看相关观察的时间顺序，判断结论是否被后续决定替代。 |
| L3 | `memory_details` | 读取选中记录的细节，确认适用范围和上下文。 |
| L4 | `memory_evidence` | 仅在需要核实时读取对应的脱敏证据。 |

`build_session_start_context` 按工作区选取相关摘要和指针，整个启动上下文硬上限为 **1000 tokens**（`<=1000`），包括标题和分隔文本。预算不足时省略低优先级内容，保留后续检索入口。该上限独立于基线 `session` 的 `max_chars` 字符预算和 `MEMORY.md` 的文件上限。

## Markdown Vault 单一真相源（v2 设计）

`<flock_home>/memory/` 是跨端长期记忆的单一真相源；`sessiongraph.db` 中的 `memory_notes` / `memory_notes_fts` 仅是由 Vault 派生的可重建检索投影。删除或重建 SQLite 索引不会丢失 Vault 中的 Markdown 笔记。

### 4 作用域 × 4 类型

| 维度 | 取值 | 用途 |
| --- | --- | --- |
| 作用域（Scope） | `global` / `workspaces` / `agents` / `shared` | 区分全局偏好、工作区专属、单 Agent 专属与跨端共享记忆 |
| 类型（Type） | `user` / `feedback` / `project` / `reference` | 区分用户习惯、纠偏反馈、项目上下文与外部引用 |

### 文档格式、元数据扫描与安全门禁

- **YAML frontmatter**：每条笔记为独立 `.md` 文件，顶部包含结构化 YAML frontmatter（如 `id`、`scope`、`type`、`title`、`workspace`、`updated_at`、`staleness_days` 等字段）。
- **Phase-1 30 行元数据扫描**：索引与列表阶段仅先扫描每个文件前 **30 行**以解析元数据与摘要，避免在大规模笔记库中无界读入全文。
- **过期标记（`staleness_days`）**：根据笔记更新时间与 `staleness_days` 阈值计算 `stale` 状态，提示用户或 Agent 复核陈旧记忆，不会自动删除。
- **并发控制（ETag / `If-Match`）**：读取快照返回当前 `etag`；写入或删除携带 `If-Match` 执行乐观锁校验，版本冲突或过期返回 HTTP **`412 Precondition Failed`** / **`409 Conflict`**，防止多端静默覆盖。
- **路径安全**：严格禁止路径遍历（`..`、绝对路径注入、跨根目录符号链接）以及 Windows 保留设备名（如 `CON`、`PRN`、`AUX`、`NUL`、`COM1`–`COM9`、`LPT1`–`LPT9`）。
- **非级联安全删除**：删除单条 Vault 笔记仅移除该 Markdown 文件及其派生索引记录，绝不级联删除原端会话历史、工作区文件或其他作用域笔记。
- **`scan_for_secrets` 写入门禁**：写入 Vault 前经过只读敏感内容扫描门禁；命中疑似凭据模式时拒绝落盘并返回错误（实现与校验严禁在仓库文档或测试中写入真实密钥字面量）。

### `MEMORY.md` 索引硬上限

`<flock_home>/memory/MEMORY.md` 作为根级记忆入口，严格执行双重硬上限：

- 行数上限：**`<= 200` 行**
- 体积上限：**`<= 25 KB`**（25,600 字节）

超限时 `MemoryVaultSnapshot.warnings` 与 `flock doctor` 会给出告警，避免把过长的根索引塞爆模型上下文。

### Auto-Dream 整理（`consolidate(dry_run)`）

Auto-Dream 整理用于归并重复或低信号记忆、更新索引摘要并控制在 `MEMORY.md` 硬上限内：

- 调用入口：`consolidate(dry_run)`（HTTP `POST /api/v1/sessiongraph/vault/consolidate`）。
- **`dry_run=true`**：只返回预计变更计划、告警与目标统计，**严禁落盘、修改索引或删除任何文件**。
- **`dry_run=false`**：在通过 `If-Match` 与 `scan_for_secrets` 校验后原子更新 Vault 文件与索引，并保留可回溯记录。

## Memory v2 HTTP、CLI 与 MCP 契约（v2 设计）

### HTTP 路由

| 方法和路径 | 用途 |
| --- | --- |
| `GET /api/v1/sessiongraph/vault` | 列出 Vault 笔记快照，支持作用域/类型/工作区筛选 |
| `POST /api/v1/sessiongraph/vault` | 新增或更新笔记（校验 `If-Match` ETag 与 `scan_for_secrets`） |
| `DELETE /api/v1/sessiongraph/vault` | 非级联安全删除笔记（校验 `If-Match` ETag） |
| `POST /api/v1/sessiongraph/vault/consolidate` | 执行 Auto-Dream 整理，支持 `dry_run=true` 只预演不落盘 |
| `GET /api/v1/sessiongraph/context` | 生成会话启动上下文（硬上限 `<= 1000` tokens） |
| `POST /api/v1/sessiongraph/maintenance` | 执行 `quick_check` / `vacuum` / `prune`，接受 `days`、`max_mb`、`dry_run` |

### `MemoryVaultSnapshot` DTO

```json
{
  "notes": [],
  "total": 0,
  "etag": "sha256-or-version-tag",
  "indexLines": 0,
  "indexBytes": 0,
  "staleness_days": 30,
  "stale": false,
  "memory_md": "",
  "warnings": []
}
```

### CLI 子命令与参数增强

```sh
# 维护（只读检查 / 压缩检查点 / 按天或大小裁剪索引）
flock sessiongraph maintenance quick-check
flock sessiongraph maintenance vacuum --max-mb 256
flock sessiongraph maintenance prune --days 90 --dry-run

# Vault 管理（列表 / 保存 / 删除 / Auto-Dream 整理）
flock sessiongraph vault list
flock sessiongraph vault save --if-match <etag> ...
flock sessiongraph vault delete --if-match <etag> ...
flock sessiongraph vault consolidate --dry-run

# 启动上下文（按工作区裁剪，<= 1000 tokens）
flock sessiongraph context --workspace /path/to/repo
```

同时扩展现有检索与同步参数：三态 `--has-errors`（区分不筛选 / 仅错误 / 排除错误）以及 `--save-setup`（控制是否把本次 `sources` 选择持久化到 `sessiongraph.json`）。

## `flock doctor` 六项只读体检（v2 设计）

基线 `flock doctor` 检查 `flock_home`、适配器源码、`stash.json`、`auth.token` 与各 Harness 接线状态。v2 设计新增 **6 项只读体检**（缺 `sqlite3` CLI 时优雅降级为跳过/提示，绝不报错崩坏或写入数据库）：

1. **DB 可读**：检查 `$FLOCK_HOME/sessiongraph.db` 是否存在且可只读打开。
2. **`PRAGMA quick_check`**：执行只读完整性快检，发现损坏立即告警。
3. **WAL 体积**：检查 `sessiongraph.db-wal` 是否超过 **`64 MiB`**，提示执行 `vacuum` / checkpoint。
4. **Schema 版本**：检查 `meta.schema_version` 是否 **`< 7`**（若 `> 7` 则按 `SESSIONGRAPH_UNSUPPORTED_NEWER` 保护提示，严禁建议重建/降级）。
5. **`MEMORY.md` 上限**：检查 `<flock_home>/memory/MEMORY.md` 是否超过 **`200` 行**或 **`25 KB`**。
6. **同步新鲜度**：检查最近一次成功同步距今是否超过 **`24h`**。

## English

SessionGraph indexes cross-harness history read-only into `$FLOCK_HOME/sessiongraph.db`, while Flock Memory v2 stores durable notes in the Markdown Vault at `<flock_home>/memory/` so the SQLite index remains a disposable, rebuildable projection. This document marks `3c8950c` behavior as **baseline** (`基线`, `SCHEMA_VERSION=6`) and Astra's target contract as **v2 design** (`v2 设计`, `SCHEMA_VERSION=7`).

- **Storage & safety (`v2 设计`)**: `SCHEMA_VERSION=7` adds `observations`/`observations_fts` and `memory_notes`/`memory_notes_fts`. Version `> 7` returns `SESSIONGRAPH_UNSUPPORTED_NEWER` and must never be rebuilt or downgraded. Write connections set `busy_timeout` before enabling WAL, dedupe via canonical `source_key`, and expose `db_quick_check`, `vacuum_and_checkpoint`, and `prune_older_than`. Never let a baseline Hub sync or rebuild a newer v7+ database.
- **L1–L4 progressive disclosure (`v2 设计`)**: `memory_index` → `memory_timeline` → `memory_details` → `memory_evidence`. `build_session_start_context` enforces a hard **`<= 1000` token** cap.
- **Markdown Vault (`v2 设计`)**: 4 scopes (`global|workspaces|agents|shared`) × 4 types (`user|feedback|project|reference`), YAML frontmatter, Phase-1 30-line metadata scan, `staleness_days`, ETag/`If-Match` optimistic locking (`412`/`409`), traversal & Windows reserved-name guards, non-cascading delete, `scan_for_secrets` write gate, and `MEMORY.md` hard limits (**200 lines / 25 KB**). Auto-Dream `consolidate(dry_run)` performs no disk writes or deletions when `dry_run=true`.
- **Sources & privacy**: 9 read-only harness adapters (`antigravity`, `dsh`, `chatgpt`, `claude`, `grok`, `codebuddy_cn`, `zcode`, `qoder`, `kimi`) plus pointer-only `flock_rooms`. v2 strips `<private>` blocks, routes work records through `sanitize_work_record`, truncates on UTF-8 boundaries, and enforces bounded multi-frame zstd decompression.
- **Auth & federation ACL**: `auth.token` (local peer queries) and `admin.token` (local admin) stay loopback-gated; non-loopback `Host` requests return `403` on `/api/v1/sessiongraph/*`. Inbound `flk_fed_*` tokens allow only scoped federation endpoints (`federation:sessiongraph`, `federation:work_record`) without relaying to third nodes.
- **HTTP, CLI & doctor (`v2 设计`)**: Adds `GET/POST/DELETE /api/v1/sessiongraph/vault`, `POST /api/v1/sessiongraph/vault/consolidate`, `GET /api/v1/sessiongraph/context`, and `POST /api/v1/sessiongraph/maintenance` returning `MemoryVaultSnapshot { notes, total, etag, indexLines, indexBytes, staleness_days, stale, memory_md, warnings }`; CLI subcommands `maintenance <quick-check|vacuum|prune>`, `vault <list|save|delete|consolidate>`, `context --workspace <path>`, tristate `--has-errors`, and `--save-setup`; and 6 read-only `flock doctor` checks (DB readability, `PRAGMA quick_check`, WAL `> 64 MiB`, schema `< 7`, `MEMORY.md` `> 200L / > 25 KB`, sync freshness `> 24h`, degrading gracefully when `sqlite3` is absent).
