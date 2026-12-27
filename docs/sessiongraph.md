# SessionGraph 与 Flock Memory v2

[English](#english)

SessionGraph 帮你从多个接入端找回一次决定，先读摘要，再按需展开会话和工具输出。Memory v2 设计把长期笔记保存在 Markdown Vault 中，SQLite 负责检索。

| 能力 | 基线 `3c8950c` | Astra Memory v2 设计 |
| --- | --- | --- |
| 存储 | 写入 `SCHEMA_VERSION=6`，可读 4–6 | `SCHEMA_VERSION=7`，增加观察记录和笔记索引 |
| 检索 | `recall` → `session` → `event` | L1–L4 渐进披露和按工作区生成的启动上下文 |
| 管理 | 来源配置、同步和状态查询 | Vault、Auto-Dream、索引维护和六项只读体检 |

> **升级前先核对 Hub 版本和数据目录。** 基线 Hub 遇到 schema 7 或更高版本时，即使没有传 `--force`，同步也可能重建索引。不要让旧 Hub 对新版索引运行同步或重建。下文标为「v2 设计」的功能尚未在基线提供。

## 先查本机历史（基线）

启动 Hub 后显式指定 `--node local`。使用 `--json` 可以保留展开会话所需的节点和序列字段。

```sh
flock sessiongraph --op status --node local
flock --json sessiongraph "数据库迁移" --op recall --node local
flock --json sessiongraph "数据库迁移" --mode cards --has-errors --node local
```

1. 用 `recall` 召回摘要卡片，记录所选卡片的 `nodeId`、`sessionId`、`startSeq` 和 `endSeq`。默认操作 `search` 在 `mode=cards` 时也会调用 `recall`。
2. 用 `session` 读取同一节点和会话。CLI 传 `--node`、`--session` 和 `--around-seq`，也可用 `--start-seq` 与 `--end-seq` 限定区间。默认折叠大段工具输出，`max_chars` 默认预算为 10,000 个字符。
3. 需要原始证据时，把折叠条目的 `eventSeq` 作为 `event` 的 `seq`（CLI 用 `--seq`）。核对证据的时间和工作区，再决定是否沿用结论。

### CLI、HTTP 与 MCP（基线）

`flock sessiongraph [query] --op <operation>` 向 `POST /api/v1/sessiongraph/query` 发请求。Hub MCP 工具 `flock_sessiongraph` 和 HTTP 查询都使用 `operation`，支持 `node`、`source` 和 `workspace`。例如，MCP 参数 `{"operation":"recall","query":"数据库迁移","node":"local"}` 对应上面的第二条命令。

| Hub 的 10 个操作 | 用途 |
| --- | --- |
| `search`、`recall` | 用中文二元组与 BM25 搜索条目，或结合本地向量检索召回摘要卡片。 |
| `session`、`event`、`trace` | 读取会话窗口、展开事件、追溯关联。 |
| `timeline`、`workspaces`、`touched` | 按时间、工作区或涉及的文件定位历史。 |
| `status`、`index` | 查状态或写索引。`index` 会修改数据库。 |

| 其他基线 HTTP 接口 | 用途 |
| --- | --- |
| `GET /api/v1/sessiongraph/status` | 查状态，限定本机用 `?node=local`。 |
| `GET /api/v1/sessiongraph/setup`、`GET /api/v1/sessiongraph/discover` | 查看已选来源和同步状态，或只读发现可用来源。 |
| `POST /api/v1/sessiongraph/sync` | 异步同步。`sources` 至少指定一个已注册源。默认 `force=false`、`save_setup=true`。只同步一次且不保存选择时传 `save_setup=false`。 |
| `GET /api/v1/sessiongraph/sync-status` | 查看 `syncing` 和 `progress`。上一步返回 `run_id` 只表示请求已受理。 |
| `GET /api/v1/rooms/{id}/messages/{message_id}/work-record` | 按房间消息提取工作记录。 |

强制同步只选部分来源时，未选来源的索引记录可能被移除。`save_setup=false` 只控制配置保存，同步仍会写入索引。

## 数据目录与来源

非空 `FLOCK_HOME` 优先。下文的 `$FLOCK_HOME` 和 `<flock_home>` 都表示解析后的数据根目录。

- Linux 和 macOS 默认使用 `~/.config/flock`。用户目录依次取 `HOME`、`USERPROFILE`、`HOMEDRIVE` 加 `HOMEPATH`。
- Windows 默认使用 `%USERPROFILE%\.config\flock`。用户目录依次取 `USERPROFILE`、`HOMEDRIVE` 加 `HOMEPATH`、`HOME`。
- 都不可用时，在当前目录下使用 `.config/flock`。

| 路径 | 数据归属 |
| --- | --- |
| `$FLOCK_HOME/sessiongraph.db` | 基线 SQLite 检索索引。同目录的 `sessiongraph.json` 保存来源选择，`sessiongraph.db.status.json` 保存索引统计。 |
| `$FLOCK_HOME/flock.db` | 基线 Hub 的房间和消息。SessionGraph 只读访问。 |
| `$FLOCK_HOME/logs/logs.db` | 基线 CLI 和 MCP 命令日志。 |
| `$FLOCK_HOME/memory/` | v2 设计的 Markdown Vault，含根索引 `MEMORY.md` 和笔记。 |

### 九个适配器与房间指针（基线）

Hub 注册九个适配器，保留内置的 `flock_rooms` 指针源。`SessionSourceScanner` 只读扫描源端，增量索引按 `source_path` 匹配旧记录并比较修改时间和大小。Flock 写自己的索引，不写 DSH 的 `~/.dsh/sessiongraph/index.db`。

| 节点 `peer_id` | 检索参数 `source` | 只读输入 |
| --- | --- | --- |
| `antigravity` | `antigravity` | 三个应用目录下的 `brain` 转录与 `conversation_summaries.db` |
| `dsh` | `dsh` | 多帧 zstd JSONL 会话日志 |
| `chatgpt` | `chatgpt` | Codex 当前及归档的 rollout JSONL，含压缩日志 |
| `claude` | `claude` | Claude Code 项目 JSONL |
| `grok` | `grok` | CLI JSONL 与 `state.vscdb` |
| `codebuddy_cn` | `codebuddy` | CodeBuddy 项目 JSONL 与 `codebuddy.db` |
| `zcode` | `zcode` | `cli/db/db.sqlite` 中的会话 |
| `qoder` | `qoder` | Qoder 与 Qoder CN 项目 JSONL |
| `kimi` | `kimi` | Kimi Code 的 `wire.jsonl` 及旧版会话 |
| Hub | `flock_rooms` | 房间标题及参与者的 `(peer_id, session_id)` 关联 |

`flock_rooms` 不复制消息正文。`event` 或 `trace` 可按需从 `flock.db` 回读原文。

### 隐私与资源限制

**基线**　`redact_text` 和 `redact_owned` 用于索引标题、条目及摘要等内容。会话窗口和摘要已有按 UTF-8 字符边界截断的逻辑。事件与工作记录可回读源文件，仍可能含敏感信息。`decompress_session_log` 支持多帧 zstd，输入文件大小限制无法约束累计解压输出。

**v2 设计**　入库、生成摘要和返回证据前都要剥离 `<private>` 块及其内容。工作记录统一经过 `sanitize_work_record`，所有截断都要保留完整 UTF-8 字符。zstd 解压对跨帧累计输出设上限，超限即停止，回退解码也受相同限制。

## 认证与联邦 ACL（基线）

- `auth.token` 供本机 Peer、插件与 MCP 客户端使用。Peer 可调用本机查询接口，由 Hub 按 `node` 代查远端，不能直接调用受保护的联邦协议接口。
- `admin.token` 供 Desktop 与本机管理 CLI 使用。不得写入接入端 MCP 配置或转发给 AI 子进程。
- 两者都受 `Host` 检查约束。即使是获准的非回环 `Host`，也只开放联邦协议、`GET /healthz` 和指定的配对、邀请兑换入口。直接访问 `/api/v1/sessiongraph/*` 返回 `403`。有 `Origin` 时还会检查是否为允许的 Tauri 或回环来源。
- 启用联邦后，匹配的入站 `flk_fed_*` 凭据只能用于获授权的联邦协议。`POST /api/v1/federation/sessiongraph/query` 对应 `federation:sessiongraph`，`GET /api/v1/federation/work-record` 对应 `federation:work_record`。这两项也接受 `federation` 或 `*` 的广泛授权。接收端在本机执行查询，不继续转发到第三节点。

| CLI `--node` 或 HTTP/MCP `node` | 路由行为 |
| --- | --- |
| `local` | 只查本机。 |
| 配对 Hub ID 或前缀 | 定向请求。展开命中时沿用该条记录的 `nodeId`，避免混淆同名会话。 |
| 省略或 `all`，查列表或状态 | `search`、`recall`、`timeline`、`workspaces`、`status` 和不带会话的 `touched` 会查询本机及在线且已启用的远端。检查 `remoteErrors` 以识别不完整结果。 |
| 省略或 `all`，查单个会话 | `session`、`event`、`trace` 和带会话的 `touched` 先查本机，只有 `NotFound` 才尝试在线远端并取首个成功结果。 |
| `index` | 省略节点只在本机执行。显式指定 `all` 或某个远端可触发远端索引写入。 |

**v2 设计边界**　远端检索只返回对端授权的结果。`node` 选择、`shared` 作用域和既有查询权限都不授予远端文件浏览、启动上下文读取、Vault 管理或索引维护权限。

## 从 schema 6 到 schema 7

**基线**　`meta` 表中键 `schema_version` 的值记录版本。`session`、`entry` / `entry_fts`、`session_digest` / `digest_fts`、`session_file` 和 `workspace_registry` 保存会话、条目、摘要、文件关系和工作区。增量写入可将旧版 4、5 迁移到 6。

`open_index` 将不支持的版本归入 `SESSIONGRAPH_CORRUPT`。`read_index_state` 会返回 `None`，索引流程据此启用强制重建。基线 `open_writer` 先切换 WAL，再显式设置 `busy_timeout=5000`。强制重建在同目录的 `.tmp` 库执行 `wal_checkpoint(TRUNCATE)`，关闭连接并清理临时库的伴随文件后重命名。

**v2 设计**　`SCHEMA_VERSION=7` 新增 `observations` / `observations_fts` 存放观察记录及其全文索引，`memory_notes` / `memory_notes_fts` 存放从 Markdown 派生的笔记检索数据。

1. 写入前先识别版本。遇到 **`v > 7`** 返回 `SESSIONGRAPH_UNSUPPORTED_NEWER`，保留原库及 `-wal`、`-shm`，严禁重建、降级或覆盖。显式 `force`、自动同步和维护都不能绕过保护。
2. 写连接先设置 `busy_timeout`，再启用 WAL。强制重建在同目录构造新库，确认检查点完成并关闭连接。协调旧库读写后原子替换，确保新库不会接上旧 WAL。无法安全切换就保留原库，不手工删除活动中的伴随文件。
3. 按规范化的 `source_key` 去重，让同一会话的等价路径只索引一次。保留来源和会话身份，避免合并同一数据库里的不同会话。
4. `db_quick_check` 只读快检，`vacuum_and_checkpoint` 回收空间并处理 WAL，`prune_older_than` 按截止时间裁剪索引。维护不得级联删除源端历史或 Vault 笔记。

## L1–L4 渐进披露（v2 设计）

| 层级 | 操作 | 何时使用 |
| --- | --- | --- |
| L1 | `memory_index` | 先看标识、标题和短摘要，选择候选项。 |
| L2 | `memory_timeline` | 按时间查看观察记录，判断后续决定是否已替代旧结论。 |
| L3 | `memory_details` | 读取选中记录的细节，确认适用范围和上下文。 |
| L4 | `memory_evidence` | 仅在需要核实时读取相关的脱敏证据。 |

`build_session_start_context` 按工作区选取摘要和指针。整个启动上下文硬上限为 **`<=1000` tokens**，包括标题、分隔文本和正文。预算不足时先省略低优先级内容，保留后续检索入口。这个上限独立于 `max_chars` 字符预算和 `MEMORY.md` 文件上限。

## Markdown Vault 单一真相源（v2 设计）

`<flock_home>/memory/` 是长期笔记的单一真相源。索引重建从 Markdown 恢复笔记检索数据，不得删除笔记。每条笔记是独立的 `.md` 文件，作用域与类型可交叉组合。

| 维度 | 取值与用途 |
| --- | --- |
| 作用域 | `global` 全局、`workspaces` 工作区、`agents` 单个 Agent、`shared` 共享 |
| 类型 | `user` 用户偏好、`feedback` 纠偏反馈、`project` 项目决定、`reference` 参考资料 |

文件顶部用 YAML frontmatter 描述元数据。下面示意一条项目笔记，字段仅作说明。

```markdown
---
scope: workspaces
type: project
title: 数据库迁移顺序
---
升级 Hub 后再同步索引。
```

- **读取与复核**　Phase-1 元数据扫描只读每个文件的前 30 行。按更新时间与 `staleness_days` 标记 `stale`，提示复核，过期不会自动删除。
- **并发编辑**　先读取快照，保存 ETag。写入或删除时用 `If-Match` 提交同一版本标记。遇到 `412 Precondition Failed` 或 `409 Conflict`，重新读取快照、比较变更并合并后再提交，避免覆盖别人的修改。
- **路径与删除**　拒绝 `..`、绝对路径、越出 Vault 的符号链接和 Windows 保留设备名（如 `CON`、`PRN`、`AUX`、`NUL`、`COM1`–`COM9`、`LPT1`–`LPT9`）。删除只针对所选笔记及其派生索引，不级联删除其他笔记、工作区文件或源端会话。
- **写入门禁**　`scan_for_secrets` 检查待写内容。命中疑似凭据时拒绝落盘，错误信息不得回显敏感内容。

### 根索引和 Auto-Dream

`<flock_home>/memory/MEMORY.md` 必须同时满足 **最多 200 行、最多 25 KB**。生成时先限制索引长度，不裁掉笔记正文。已有文件若超出任一上限，快照的 `warnings` 和 `flock doctor` 应提示复核。

`consolidate(dry_run)` 用于整理重复笔记和更新根索引。`dry_run=true` 只在内存中生成计划与告警，**严禁落盘、修改索引或删除任何文件**。确认计划后才以 `dry_run=false` 应用变更，重新检查版本、路径、敏感内容和根索引上限。

## HTTP、CLI 与 MCP（v2 设计）

| 本机 HTTP 接口 | 作用 | 对应的 `flock sessiongraph` 子命令 |
| --- | --- | --- |
| `GET /api/v1/sessiongraph/vault` | 读取 `MemoryVaultSnapshot` | `vault list` |
| `POST /api/v1/sessiongraph/vault` | 新建或更新笔记 | `vault save` |
| `DELETE /api/v1/sessiongraph/vault` | 非级联删除一条笔记 | `vault delete` |
| `POST /api/v1/sessiongraph/vault/consolidate` | 整理或预演 | `vault consolidate` |
| `GET /api/v1/sessiongraph/context` | 按工作区生成启动上下文 | `context --workspace <path>` |
| `POST /api/v1/sessiongraph/maintenance` | 快检、回收空间或按时间裁剪 | `maintenance quick-check`、`maintenance vacuum`、`maintenance prune` |

Vault 读取快照的 DTO 保留以下字段名和大小写。

```text
MemoryVaultSnapshot { notes, total, etag, indexLines, indexBytes, staleness_days, stale, memory_md, warnings }
```

`notes` 和 `total` 描述笔记列表。`etag` 用于并发校验。`indexLines` 和 `indexBytes` 计量根索引 `memory_md`。`staleness_days`、`stale` 和 `warnings` 帮助判断是否需要复核。

- **CLI**　基线 `--has-errors` 只会发送 `true` 或留空。HTTP/MCP 的 `has_errors` 已是可选布尔值，摘要召回支持显式 `false`。v2 CLI 补齐三态（省略不筛选、真只保留有错误的记录、假排除有错误的记录）。`--save-setup` 对应基线同步请求已有的 `save_setup`。
- **MCP**　四个 `memory_*` 操作描述 v2 检索语义。基线 `flock_sessiongraph` 没有这些操作。调用前核对 Hub 公布的工具和参数，不能从 HTTP 管理路由推定存在同名 MCP 工具。

## `flock doctor` 六项只读体检（v2 设计）

基线检查数据目录、适配器、`stash.json`、`auth.token` 与接入端配置等。以下六项为新增设计。缺少 `sqlite3` 时，标明跳过依赖它的检查，继续可执行的文件检查。体检不创建数据库，也不执行修复。

| 检查 | 告警条件 |
| --- | --- |
| DB 可读性 | `sessiongraph.db` 缺失或无法只读打开。 |
| 完整性 | `PRAGMA quick_check` 未返回 `ok`，或检查失败。 |
| WAL 体积 | `sessiongraph.db-wal` 超过 64 MiB。 |
| Schema | `schema_version < 7` 提示旧版。大于 7 时报告 `SESSIONGRAPH_UNSUPPORTED_NEWER`，禁止重建或降级。 |
| 根索引 | `<flock_home>/memory/MEMORY.md` 超过 200 行或 25 KB。 |
| 同步新鲜度 | 距上次成功同步超过 24 小时。不能用配置保存时间代替同步成功时间。 |

## English

SessionGraph helps you find a past decision across harnesses. Start with a compact card and expand the underlying session only when needed. The Memory v2 design adds durable Markdown notes and a rebuildable SQLite search index.

| Capability | Baseline `3c8950c` | Astra Memory v2 design |
| --- | --- | --- |
| Storage | Writes `SCHEMA_VERSION=6` and reads versions 4–6 | `SCHEMA_VERSION=7` with observation and note indexes |
| Retrieval | `recall` → `session` → `event` | L1–L4 progressive disclosure and workspace startup context |
| Management | Source selection, sync and status | Vault, Auto-Dream, maintenance and six read-only checks |

> **Check the Hub version and data directory before upgrading.** Baseline sync can rebuild a schema 7 or newer index even without `--force`. Keep baseline writers away from newer indexes. Features marked **v2 design** are unavailable at the baseline.

### Look up local history (baseline)

Start the Hub and specify `--node local` to keep queries on this machine. Use `--json` to retain the identifiers and sequence numbers needed for follow-up requests.

```sh
flock sessiongraph --op status --node local
flock --json sessiongraph "database migration" --op recall --node local
flock --json sessiongraph "database migration" --mode cards --has-errors --node local
```

1. Pick a `recall` card and keep its `nodeId`, `sessionId`, `startSeq` and `endSeq`. The default `search` operation delegates to `recall` in `mode=cards`.
2. Read a `session` window using `--node`, `--session` and either `--around-seq` or both `--start-seq` and `--end-seq`. The default folds large tool payloads and sets `max_chars` to 10,000 characters.
3. To verify a folded entry, pass its `eventSeq` as `seq` to `event` (`--seq` on the CLI). Check the date and workspace before relying on an earlier conclusion.

#### CLI, HTTP and MCP (baseline)

`flock sessiongraph [query] --op <operation>` posts to `POST /api/v1/sessiongraph/query`. Both the HTTP query and the Hub MCP tool `flock_sessiongraph` accept `operation`, `node`, `source` and `workspace`. The MCP arguments for the second example are `{"operation":"recall","query":"database migration","node":"local"}`.

| Ten Hub operations | Purpose |
| --- | --- |
| `search`, `recall` | Search entries using Chinese bigrams and BM25, or retrieve digest cards with optional local vector ranking. |
| `session`, `event`, `trace` | Read a session window, expand an event or trace related activity. |
| `timeline`, `workspaces`, `touched` | Find history by time, workspace or file. |
| `status`, `index` | Inspect status or write the index. `index` changes the database. |

| Other baseline HTTP endpoints | Purpose |
| --- | --- |
| `GET /api/v1/sessiongraph/status` | Read status. Use `?node=local` for this Hub only. |
| `GET /api/v1/sessiongraph/setup`, `GET /api/v1/sessiongraph/discover` | Inspect saved sources and sync state, or discover available sources. |
| `POST /api/v1/sessiongraph/sync` | Start an asynchronous sync. Include at least one registered source in `sources`. Defaults are `force=false` and `save_setup=true`. |
| `GET /api/v1/sessiongraph/sync-status` | Check `syncing` and `progress`. A `run_id` from the sync request only confirms acceptance. |
| `GET /api/v1/rooms/{id}/messages/{message_id}/work-record` | Extract a work record for a room message on demand. |

For a one-off sync, `save_setup=false` leaves the saved selection unchanged. Sync still writes the index. A forced sync of selected sources can remove index rows for unselected sources.

### Paths and sources

A non-empty `FLOCK_HOME` overrides the defaults. Both `$FLOCK_HOME` and `<flock_home>` below refer to the resolved root.

- Linux and macOS default to `~/.config/flock`. Home lookup tries `HOME`, `USERPROFILE`, then `HOMEDRIVE` plus `HOMEPATH`.
- Windows defaults to `%USERPROFILE%\.config\flock`. Home lookup tries `USERPROFILE`, `HOMEDRIVE` plus `HOMEPATH`, then `HOME`.
- If all lookups fail, the root is `.config/flock` under the current directory.

| Path | Contents |
| --- | --- |
| `$FLOCK_HOME/sessiongraph.db` | Baseline SQLite search index. Its siblings `sessiongraph.json` and `sessiongraph.db.status.json` hold source selection and index statistics respectively. |
| `$FLOCK_HOME/flock.db` | Baseline Hub rooms and messages. SessionGraph opens it read-only. |
| `$FLOCK_HOME/logs/logs.db` | Baseline CLI and MCP command logs. |
| `$FLOCK_HOME/memory/` | The v2 Markdown Vault, including its root index `MEMORY.md`. |

#### Nine adapters and one pointer source (baseline)

The Hub registers nine adapters alongside the built-in `flock_rooms` scanner. Each `SessionSourceScanner` reads its source without changing it. Incremental indexing matches `source_path` and compares modification time and size. Flock writes its own index and leaves DSH's `~/.dsh/sessiongraph/index.db` untouched.

| Peer | Query `source` | Read-only input |
| --- | --- | --- |
| `antigravity` | `antigravity` | `brain` transcripts across three application roots and `conversation_summaries.db` |
| `dsh` | `dsh` | Multi-frame zstd JSONL logs |
| `chatgpt` | `chatgpt` | Active and archived Codex rollout JSONL, including compressed logs |
| `claude` | `claude` | Claude Code project JSONL |
| `grok` | `grok` | CLI JSONL and `state.vscdb` |
| `codebuddy_cn` | `codebuddy` | CodeBuddy project JSONL and `codebuddy.db` |
| `zcode` | `zcode` | Sessions in `cli/db/db.sqlite` |
| `qoder` | `qoder` | Qoder and Qoder CN project JSONL |
| `kimi` | `kimi` | Kimi Code `wire.jsonl` and legacy sessions |
| Hub | `flock_rooms` | Room titles and participating `(peer_id, session_id)` links |

`flock_rooms` indexes pointers without duplicating message bodies. `event` and `trace` can read the original messages from `flock.db` on demand.

#### Privacy and resource limits

**Baseline** uses `redact_text` and `redact_owned` for titles, entries and digests. Session windows and digests already support UTF-8-safe truncation. Events and work records can read original files and may contain sensitive data. The input size check does not bound the cumulative output of `decompress_session_log`.

**v2 design** strips `<private>` blocks and their contents before indexing, summarizing or returning evidence. Work records go through `sanitize_work_record`. All truncation respects UTF-8 boundaries. Multi-frame zstd decoding must stop at the cumulative output limit, including on the fallback path.

### Authentication and federation ACL (baseline)

- Local peers, plugins and MCP clients use `auth.token`. They can ask the local Hub to query a remote via `node`. They cannot call protected federation routes directly.
- Desktop and local management clients use `admin.token`. Keep it out of harness MCP configuration and AI subprocesses.
- Both roles are subject to `Host` checks. Even an allowed non-loopback `Host` is limited to federation protocol routes, `GET /healthz` and specific pairing or invitation redemption endpoints. Direct requests to `/api/v1/sessiongraph/*` return `403` for non-loopback hosts. An `Origin` header must match an allowed loopback or Tauri origin.
- With federation enabled, a matching inbound `flk_fed_*` credential works only on authorized federation routes. `POST /api/v1/federation/sessiongraph/query` requires `federation:sessiongraph`. `GET /api/v1/federation/work-record` requires `federation:work_record`. Both accept the broader `federation` or `*` grants. The receiving Hub runs the query locally without relaying it to another node.

| CLI `--node` or HTTP/MCP `node` | Routing |
| --- | --- |
| `local` | This Hub only. |
| Paired Hub ID or prefix | Target that Hub. Reuse the selected result's `nodeId` when opening it. |
| Omitted or `all` for lists and status | `search`, `recall`, `timeline`, `workspaces`, `status` and `touched` without a session query local and online enabled hubs. Check `remoteErrors` for partial results. |
| Omitted or `all` for one session | `session`, `event`, `trace` and session-scoped `touched` try local first. Only `NotFound` triggers a remote lookup. The first success wins. |
| `index` | Omission means local-only. Explicit `all` or a remote target can trigger remote index writes. |

**v2 design** limits remote retrieval to authorized results. Selecting `node` or `shared`, or holding search permission, grants no access to browse remote files, read remote startup context, manage a remote Vault or run remote maintenance.

### From schema 6 to schema 7

**Baseline** records the version under the `schema_version` key in `meta`. `session`, `entry` / `entry_fts`, `session_digest` / `digest_fts`, `session_file` and `workspace_registry` store sessions, entries, digests, file associations and workspaces. Incremental writes can migrate versions 4 and 5 to 6.

`open_index` classifies unsupported versions as `SESSIONGRAPH_CORRUPT`. `read_index_state` returns `None` for such a version, which triggers a force rebuild during indexing. `open_writer` enables WAL before explicitly setting `busy_timeout=5000`. A baseline force rebuild runs `wal_checkpoint(TRUNCATE)` on a sibling `.tmp` database, closes it, removes its temporary sidecars and renames it.

**v2 design** adds `observations` / `observations_fts` for observations and full-text search, and `memory_notes` / `memory_notes_fts` for the Markdown-derived note index.

1. Check the version before writing. For **`v > 7`**, return `SESSIONGRAPH_UNSUPPORTED_NEWER` and preserve the database, `-wal` and `-shm`. Never rebuild, downgrade or overwrite it, even during `force`, automatic sync or maintenance.
2. Set `busy_timeout` before enabling WAL. Build a replacement in the same directory, verify checkpoint completion and close it. Coordinate access to the old database before atomic replacement so the new database never picks up the old WAL. If the swap is unsafe, keep the original. Never manually remove live sidecars.
3. Deduplicate equivalent paths for the same session using a normalized `source_key`. Preserve source and session identity so sessions sharing one database stay distinct.
4. `db_quick_check` checks integrity read-only. `vacuum_and_checkpoint` reclaims space and handles WAL. `prune_older_than` trims index records by age. Maintenance must preserve source history and Vault notes.

### L1–L4 progressive disclosure (v2 design)

| Level | Operation | When to use it |
| --- | --- | --- |
| L1 | `memory_index` | Pick candidates by ID, title and short summary. |
| L2 | `memory_timeline` | Check whether later observations supersede an earlier decision. |
| L3 | `memory_details` | Review the selected record's scope and context. |
| L4 | `memory_evidence` | Retrieve redacted evidence only when verification requires it. |

`build_session_start_context` selects summaries and pointers by workspace. The entire context, including headings and separators, has a hard limit of **`<=1000` tokens**. Omit lower-priority text first and keep pointers for follow-up retrieval. This budget is independent of `max_chars` and the `MEMORY.md` file limits.

### Markdown Vault (v2 design)

`<flock_home>/memory/` is the single source of truth for durable notes. Rebuilding SQLite regenerates the note index from Markdown and preserves the files. Each note is a separate `.md` file with YAML frontmatter. Any scope can be combined with any type.

| Dimension | Values |
| --- | --- |
| Scope | `global` for general preferences, `workspaces` for one workspace, `agents` for one agent, `shared` for shared notes |
| Type | `user` for user preferences, `feedback` for corrections, `project` for project decisions, `reference` for reference material |

- **Read and review** The Phase-1 metadata scan reads only the first 30 lines per note. The update time and `staleness_days` determine `stale`. Staleness prompts review without automatic deletion.
- **Concurrent edits** Read the snapshot and keep its ETag. Send the same value in `If-Match` for a save or deletion. On `412 Precondition Failed` or `409 Conflict`, fetch the latest snapshot, compare changes and reconcile them before retrying.
- **Paths and deletion** Reject traversal, absolute paths, symlinks that escape the Vault and Windows device names such as `CON`, `PRN`, `AUX`, `NUL`, `COM1`–`COM9` and `LPT1`–`LPT9`. Delete only the selected note and its derived rows. Preserve other notes, workspace files and source sessions.
- **Write gate** `scan_for_secrets` must reject suspected credentials before writing, without echoing the sensitive content.

#### Root index and Auto-Dream

`<flock_home>/memory/MEMORY.md` must stay within **both 200 lines and 25 KB**. Limit the generated index while keeping note bodies intact. If an existing index exceeds either cap, surface it in `warnings` and `flock doctor`.

Auto-Dream's `consolidate(dry_run)` organizes duplicate notes and refreshes the root index. With `dry_run=true`, produce the plan and warnings in memory only. **No disk writes, index changes or file deletions are allowed.** Before applying a reviewed plan with `dry_run=false`, recheck the version, paths, sensitive content and root index limits.

### HTTP, CLI and MCP (v2 design)

| Local HTTP endpoint | Purpose | Subcommand after `flock sessiongraph` |
| --- | --- | --- |
| `GET /api/v1/sessiongraph/vault` | Read a `MemoryVaultSnapshot` | `vault list` |
| `POST /api/v1/sessiongraph/vault` | Create or update a note | `vault save` |
| `DELETE /api/v1/sessiongraph/vault` | Delete one note without cascading | `vault delete` |
| `POST /api/v1/sessiongraph/vault/consolidate` | Plan or apply consolidation | `vault consolidate` |
| `GET /api/v1/sessiongraph/context` | Build workspace startup context | `context --workspace <path>` |
| `POST /api/v1/sessiongraph/maintenance` | Check, reclaim space or prune by age | `maintenance quick-check`, `maintenance vacuum`, `maintenance prune` |

The Vault snapshot DTO preserves the following field names and casing.

```text
MemoryVaultSnapshot { notes, total, etag, indexLines, indexBytes, staleness_days, stale, memory_md, warnings }
```

`notes` and `total` describe the list. `etag` supports optimistic locking. `indexLines` and `indexBytes` measure the root index `memory_md`. `staleness_days`, `stale` and `warnings` help identify material to review.

- **CLI** Baseline `--has-errors` sends only true or an unset value. HTTP and MCP already accept an optional `has_errors` boolean and digest recall supports false. The v2 CLI distinguishes omission (no filter), true (only errors) and false (exclude errors). `--save-setup` exposes the existing HTTP sync field `save_setup`.
- **MCP** The four `memory_*` operations define v2 retrieval semantics. Baseline `flock_sessiongraph` lacks these operations. Check the Hub's advertised tool schema before calling them. Check management capabilities separately from HTTP route availability.

### Six read-only `flock doctor` checks (v2 design)

Baseline diagnostics cover the data directory, adapters, `stash.json`, `auth.token` and harness wiring. The six additions below perform no repairs and create no database. When the `sqlite3` CLI is unavailable, report dependent checks as skipped and continue independent file checks.

| Check | Warning condition |
| --- | --- |
| DB readability | `sessiongraph.db` is missing or cannot be opened read-only. |
| Integrity | `PRAGMA quick_check` fails or returns anything other than `ok`. |
| WAL size | `sessiongraph.db-wal` exceeds 64 MiB. |
| Schema | `schema_version < 7` indicates an older schema. Above 7, report `SESSIONGRAPH_UNSUPPORTED_NEWER` and never rebuild or downgrade. |
| Root index | `<flock_home>/memory/MEMORY.md` exceeds 200 lines or 25 KB. |
| Sync freshness | The last successful sync is more than 24 hours old. Saving source preferences does not count as a sync. |

## 源码入口 / Source map

- [路径 / Paths](../crates/flock-core/src/paths.rs) · [同步请求 / Sync DTO](../crates/flock-core/src/wire.rs) · [联邦权限 / Scopes](../crates/flock-core/src/federation.rs)
- [索引引擎 / Engine](../crates/flock-sessiongraph/src/lib.rs) · [写入与版本 / Writer and schema](../crates/flock-sessiongraph/src/write.rs) · [检索 / Queries](../crates/flock-sessiongraph/src/query.rs) · [房间指针 / Room pointers](../crates/flock-sessiongraph/src/flock_rooms.rs)
- [脱敏 / Redaction](../crates/flock-sessiongraph/src/redact.rs) · [解压 / Decoding](../crates/flock-sessiongraph/src/decode.rs) · [工作记录 / Work records](../crates/flock-sessiongraph/src/work_record.rs)
- [扫描器注册 / Scanner registration](../crates/flock-hub/src/state.rs) · [HTTP 路由 / Routes](../crates/flock-hub/src/lib.rs) · [MCP](../crates/flock-hub/src/mcp.rs) · [认证 / Auth](../crates/flock-hub/src/auth.rs) · [跨机路由 / Federation](../crates/flock-hub/src/federation.rs)
- [CLI](../crates/flock-cli/src/main.rs) · [安装体检 / Installer checks](../crates/flock-installer/src/doctor.rs)
