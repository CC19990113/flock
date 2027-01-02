# SessionGraph 与 Flock Memory v2

[English](#english) · [联邦协议](federation-protocol.md) · [运维手册](operations-runbook.md) · [记忆模型与检索](memory-models.md) · [恢复与迁移](memory-reliability.md) · [评测报告](memory-evaluation.md)

SessionGraph 从多个接入端检索会话，先展示摘要，再按需展开原文。Flock Memory v2 把长期笔记保存在 Markdown Vault，使用 schema 7 的 SQLite 索引检索历史。

| 任务 | 入口 |
| --- | --- |
| 找回一次决定 | 从 `recall` 卡片进入 `session`，按序列号展开 `event` |
| 读写长期笔记 | HTTP Vault、CLI `sessiongraph vault` 或 MCP `flock_memory` |
| 检查存储 | `flock doctor` 与 `flock sessiongraph maintenance quick-check` |

> **升级警告**　`v0.4.0-beta.6` 可读 schema 4–7，索引只写 v7。升级前先停止旧 Hub 写入，备份一致的数据库和 Vault。回退程序时隔离新库。迁移前核对已选来源的[扫描健康状态](#扫描健康状态)。

## 先查本机历史

启动 Hub 后显式指定 `--node local`。使用 `--json` 可以保留展开会话所需的节点和序列字段。

```sh
flock sessiongraph --op status --node local
flock --json sessiongraph "数据库迁移" --op recall --node local
flock --json sessiongraph "数据库迁移" --mode cards --has-errors --node local
```

1. 用 `recall` 召回摘要卡片，记录所选卡片的 `nodeId`、`sessionId`、`startSeq` 和 `endSeq`。默认操作 `search` 在 `mode=cards` 时也会调用 `recall`。
2. 用 `session` 读取同一节点和会话。CLI 传 `--node`、`--session` 和 `--around-seq`，也可用 `--start-seq` 与 `--end-seq` 限定区间。默认折叠大段工具输出，`max_chars` 默认预算为 10,000 个字符。
3. 需要原始证据时，把折叠条目的 `eventSeq` 作为 `event` 的 `seq`（CLI 用 `--seq`）。核对证据的时间和工作区，再决定是否沿用结论。

### CLI、HTTP 与 MCP

普通查询和单来源或未指定来源的 `index` 默认走 `POST /api/v1/sessiongraph/query`。`flock sessiongraph [query] --op <operation>` 也支持操作子命令。`index` 指定多个来源或带 `--save-setup` 时改走 `POST /api/v1/sessiongraph/sync`。Hub MCP 工具 `flock_sessiongraph` 和 HTTP 查询都使用 `operation`，支持 `node`、`source` 和 `workspace`。例如，MCP 参数 `{"operation":"recall","query":"数据库迁移","node":"local"}` 对应上面的第二条命令。

| `flock_sessiongraph` 的 10 个操作 | 用途 |
| --- | --- |
| `search`、`recall` | 用中文二元组与 BM25 搜索条目，或结合本地向量检索召回摘要卡片。 |
| `session`、`event`、`trace` | 读取会话窗口、展开事件、追溯关联。 |
| `timeline`、`workspaces`、`touched` | 按时间、工作区或涉及的文件定位历史。 |
| `status`、`index` | 查状态或写索引。`index` 会修改数据库。 |

### MCP 与 DSH 的 28 个查询字段

Hub MCP 与 DSH [工具定义](../adapters/dsh-plugin-flock/src/tools.ts) 的 `flock_sessiongraph` 共用上表 10 个操作和下列 28 个字段。DSH 将已提供的字段原样 POST 给 HTTP。两者的工具定义都禁止额外属性，但默认路由、校验和可用权限有差别。

| 用途 | 字段 | 传参建议 |
| --- | --- | --- |
| 选择查询 | `operation`、`mode`、`query`、`node` | 默认 `search`。`mode=cards` 切到 `recall`。`node` 默认为 `local`。 |
| 筛选 | `source`、`workspace`、`since`、`until`、`kinds`、`has_errors`、`file` | 时间是含边界的 Unix 毫秒，起点不晚于终点。后两项筛选召回卡片。 |
| 分页与片段 | `limit`、`offset`、`dedupe_by_session`、`max_snippet_chars` | MCP 限制为 1–200 条，偏移从 0 开始。片段 1–280，搜索按 UTF-16 单元、召回按字符计。 |
| 会话 | `session_id`、`around_seq`、`start_seq`、`end_seq`、`before_seq`、`window_turns`、`fold_tools`、`max_chars` | `session`、`event`、`trace` 要求会话 ID。序号区间含两端，`before_seq` 不含上界。窗口 0–20 轮，默认 4。 |
| 证据与追溯 | `seq`、`window_before`、`window_after`、`depth` | `event` 要求非负 `seq`。前后各 0–20 条，追溯深度 1–64。 |
| 本机重建 | `force` | 仅用于 `index`，默认 `false`。 |

`source` 使用下方来源表中的检索名。MCP 还规范化 `codex→chatgpt`、`cc→claude`、`codebuddy_cn→codebuddy`、`zc→zcode`、`qodercli→qoder`、`kimi-code→kimi`、`agy→antigravity`。`kinds` 枚举为 `user`、`assistant`、`tool`、`tool_result`、`title`、`session_link`。不筛选就省略它，MCP 拒绝空数组。

HTTP `query` 限制查询串为 4,096 字节、48 个分词，`kinds` 最多 32 项，`limit` 为 1–200。HTTP 独有的 `sources` 与 `source` 互斥，除 `index` 外只能选一个去重后的来源。DSH 描述中 `max_chars=0` 表示无限，但 HTTP 与 MCP 都要求 1–200,000 个字符（`1..=200000`）。跨端调用请遵循较严的范围。

### 同步与状态

| 其他 HTTP 接口 | 用途 |
| --- | --- |
| `GET /api/v1/sessiongraph/status` | 查状态，限定本机用 `?node=local`。 |
| `GET /api/v1/sessiongraph/setup`、`GET /api/v1/sessiongraph/discover` | 查看已选来源和同步状态，或只读发现可用来源。 |
| `POST /api/v1/sessiongraph/sync` | 异步同步。`sources` 至少指定一个已注册源。默认 `force=false`、`save_setup=true`。只同步一次且不保存选择时传 `save_setup=false`。 |
| `GET /api/v1/sessiongraph/sync-status` | 查看 `syncing` 和 `progress`。上一步返回 `run_id` 只表示请求已受理。 |
| `POST /api/v1/sessiongraph/sync/cancel` | 建议在查询参数或 JSON 对象中传 `run_id`（也接受 `runId`）。省略时取消当前任务。返回 `{run_id, cancelled}`，空闲时分别为 `null` 和 `false`。 |
| `GET /api/v1/rooms/{id}/messages/{message_id}/work-record` | 按房间消息提取工作记录。 |

`sync` 要求 1–32 个已注册来源，返回 `{run_id, run_seq, started}`。并发请求复用当前任务，此时 `started=false`。`save_setup=false` 只控制配置保存。强制同步部分来源可能移除未选来源的索引记录。

CLI 可重复使用 `--source` 或以逗号分隔。多来源默认发送 `save_setup=false`。`--save-setup` 会先读取 `/setup`，未指定来源时沿用 `enabled_sources`，无可用来源时报错。任务成功才保存选择。`/sync` 只携带 `sources`、`save_setup` 和 `force`，不会传递工作区、会话或节点过滤条件。`/query` 的 `index` 仅面向本机，获得任务的请求等待报告，竞争请求只返回现有任务信息。

取消是协作式的。过期 ID 返回当前任务 ID 和 `cancelled=false`，不会取消新任务。空白 ID、显式 `null` 或请求体与查询参数冲突返回 400。`cancelled=true` 表示首次接受请求。继续查看 `sync-status` 的 `run_seq, syncing, progress, last_error, consecutive_failures`，用 `run_seq` 识别快照顺序，用 `progress.run_id` 对齐 WebSocket 进度事件，等 `syncing=false` 再判断结果。

## 数据目录与来源

非空 `FLOCK_HOME` 优先。Core 使用原值，Desktop 先去除首尾空白，结果为空则回退。使用无首尾空白的绝对路径。下文的 `$FLOCK_HOME` 和 `<flock_home>` 都表示解析后的数据根目录。

- Linux 和 macOS 默认使用 `~/.config/flock`。用户目录依次取 `HOME`、`USERPROFILE`、`HOMEDRIVE` 加 `HOMEPATH`。
- Windows 默认使用 `%USERPROFILE%\.config\flock`。用户目录依次取 `USERPROFILE`、`HOMEDRIVE` 加 `HOMEPATH`、`HOME`。
- 都不可用时，在当前目录下使用 `.config/flock`。

| 路径 | 数据归属 |
| --- | --- |
| `$FLOCK_HOME/sessiongraph.db` | SQLite 检索索引。同目录的 `sessiongraph.json` 保存来源选择，`sessiongraph.db.status.json` 保存索引统计。 |
| `$FLOCK_HOME/flock.db` | Hub 的房间和消息。SessionGraph 只读访问。 |
| `$FLOCK_HOME/federation.json` | 联邦配置。 |
| `$FLOCK_HOME/logs/logs.db`、`logs/update-sync.log` | 数据根目录下的命令日志库与 Desktop 更新记录。独立助手日志见[数据与日志位置](operations-runbook.md#数据与日志位置)。 |
| `$FLOCK_HOME/memory/` | Markdown Vault，含根索引 `MEMORY.md` 和笔记。 |

### 九个适配器与房间指针

Hub 注册九个适配器并保留内置的 `flock_rooms` 指针源。增量索引通过 `source_key` 比较等价路径，保留原始 `source_path`。DSH 和 Antigravity 还比较文件集指纹，包括可选的完整转录文件。Flock 不写 DSH 的 `~/.dsh/sessiongraph/index.db`。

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

### 扫描健康状态

`scan_with_health` 返回 `items`、`health`、`issues` 和 `root`。索引通过 `scan_for_index` 取得扫描结果。只有 `issues` 为空且 `health` 为 `Ok`、`Healthy` 或 `Empty` 才满足 `is_complete()`。仅凭已注册来源的记录未被扫描到，须在同一范围完整扫描后才能判断该记录消失。

| `ScanHealth` | 判读 |
| --- | --- |
| `Ok` | 无问题且发现记录 |
| `Healthy` | 兼容的正常状态 |
| `Empty` | 无问题且零记录，可构成完整空扫描 |
| `Unverified` | 旧接口无法确认完整性，即使返回记录也不能推断删除 |
| `RootMissing` | 未配置根路径或路径不存在 |
| `PermissionDenied` | 读取或遍历权限不足 |
| `SharingViolation` | 文件共享冲突或房间库被锁 |
| `Disconnected` | 网络或存储连接中断、超时等 |
| `MetadataFailed` | 无法取得可靠的文件元数据 |
| `Partial` | 有结果也有问题，或空结果伴随多种问题 |
| `IoError` | 其他 I/O 错误 |

`from_parts` 在零记录且所有问题同类时返回该问题类型。`/discover` 只给出 `available`、`session_count` 等摘要。`progress.per_source[].status` 可显示 `degraded(...)` 和问题摘要。两者均不足以证明扫描完整。检查同步结束时的 `progress.report.failed`、`progress.error` 和 `last_error`，参见[恢复矩阵](operations-runbook.md#安全迁移与扫描诊断)。

**Hub 扫描**　[JobScanner](../crates/flock-hub/src/state.rs#L419-L448) 转发 `scan`、`scan_with_health` 和 `scan_for_index`，并向索引扫描传递已有快照。基础扫描器仍可返回 `Unverified`。引擎会记录降级来源及原因。迁移受阻时，检查 `blocked` 阶段和最终错误，修复来源后重试。

### 隐私与资源限制

索引标题、条目和摘要使用脱敏后的内容。事件和工作记录仍可能回读源文件。

入库、生成摘要和返回证据前剥离 `<private>` 块及其内容。工作记录统一经过 `sanitize_work_record`，所有截断都要保留完整 UTF-8 字符。zstd 解压对跨帧累计输出设上限，超限即停止，回退解码也受相同限制。

## 认证与联邦 ACL

- `auth.token` 供本机 Peer、插件与 MCP 客户端使用。Peer 可调用本机查询接口，由 Hub 按 `node` 代查远端，不能直接调用受保护的联邦协议接口。
- `admin.token` 供 Desktop 与本机管理 CLI 使用。不得写入接入端 MCP 配置或转发给 AI 子进程。
- 两者都受 `Host` 检查约束。即使是获准的非回环 `Host`，也只开放联邦协议、`GET /healthz` 和指定的配对、邀请兑换入口。直接访问 `/api/v1/sessiongraph/*` 返回 `403`。有 `Origin` 时还会检查是否为允许的 Tauri 或回环来源。
- 本机 HTTP 的 Peer 可读状态、配置、进度及常规查询。`event`、`mode=raw`、`index`、发现、同步、取消和扩展的 `memory_*` 等查询需要管理员权限。Vault 与上下文 GET 走普通本机认证，Vault 写路由与维护要求管理员。DSH 暴露操作名不代表 HTTP 授权。
- 联邦接收端只在本机执行已授权查询。工作区、来源与房间隔离见[联邦协议](federation-protocol.md)。

| CLI `--node` 或 HTTP/MCP `node` | 路由行为 |
| --- | --- |
| `local` | 只查本机。 |
| 配对 Hub ID 或前缀 | 定向请求。展开记录时沿用该条结果的 `nodeId`。 |
| 省略节点 | MCP 及 HTTP 的 `query`、`status` 默认查本机。要合并远端检索结果，请显式传 `all`。 |
| `all` | 可联邦的列表检索合并已授权结果。单会话查询优先查本机。检查 `remoteErrors` 了解未返回的节点。 |
| `operation=index` 的目标 | 仅允许本机。指定远端或 `all` 会被拒绝。 |

**联邦边界**　远端检索只返回对端授权的结果。`node` 选择、`shared` 作用域和既有查询权限都不授予远端文件浏览、启动上下文读取、Vault 管理或索引维护权限。

## 从 v4 到 v7

版本保存在 `meta` 表的 `schema_version` 键。旧索引以 `source_path` 读取快照，v7 以 `source_key` 比较路径。缺少摘要表时 `recall` 可回退到条目。Markdown Vault 独立于索引。

| 初始状态 | 普通索引及处置 |
| --- | --- |
| 无索引 | 首次创建 v7。先核实实际路径和访问权限 |
| v3 | `status` 返回 `indexed=false` 和 `needsRebuild=true`。确认原始会话文件可用后，在本机「全局记忆」点击「重建索引」，或运行 `flock sessiongraph index --node local`。重建为 v7 后即可检索 |
| v4、v5、v6 | 支持兼容读取。索引时从来源直接重建 v7，无须逐级升级或先加 `--force` |
| v7 | 默认增量。显式 `--force` 要求重建并重新解析 |
| 高于 v7 | `SESSIONGRAPH_UNSUPPORTED_NEWER`，保留原库，先升级 Flock |
| 低于 v3、缺少版本或版本无法解析 | 读取或加载快照时返回 `SESSIONGRAPH_CORRUPT`，保留证据并核实兼容版本 |
| 锁冲突或切换时版本变化 | `SESSIONGRAPH_BUSY`，释放占用后有限退避重试 |
| v3–v6 迁移时来源降级 | 仅一个来源降级为 `Partial` 且该来源至少成功解析一个会话时，允许带警告继续。其他降级默认返回 `SESSIONGRAPH_IO` 并保留旧库。记录 `incomplete source scan, retaining legacy index` 及各来源原因 |

### 升级与复核

1. 在旧 Hub 停写后，备份一致的 SQLite 快照和 Vault。保留原库和活动伴随文件。新 Hub 可能启动后台索引，先确认使用的数据根目录和来源可用性。
2. 运行 `flock doctor` 和以下状态命令，核实 `indexPath`、`schemaVersion`、`bySource` 与 `/setup` 的 `enabled_sources`。`indexed=false` 也可能表示路径不可读。普通索引未指定来源时，优先使用已初始化且非空的保存选择，否则扫描全部已注册来源。

```sh
flock --json sessiongraph status --node local
```

3. 确认已备份、旧写入器已退出且所有目标来源可读后，执行一次普通索引。

```sh
flock --json sessiongraph index --node local
```

4. 若 `started=false`，核对已有任务的 `run_id` 和范围。等待 `syncing=false`，检查报告的 `failed`、`removed` 和各源计数。遇到阻断先排障。成功后确认版本为 7、历史会话可查且快检通过。

```sh
flock --json sessiongraph status --node local
flock sessiongraph maintenance quick-check
```

**受控重建**　只有确认备份及来源范围后才考虑 `flock --json sessiongraph index --node local --force`。这会重建当前选择。**强制迁移可在来源降级时继续，可能丢失旧记录。** 版本和锁检查仍生效。若旧记录对应的活跃来源扫描不完整且缺少健康诊断，仍会保留旧库并中止。源子集重建可能丢失未选来源的索引行，迁移也无法直接复制旧行。v7 遇到相关来源扫描不完整或解析失败时可保留既有记录。仅用工作区或会话过滤的重建与显式限定来源的重建有不同的保留条件。不要用过滤参数代替备份。

### v7 存储与维护

`observations` 以文本 `id` 为主键，保存 `session_id, source, workspace, obs_type, title, subtitle, narrative, facts_json, concepts_json, files_read_json, files_modified_json, evidence_seq_start, evidence_seq_end, embedder_model_id, embedding_dim, embedding_i8, created_at_ms`。`obs_type` 限 `decision, bugfix, feature, refactor, discovery, change`。

`memory_notes` 也用文本 `id` 主键，字段为 `scope, scope_key, note_type, name, description, body, source_sessions_json, rel_path, etag_sha256, updated_at_ms, archived`。`archived` 为 0 或 1。两张表的增删改触发器维护无正文的 FTS5 表 `observations_fts`、`memory_notes_fts`。查询按 `rowid` 回连原表获取字段，不能把文本主键当作 FTS 行号。

1. 写入前先识别版本。遇到 **`v > 7`** 返回 `SESSIONGRAPH_UNSUPPORTED_NEWER`，保留原库及 `-wal`、`-shm`，严禁重建、降级或覆盖。显式 `force`、自动同步和维护都不能绕过保护。
2. 写连接先设置 `busy_timeout`，再启用 WAL。强制重建在同目录构造新库，确认检查点完成并关闭连接。协调旧库读写后原子替换，确保新库不会接上旧 WAL。无法安全切换就保留原库，不手工删除活动中的伴随文件。
3. 按规范化的 `source_key` 去重，让同一会话的等价路径只索引一次。保留来源和会话身份，避免合并同一数据库里的不同会话。
4. `db_quick_check` 打开已有库，完整检查需要写权限，但以 `query_only=ON` 执行。`vacuum_and_checkpoint` 回收空间。`prune_older_than` 按时间裁剪索引，保留来源和 Vault。

## L1–L4 渐进披露

| 层级 | 操作 | 何时使用 |
| --- | --- | --- |
| L1 | `memory_index` | 先看标识、标题和短摘要，选择候选项。 |
| L2 | `memory_timeline` | 按时间查看摘要分块、意图、结论及文件。 |
| L3 | `memory_details` | 查看索引条目的脱敏片段。 |
| L4 | `memory_evidence` | 仅在需要核实时读取相关的脱敏证据。 |

本机管理员可向 `POST /api/v1/sessiongraph/query` 传 `node=local` 和上表的 `operation`。L1–L2 在摘要缺失时回退到条目。L2–L4 需要 `session_id`。响应包含 `level, total, truncated`，L1–L3 用 `items`，L4 用 `evidence`。L4 仅读索引，含锚点最多 20 条，紧凑 JSON 上限 64 KiB。

L1 带有效查询词时另查 `observations` 和 `memoryNotes`。指定 `kinds`、`file` 或 `has_errors` 会跳过两类独立记录。指定 `session_id` 或 `source` 会跳过笔记。笔记仅返回 `archived=0` 的命中，有 `workspace` 时限该工作区。

`session_page` 支持序号和行 ID 组成的游标。`build_session_start_context` 按会话取近期条目，上限 1,000 UTF-8 字节。Vault 的 `GET /context` 从笔记生成上下文。两者均按每个 UTF-8 字节计一个 token，预算上限为 1,000，属于保守估计。MCP 的 `context` 还把格式化 JSON 的开销算入同一上限。

## Markdown Vault 单一真相源

HTTP 和 MCP 直接读取 `<flock_home>/memory/` 下的 Markdown。**Hub 保存、删除或实际整理笔记后，会自动将 Vault 同步到 SQLite 的 `memory_notes`**。`prune_drafts` 实际删除草稿后也会同步。预演不会写库。

同步按 `vault:v1:<根目录哈希>/<scope>/<scope_key>/<id>` 标识笔记，键统一转为小写。根目录哈希是规范化绝对路径的 SHA-256。`meta` 保存对应的 ETag。普通同步跳过版本未变的笔记，仅删除确认归属本 Vault 且从完整快照中消失或已转为草稿的行。重建的 Markdown 索引也排除草稿。对托管命中，查询在分页前核对当前 Markdown 的身份、草稿标志和 ETag。触发器维护 `memory_notes_fts`，仅索引 `archived=0` 的笔记。

Hub 执行 SessionGraph 索引时也会扫描 Vault，可补录手动编辑。即使 `force` 重建已有 v7 库，也会保留其他 Vault 和非托管笔记。根目录缺失或扫描不完整时，保留已有笔记。扫描后发现文件变化会中止本次写入。

Markdown 先提交，SQLite 同步失败不会撤销已发布的修改。检查 Hub 日志和响应中的 `warnings`（如有），用 `vault list` 核对笔记，排除写锁或文件问题后重新执行本机索引。独立构造的 `VaultStore::new` 不关联数据库。

| 维度 | 取值与用途 |
| --- | --- |
| 作用域 | `global` 全局、`workspace` 工作区、`agent` 单个 Agent、`shared` 共享 |
| 类型 | `user` 用户偏好、`feedback` 纠偏反馈、`project` 项目决定、`reference` 参考资料 |

笔记相对路径为 `global/<type>/<id>.md`、`workspaces/<workspace>/<type>/<id>.md`、`agents/<agent>/<type>/<id>.md` 或 `shared/<type>/<id>.md`。目录名使用单个安全名称。YAML 元数据包含 `scope`、`scope_key`、`memory_type`、`created_at_ms`、`updated_at_ms` 和 `source_refs`。笔记 ETag 按统一换行后的 SHA-256 计算。快照 ETag 覆盖全部笔记版本和根索引。写入使用同一把跨进程 `.vault.lock`。

- **读取**　`MemoryHeader` 只有 `metadata, path, age_days, is_stale, staleness_notice`。单篇版本取完整笔记的 `etag`。新笔记的 `staleness_days` 默认 30，年龄严格超过阈值才标记 `stale`。
- **并发**　读取快照后在写请求的 `If-Match` 中回传 HTTP ETag。该条件可省略，建议始终带上。支持多个候选值。修改或删除已有笔记也可用单篇版本，`*` 仅匹配存在的目标。新建使用快照版本，应用整理计划使用预演版本。遇到 409 或 412，重读并合并后再提交。
- **路径与删除**　工作区可传完整的项目绝对路径，Vault 会将其转换为项目分区名。笔记文件名和目录名仍拒绝绝对路径、路径穿越、越界链接和 Windows 设备名。删除只移除选中的本机笔记并更新 Markdown 索引及对应的 SQLite 记录，不级联删除其他笔记、来源或远端副本。底层返回 `propagates_remote=false`。
- **写入门禁**　`scan_for_secrets` 配合默认 `SecretPolicy::Reject` 拒绝疑似敏感内容。共享笔记还有额外的内容检查。

### 根索引和 Auto-Dream

根索引和分区 `MEMORY.md` 各自最多 **200 行、25,000 UTF-8 字节**（`INDEX_MAX_BYTES = 25_000`）。Hub 引用 Vault 常量，MCP 使用同一存储。任一指标达到上限的 80%（160 行或 20,000 字节）时快照就会预警，doctor 仅在根索引超限时报告容量问题。普通保存跨过上限会返回 413。整理会压紧索引链接，必要时只显示剩余数量，笔记正文不会因此截短。

**先显式传 `dry_run=true`**。省略即执行。预演只在内存中生成计划，不创建目录、锁文件、临时文件或索引。检查 `would_remove`，特别是相同作用域、作用域键、类型及草稿状态下同标题但正文不同的笔记。整理保留最新正文并合并标签，无标题时要求正文完全相同。`prune_stale=true` 另清过期草稿。确认后用预演返回的 `etag` 作为 `If-Match`（CLI 用 `--if-match`，MCP 用 `if_match`），以相同筛选条件传 `dry_run=false`。

预演的 `snapshot_etag` 保留原始快照版本。响应头 `ETag` 和响应体 `etag` 是计划摘要，覆盖快照、筛选及清理参数、`would_remove` 和保留笔记的合并后版本。执行时持锁重算，跨过过期阈值导致计划变化会返回 412，零删除，需重新预演。启用 `prune_stale` 或 `stale_only` 时，带条件执行只接受计划版本。其他整理仍兼容快照条件。省略 `If-Match` 会直接按当前状态执行。

独立 CLI 的保存、删除、迁移、恢复、`consolidate` 和 `conflicts` 对默认 Vault 使用已有的 `<flock_home>/sessiongraph.db`，不会自动建库。自定义 Vault 需用 `--sessiongraph-db` 指定已有库。整理后若提示跳过同步，请指定同一 `--memory-dir` 和关联库，重新预演、确认并执行，即可刷新全文索引。

### 从本机历史学习

在桌面端打开 **Markdown 记忆库 → 从历史会话学习**。选择 SessionGraph 索引中的完整工作区路径，再填写接收笔记的 Vault 分区名。两者需要分别指定，避免同名目录自动合并。发布后，使用这个分区名请求启动上下文。

开启[记忆精炼](memory-models.md#精炼建议)的 `learn` 后，HTTP 预览还可将候选文本发给选定的模型或同伴。返回的 `refiner` 只包含建议，审批仍以本机候选和预览版本为准。

预览按需在本机运行。它从完全匹配该路径的最近 100 个符合条件的会话中，每个取最后 256 条索引记录，最多检查 500 条未截断的短用户消息。排除房间、带父会话标识的记录和标记为子代理、插件或合成的会话。只识别明确的中英文表达，例如「我偏好简洁的中文回复」「项目决定采用 SQLite」「以后统一用 pnpm」。会漏掉改写和隐含语义，请逐条核对。相同建议在同一会话只计一次，优先显示支持会话多的建议。候选只在内存中生成，不写草稿或检索表。

Grok 的 `subagents` 日志不参与学习。Antigravity 的 `USER_INPUT` 仅接受 `USER_EXPLICIT` 或缺少 `source` 的旧记录。未补全的截断消息会标记为 `clipped`。升级前的 Antigravity 会话在下次常规索引时重新解析，此前不参与学习。

预览会跳过可识别的引用、临时要求和含糊的推迟语句。有具体触发条件的长期要求仍可入选，例如「以后如果修改接口，必须同步文档」。单独发送「撤回上一条」或 `Scratch that.` 只撤回同一会话紧邻的上一条用户证据，不能删除已发布的笔记。

遇到同一分区可能相关的已发布规则时，先核对原文、来源和过期状态。复核提示覆盖部分包管理器、数据库、回复语言选择和措辞相同的正反指令，限 320 字以内的单行规则，排除草稿和参考资料。提示可能有误，也可能漏掉其他措辞。你可以选择以下操作。

- **下一条建议** 暂时跳过。**忽略这条建议** 保留旧规则，只在 Vault 根目录的隐藏文件 `.dismissed-*.json` 保存去重指纹。新会话提供相同证据时会重新提示。
- **保留旧规则并发布** 新增工作区笔记，两条规则都可被召回。每次发布都会在 Markdown 的 `source_refs` 留下来源、会话 ID 和序号。
- 选择一条或多条旧规则，核对后 **确认替换**。系统在同一次条件写入中发布新规则并将选中原文归档到本机，保留未选中的笔记。要撤销替换，先在 **复核冲突与归档** 恢复原文，再确认是否归档新规则。恢复本身会保留新规则。

独立 CLI 默认预览并返回 JSON。以下以 `/dev/repo` 和分区 `repo` 为例。

```sh
flock-memory learn --source-workspace /dev/repo --workspace repo
```

审核后，在相同命令后追加 `--approve <候选ID> --if-match <预览etag>` 或 `--dismiss <候选ID> --if-match <预览etag>`。替换时在审批命令后追加 `--replace <旧笔记ID>`，多条可重复传入。每次操作后使用最新响应的版本。若收到 412，请重新预览。

本机管理员接口为 `POST /api/v1/sessiongraph/learning`。请求字段为 `source_workspace`、`workspace` 和 `action`（`preview`、`approve`、`dismiss`、`replace`）。除预览外还要求候选 `id` 和单个预览 `If-Match`，缺失版本返回 428。仅 `replace` 需要 `replace_ids`，数组非空且不得重复，所有 ID 都须来自该候选的 `related[topic]`，不相关的目标返回 409。响应含 `etag, scanned, truncated, candidates, related, published, replaced, warnings`。可用候选的可选 `topic` 查找旧笔记及 `source_refs`。没有对应组时没有匹配的旧规则。`replaced` 列出此次归档的 ID。

候选的 `startup` 估算该条单独新增后，无关键词、无 Agent 的默认策略 REST/CLI 工作区上下文会完整显示（`full`）、截断（`partial`）或省略（`omitted`）。预测时仍保留旧笔记。MCP 另计 JSON 开销。学习操作仅提供给管理员和独立 CLI，MCP 仍只提供原有动作。

### 小预算启动与冲突复核

默认查询仍按字面子串匹配。工作区上下文开启 `adaptive=true` 后，完整查询词「安装依赖」或「包管理器」、「数据库」、「回复语言」及对应英文 `install dependencies`、`package manager`、`database`、`reply language` 也能找到同分区未过期的对应规则。例如 `flock-memory context --workspace repo --adaptive --query 安装依赖 --json` 可找到「以后统一用 pnpm」。过期笔记仍沿用原有字面匹配行为。返回正文只证明该条进入了上下文，模型是否遵循需要另行验证。

默认按全局、工作区、Agent、共享的顺序选取笔记。显式传 `adaptive=true` 或 CLI 的 `--adaptive` 后，只有篇数或字节预算不足时才调整顺序。先筛掉草稿、其他分区和不匹配的笔记，再优先选择本工作区未过期的项目决定与纠偏。单篇可完整容纳的优先，同一优先级保留原顺序。MCP 在限制篇数前按格式化 JSON 检查单篇能否装下，计入转义、ID、计数器和截断标志。例如 `limit=1` 时，如果新决定放不下而旧纠偏能完整显示，自适应模式会选纠偏。仅因篇数限制略过其他笔记也会返回 `truncated=true`。极小预算仍可能截断或省略正文。

```sh
flock-memory learn --source-workspace /dev/repo --workspace repo --max-tokens 256
flock-memory context --workspace repo --max-tokens 256 --adaptive --json
flock sessiongraph context --workspace repo --budget-tokens 256 --adaptive
```

学习请求的 `max_tokens` 可选，默认和上限为 1,000。桌面预览和接口的 `startup`、`adaptive_startup` 分别模拟单条发布后在该预算下的默认和自适应 REST/CLI 结果。审批或忽略时沿用预览预算和最新版本。预览不会改变下次启动的策略。

学习预览为两种顺序各计算一次累计字节数。每次预览都会逐文件重读当前分区的归档。进程内最多保留上次扫描的 2,048 项指纹，只有路径、分区和原文都未变的文件才能复用解析结果。预览不写缓存文件。MCP 的 JSON 开销可能使实际召回结果与 REST/CLI 预测不同。

桌面端打开 **复核冲突与归档** 或运行 `flock-memory conflicts --workspace repo`。比对同一分区内同类型、同非空标题的异文，以及上述可能相关的已发布规则。核对后追加 `--archive <笔记ID> --if-match <报告etag>` 归档一条，或 `--restore <归档条目的etag> --if-match <报告etag>` 恢复。管理员接口 `POST /api/v1/sessiongraph/conflicts` 接收 `workspace` 和 `action`。预览用 `preview`，归档用 `archive` 和 `id`，恢复用 `restore` 和 `revision`。写入必须带单个最新报告的 `If-Match`，缺失返回 428，过期返回 412，ID 被占用返回 409。

本机归档在 Vault 的 `.archive/` 下保留原文，未加密，按笔记同等保护。归档不进入启动上下文、Markdown 索引和全文检索。恢复成功后移出归档。原有整理命令仍保留最新正文，执行时会备份被合并的已发布工作区异文。归档不涵盖普通删除、清理草稿和其他作用域。

桌面按每页 10 条显示归档，翻页会清除待确认的选择。复用同一 ID 的多个版本可按更新时间、正文和版本摘要区分。恢复只移出所选版本，其余版本保留。两次写入之间须使用上次响应或重新比对得到的报告版本。复核接口拒绝通配符和版本列表。普通笔记写入的条件语义不变。

## HTTP、CLI 与 MCP

| 本机 HTTP 接口 | 作用 | 对应的 `flock sessiongraph` 子命令 |
| --- | --- | --- |
| `GET /api/v1/sessiongraph/vault-search` | 查已发布笔记，`history=true` 附单独的历史证据 | 独立 CLI 的 `flock-memory search` |
| `GET /api/v1/sessiongraph/vault` | 读取 `MemoryVaultSnapshot` | `vault list` |
| `POST /api/v1/sessiongraph/vault` | 新建或更新笔记 | `vault save` |
| `DELETE /api/v1/sessiongraph/vault/{id}` | 非级联删除一条笔记 | `vault delete <id>` |
| `POST /api/v1/sessiongraph/vault/consolidate` | 整理或预演 | `vault consolidate` |
| `GET /api/v1/sessiongraph/context` | 按工作区生成启动上下文 | `context --workspace <name>` |
| `POST /api/v1/sessiongraph/maintenance` | 快检、回收空间或按时间裁剪 | `maintenance quick-check`、`maintenance vacuum`、`maintenance prune` |

向量模型、索引回填与精炼预览使用单独的 [`/api/v1/memory` 接口](memory-models.md#rest-api)。检索仍走 `vault-search`，响应的 `retrieval` 和每条笔记的 `score_breakdown` 可用于检查本次查询是否使用了向量。

### HTTP 请求与返回值

下表省略 `/api/v1/sessiongraph` 前缀。成功返回 200。GET 用查询参数，POST 用 JSON。字段大小写以实际序列化为准。

```text
MemoryVaultSnapshot { notes, total, etag, indexLines, indexBytes, staleness_days, stale, memory_md, warnings }
MemoryVaultSaveResponse { note, etag, indexLines, indexBytes, memory_md, warnings }
VaultNote { id, scope, type, title, content, workspace, agent, tags, draft, updated_at, staleness_days, stale, etag }
ConsolidateReport { etag, snapshot_etag?, memory_md, would_remove, dry_run, scanned, duplicates, merged, removed, stale_removed, index_lines, index_bytes, warnings }
```

| 请求 | 参数和结果 |
| --- | --- |
| `GET /vault-search` | 必填 `query`，可传 `workspace, agent, limit, history`。启用 `history=true` 时需提供不含末尾分隔符的完整工作区绝对路径。返回 `{kind, retrieval, total, notes, truncated, history?}`。历史证据仅按工作区筛选。 |
| `GET /vault` | `id, scope, type, workspace, agent, query, stale_only, staleness_days, offset, limit` 均可选。`limit` 默认及最大 200。返回快照，`total` 为分页前匹配数，`stale` 表示匹配项中有过期笔记。筛选不缩小根索引或快照 ETag 的范围。 |
| `POST /vault` | 必填 `scope, type, content`，别名 `kind, body`。可传 `id, title, workspace, agent, tags, draft, staleness_days`。命名作用域仅传对应名称。无 `id` 时自动生成。返回 `MemoryVaultSaveResponse`。 |
| `DELETE /vault/{id}` | 同名时传 `scope` 及对应的 `workspace` 或 `agent`。返回 `{deleted, id, etag}`。上述三个端点的 HTTP ETag 和顶层 `etag` 都表示响应时的快照。 |
| `POST /vault/consolidate` | 支持 `id, scope, kind`（或 `type`）、`workspace, agent, query, stale_only, staleness_days, dry_run, prune_stale`。返回 `ConsolidateReport`，响应头 `ETag` 和响应体 `etag` 在预演时携带计划版本，执行后携带新快照版本。预演时 `removed`、`stale_removed` 均为 0，计划见 `would_remove`。 |
| `GET /context` | `workspace, agent, query, limit, max_tokens, adaptive`。选择非草稿的全局、共享及匹配名称的笔记。默认及最大 200 篇，文本预算最多 1,000 UTF-8 字节。返回 `{context, note_ids, tokens, truncated}`。 |
| `POST /maintenance` | 必填 `action`，可传 `days, max_mb, dry_run`。返回 `{ok, status, details, warnings, action, days, max_mb, dry_run}`。即使 HTTP 200 也要检查 `ok`。 |

`quick_check`、`vacuum`、`prune` 的数据库预演仅检查文件及 SQLite 文件头，不打开 SQLite。`prune` 默认保留 30 天，保留 Vault 和源文件。只有独立的 `prune_drafts` 按年龄或 `max_mb` 目标删除草稿。`dry_run` 默认 `false`。

Vault 的 `MemoryError` 返回 `{status, error}`。400 表示参数、路径、元数据或共享内容检查失败，404 表示目标不存在，409 表示歧义、路径冲突或并发变化，412 表示版本不匹配，413 表示请求或索引超限，422 表示命中敏感内容门禁，500 表示 I/O 或内部故障。权限不足返回 403。查询和维护的不同错误格式见[运维手册](operations-runbook.md)。

### CLI 与 MCP 动作

在 `flock sessiongraph` 后使用 `vault list --type project`、`vault consolidate --scope global --dry-run` 或 `context --workspace repo --budget-tokens 500`。`vault save --type project --title "迁移" --content "先升级 Hub"` 支持改用 `--file` 或标准输入。删除前先核对 `vault delete <id> --scope global` 所指笔记。查询和同步选项包括 `--has-errors=false` 和 `--save-setup`。

`flock_memory` 必填 `action`，共 9 个动作。历史查询转给 `flock_sessiongraph`，支持 `query, session_id, workspace, source, node, since, until, limit, offset, max_snippet_chars` 和相应窗口参数。`index` 的 `vault` 和 `combined` 模式以及后五项操作使用本机 Vault。

| `action` | 语义 |
| --- | --- |
| `index` | 只读。默认 `mode=cards` 调 `recall`，`mode=search` 查条目。`mode=vault` 查已发布笔记，`mode=combined` 另附精确工作区路径的历史卡片。 |
| `timeline` | 调 `timeline`，可按时间和来源筛选。 |
| `details` | 调 `session`。传 `session_id`，`around_seq` 优先于 `seq`。支持 `start_seq, end_seq, before_seq, window_turns, fold_tools, max_chars`。 |
| `evidence` | 调 `event`。传 `session_id, seq`，可加 `window_before, window_after`。 |
| `context` | 先排除草稿并应用作用域和检索条件，再限制篇数。可选 `adaptive`。`max_tokens` 为 2–1,000，含格式化 JSON 的字节开销。通常返回 `context, noteIds, tokens, truncated`，极小预算可能只剩 `{}`。 |
| `vault_list` | 使用列表筛选和分页参数，增加 `hasMore, nextOffset`。 |
| `vault_save` | 必填 `type` 和非空 `content`，其他笔记参数同 HTTP。 |
| `vault_delete` | 必填 `id`。与保存一样默认 `scope=global`，命名作用域必须提供对应名称。 |
| `vault_consolidate` | 使用整理参数。预演时 `removed, stale_removed` 置零，计划看 `would_remove`。额外提供 `indexLines, indexBytes`。 |

条件写入传 `if_match`。MCP 的 404、409、412、413 分别映射 `MEMORY_NOT_FOUND`、`MEMORY_CONFLICT`、`MEMORY_ETAG_MISMATCH`、`MEMORY_INDEX_LIMIT`。400 和 422 映射 `SESSIONGRAPH_INVALID_REQUEST`，其他内部失败可返回通用 MCP 错误。

## `flock doctor` 六项只读体检

依次检查 `sessiongraph_db`（可读性）、`sessiongraph_quick_check`（完整性）、`sessiongraph_wal`（超过 64 MiB）、`sessiongraph_schema`（偏离 7）、`memory_index`（根索引超过 200 行或 25,000 字节）和 `sessiongraph_sync`（估计距离上次同步超过 24 小时）。缺少 `sqlite3` 时两项 SQL 检查以警告跳过，其他检查继续。时间可能来自文件修改时间。判读和处置见[运维手册](operations-runbook.md)。

## English

[Federation protocol](federation-protocol.md#english) · [Operations runbook](operations-runbook.md#english) · [Memory models and search](memory-models.md#english)

SessionGraph retrieves past decisions across harnesses. Start with a compact card and open the session or event for detail. Flock Memory v2 stores durable notes in a Markdown Vault and uses a schema 7 SQLite index for history.

| Task | Starting point |
| --- | --- |
| Revisit a decision | Open a `recall` card in `session` and expand an `event` by sequence number. |
| Read and write durable notes | HTTP Vault, CLI `sessiongraph vault` or MCP `flock_memory` |
| Inspect storage | `flock doctor` and `flock sessiongraph maintenance quick-check` |

> **Upgrade warning**　`v0.4.0-beta.6` reads schemas 4–7 and writes v7 only. Stop older Hub writers and back up a consistent database and the Vault before upgrading. Isolate the new database if rolling back. Review [scan health](#scan-health) for selected sources before migration.

### Look up local history

Start the Hub and specify `--node local` to keep queries on this machine. Use `--json` to retain the identifiers and sequence numbers needed for follow-up requests.

```sh
flock sessiongraph --op status --node local
flock --json sessiongraph "database migration" --op recall --node local
flock --json sessiongraph "database migration" --mode cards --has-errors --node local
```

1. Pick a `recall` card and keep its `nodeId`, `sessionId`, `startSeq` and `endSeq`. The default `search` operation delegates to `recall` in `mode=cards`.
2. Read a `session` window using `--node`, `--session` and either `--around-seq` or both `--start-seq` and `--end-seq`. The default folds large tool payloads and sets `max_chars` to 10,000 characters.
3. To verify a folded entry, pass its `eventSeq` as `seq` to `event` (`--seq` on the CLI). Check the date and workspace before relying on an earlier conclusion.

#### CLI, HTTP and MCP

Ordinary queries and an `index` with zero or one specified source default to `POST /api/v1/sessiongraph/query`. The CLI supports `flock sessiongraph [query] --op <operation>` and operation subcommands. An `index` with multiple sources or `--save-setup` uses `POST /api/v1/sessiongraph/sync`. The Hub MCP tool `flock_sessiongraph` and HTTP queries accept `operation`, `node`, `source` and `workspace`. The MCP arguments for the second example are `{"operation":"recall","query":"database migration","node":"local"}`.

| 10 `flock_sessiongraph` operations | Purpose |
| --- | --- |
| `search`, `recall` | Search entries using Chinese bigrams and BM25, or retrieve digest cards with optional local vector ranking. |
| `session`, `event`, `trace` | Read a session window, expand an event or trace related activity. |
| `timeline`, `workspaces`, `touched` | Find history by time, workspace or file. |
| `status`, `index` | Inspect status or write the index. `index` changes the database. |

#### The 28 MCP and DSH query fields

The Hub MCP tool and [DSH plugin](../adapters/dsh-plugin-flock/src/tools.ts) share the 10 `flock_sessiongraph` operations above and 28 fields below. DSH posts the supplied fields to HTTP. Both schemas disallow additional properties. Routing defaults, validation and permissions differ.

| Purpose | Fields | Usage |
| --- | --- | --- |
| Select a query | `operation`, `mode`, `query`, `node` | Defaults to `search`. Use `mode=cards` for `recall`. The default node is `local`. |
| Filter | `source`, `workspace`, `since`, `until`, `kinds`, `has_errors`, `file` | Inclusive Unix milliseconds in ascending order. The last two filter recall cards. |
| Page and clip | `limit`, `offset`, `dedupe_by_session`, `max_snippet_chars` | MCP accepts 1–200 rows. The offset starts at 0. Snippets take 1–280 UTF-16 units for search or characters for recall. |
| Session | `session_id`, `around_seq`, `start_seq`, `end_seq`, `before_seq`, `window_turns`, `fold_tools`, `max_chars` | `session`, `event` and `trace` require a session ID. Ranges are inclusive, `before_seq` exclusive. Windows span 0–20 turns per side, default 4. |
| Evidence | `seq`, `window_before`, `window_after`, `depth` | `event` requires a nonnegative `seq`. Use 0–20 entries per side and 1–64 levels for tracing. |
| Rebuild | `force` | Only for local `index`, defaults to `false`. |

Use canonical `source` values from the adapters table below. MCP also maps `codex→chatgpt`, `cc→claude`, `codebuddy_cn→codebuddy`, `zc→zcode`, `qodercli→qoder`, `kimi-code→kimi` and `agy→antigravity`. Choose `kinds` from `user`, `assistant`, `tool`, `tool_result`, `title` and `session_link`. Omit the filter to include all kinds. MCP rejects an empty list.

HTTP limits `query` text to 4,096 bytes and 48 tokens, `kinds` to 32 items and `limit` to 1–200. HTTP also accepts `sources` in place of `source`. Only `index` accepts multiple distinct sources. The DSH schema describes `max_chars=0` as unlimited, but HTTP and MCP both enforce 1–200,000 characters (`1..=200000`).

#### Sync and status

| Other HTTP endpoints | Purpose |
| --- | --- |
| `GET /api/v1/sessiongraph/status` | Read status. Use `?node=local` for this Hub only. |
| `GET /api/v1/sessiongraph/setup`, `GET /api/v1/sessiongraph/discover` | Inspect saved sources and sync state, or discover available sources. |
| `POST /api/v1/sessiongraph/sync` | Start an asynchronous sync. Include at least one registered source in `sources`. Defaults are `force=false` and `save_setup=true`. Use `save_setup=false` for a one-off sync. |
| `GET /api/v1/sessiongraph/sync-status` | Check `syncing` and `progress`. A `run_id` from the sync request only confirms acceptance. |
| `POST /api/v1/sessiongraph/sync/cancel` | Pass `run_id` (alias `runId`) in the query or a JSON object to target a run. Omitting it targets the current run. Returns `{run_id, cancelled}`, respectively `null` and `false` when idle. |
| `GET /api/v1/rooms/{id}/messages/{message_id}/work-record` | Retrieve a work record for a room message. |

Pass 1–32 registered sources to `sync`. The response contains `{run_id, run_seq, started}`. A concurrent request returns the active run with `started=false`. For a one-off sync, `save_setup=false` leaves the saved selection unchanged. A forced sync of selected sources can remove index rows for unselected sources.

Repeat `--source` or separate names with commas. For multiple sources the CLI sends `save_setup=false` by default. With `--save-setup` it first reads `/setup`, reusing `enabled_sources` if no sources were specified and failing if none are available. The selection is saved on success. The `/sync` body carries only `sources`, `save_setup` and `force`. Workspace, session and node filters are omitted. An `index` via `/query` targets the local Hub. The initiating request waits for a report. Contenders receive the active run's metadata only.

Cancellation is cooperative. A stale ID returns the active run ID and `cancelled=false` without affecting that run. Blank IDs, explicit JSON `null` IDs and conflicting query and body IDs return 400. `cancelled=true` acknowledges the first cancellation request. Inspect `run_seq, syncing, progress, last_error, consecutive_failures` on `sync-status`. Order snapshots by `run_seq`, match WebSocket progress events by `progress.run_id` and wait for `syncing=false` before evaluating the outcome.

### Paths and sources

A nonempty `FLOCK_HOME` takes precedence. Core uses the value verbatim. Desktop trims surrounding whitespace and falls back to the default for a blank value. Use an absolute path without surrounding whitespace. Both `$FLOCK_HOME` and `<flock_home>` below denote the resolved root.

- Linux and macOS default to `~/.config/flock`. Home lookup tries `HOME`, `USERPROFILE`, then `HOMEDRIVE` plus `HOMEPATH`.
- Windows defaults to `%USERPROFILE%\.config\flock`. Home lookup tries `USERPROFILE`, `HOMEDRIVE` plus `HOMEPATH`, then `HOME`.
- If all lookups fail, the root is `.config/flock` under the current directory.

| Path | Contents |
| --- | --- |
| `$FLOCK_HOME/sessiongraph.db` | SQLite search index. Its siblings `sessiongraph.json` and `sessiongraph.db.status.json` hold source selection and index statistics respectively. |
| `$FLOCK_HOME/flock.db` | Hub rooms and messages. SessionGraph opens it read-only. |
| `$FLOCK_HOME/federation.json` | Federation configuration. |
| `$FLOCK_HOME/logs/logs.db`, `logs/update-sync.log` | Command log database and Desktop update log under the data root. For the independent helper log see [data and log locations](operations-runbook.md#data-and-log-locations). |
| `$FLOCK_HOME/memory/` | The v2 Markdown Vault, including its root index `MEMORY.md`. |

#### Nine adapters and one pointer source

The Hub registers nine adapters and the built-in `flock_rooms` scanner. Incremental indexing compares normalized `source_key` values and retains the original `source_path`. DSH and Antigravity also compare file-set fingerprints, including the optional full transcript. Flock leaves DSH's `~/.dsh/sessiongraph/index.db` untouched.

| Peer `peer_id` | Query `source` | Read-only input |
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

#### Scan health

`scan_with_health` returns `items`, `health`, `issues` and `root`. Indexing calls `scan_for_index`. A scan satisfies `is_complete()` only with no `issues` and a health value of `Ok`, `Healthy` or `Empty`. For registered sources, treating an unseen record as deleted requires a complete scan in the same scope.

| `ScanHealth` | Interpretation |
| --- | --- |
| `Ok` | Items found without issues |
| `Healthy` | Compatible healthy state |
| `Empty` | No issues or items. Can establish a complete empty scan |
| `Unverified` | Legacy scanner cannot confirm completeness, even with items |
| `RootMissing` | Unconfigured root or missing path |
| `PermissionDenied` | Insufficient read or traversal permissions |
| `SharingViolation` | Conflicting file access or locked room database |
| `Disconnected` | Network or storage connection lost or timed out |
| `MetadataFailed` | Reliable file metadata unavailable |
| `Partial` | Items with issues, or no items and mixed issue types |
| `IoError` | Other I/O failure |

With no items and a single issue type, `from_parts` returns that type. The `/discover` summary includes `available` and `session_count`. `progress.per_source[].status` can include `degraded(...)` and a short diagnostic. Neither proves scan completeness. Check `progress.report.failed`, `progress.error` and `last_error` at completion. See the [recovery matrix](operations-runbook.md#safe-migration-and-scan-diagnostics).

**Hub scanning**　[JobScanner](../crates/flock-hub/src/state.rs#L419-L448) forwards `scan`, `scan_with_health` and `scan_for_index`, passing the previous snapshot to the index scan when available. An underlying scanner can still report `Unverified`. The engine records degraded sources and their causes. If migration stops, check the `blocked` phase and final error, restore the affected sources and retry.

#### Privacy and resource limits

Indexing redacts titles, entries and digests. Events and work records can still read source files.

SessionGraph strips `<private>` blocks and their contents before indexing, summarizing or returning evidence. Work records go through `sanitize_work_record`. All truncation respects UTF-8 boundaries. Multi-frame zstd decoding enforces a cumulative output limit even on the fallback path.

### Authentication and federation ACL

- Local peers, plugins and MCP clients use `auth.token`. They can ask the local Hub to query a remote via `node`. They cannot call protected federation routes directly.
- Desktop and local management clients use `admin.token`. Keep it out of harness MCP configuration and AI subprocesses.
- Both roles are subject to `Host` checks. Even an allowed non-loopback `Host` is limited to federation protocol routes, `GET /healthz` and specific pairing or invitation redemption endpoints. Direct requests to `/api/v1/sessiongraph/*` return `403` for non-loopback hosts. An `Origin` header must match an allowed loopback or Tauri origin.
- Local HTTP peers can read status, setup, progress and regular queries. Admin access is required for `event`, `mode=raw`, `index`, discovery, sync, cancellation and extended queries such as `memory_*`. Vault and context GETs use normal local authentication. Vault writes and maintenance require admin access. DSH's schema alone grants no HTTP permissions.
- The receiving Hub executes authorized queries locally. See the [federation protocol](federation-protocol.md#english) for scopes, source filters and room isolation.

| CLI `--node` or HTTP/MCP `node` | Routing |
| --- | --- |
| `local` | This Hub only. |
| Paired Hub ID or prefix | Target that Hub. Reuse the selected result's `nodeId` when opening it. |
| Omitted | MCP and the HTTP `query` and `status` endpoints default to this Hub. Pass `all` to include authorized remote results. |
| `all` | Federated list queries combine authorized results. Single-session queries try local first. Inspect `remoteErrors`. |
| Target for `operation=index` | Local only. The Hub rejects remote targets and `all`. |

Federation limits remote retrieval to authorized results. Selecting `node` or `shared`, or holding search permission, grants no access to browse remote files, read remote startup context, manage a remote Vault or run remote maintenance.

### From v4 to v7

The `meta` table stores `schema_version`. Snapshots read `source_path` on older schemas. Version 7 compares paths by `source_key`. Without digest tables, `recall` can fall back to entries. The Markdown Vault is independent of the index.

| Initial state | Ordinary indexing and response |
| --- | --- |
| No index | Create v7. Confirm the path and access first |
| v3 | `status` returns `indexed=false` and `needsRebuild=true`. Check that the original sessions are available, then choose **Re-index** in Global Memory on this computer or run `flock sessiongraph index --node local`. Search resumes after the v7 rebuild |
| v4, v5, v6 | Compatible reads. Indexing attempts a direct rebuild from sources into v7. No intermediate upgrades or initial `--force` required |
| v7 | Incremental by default. Explicit `--force` requests a rebuild and reparsing |
| Above v7 | `SESSIONGRAPH_UNSUPPORTED_NEWER`. Preserve the database and upgrade Flock first |
| Below v3, missing or malformed version | `SESSIONGRAPH_CORRUPT` on read or snapshot load. Preserve evidence and check compatibility |
| Lock conflict or version change during replacement | `SESSIONGRAPH_BUSY`. Release locks and retry with bounded backoff |
| Degraded sources during v3–v6 migration | If the only degraded source is `Partial` and at least one of its sessions parsed successfully, proceed with a warning. Other degradation defaults to `SESSIONGRAPH_IO` and retains the old index. Record `incomplete source scan, retaining legacy index` and the reasons for each source |

#### Upgrade and verify

1. Quiesce older Hub writers. Back up a consistent SQLite snapshot and the Vault. Preserve the original database and live sidecars. A new Hub can schedule background indexing, so check the root and source availability first.
2. Run `flock doctor` and the status command below. Check `indexPath`, `schemaVersion`, `bySource` and `enabled_sources` from `/setup`. An unreadable path can also yield `indexed=false`. With no explicit sources, ordinary indexing uses an initialized nonempty saved selection, otherwise all registered sources.

```sh
flock --json sessiongraph status --node local
```

3. Once backups are complete, older writers have stopped and all intended sources are readable, run a single ordinary index.

```sh
flock --json sessiongraph index --node local
```

4. For `started=false` check the active run's `run_id` and scope. Wait for `syncing=false`. Inspect `failed`, `removed` and per-source counts. Resolve blockers before proceeding. On success verify schema 7, known sessions and integrity.

```sh
flock --json sessiongraph status --node local
flock sessiongraph maintenance quick-check
```

**Controlled rebuild**　Consider `flock --json sessiongraph index --node local --force` only after checking backups and scope. It rebuilds the current selection. **Forced migration can proceed despite diagnosed source degradation and lose existing rows.** Version and lock checks still apply. An incomplete scan of an active source with legacy rows and no health diagnostics still blocks migration and preserves the old index. A source subset can drop unselected index rows. Migration cannot copy legacy rows directly. Version 7 can retain existing records on incomplete scans of relevant sources or parse failures. A workspace or session filter alone has different preservation rules from an explicit source selection. Always back up first.

#### v7 storage and maintenance

`observations` has a text primary key `id` plus `session_id, source, workspace, obs_type, title, subtitle, narrative, facts_json, concepts_json, files_read_json, files_modified_json, evidence_seq_start, evidence_seq_end, embedder_model_id, embedding_dim, embedding_i8, created_at_ms`. Allowed `obs_type` values are `decision, bugfix, feature, refactor, discovery, change`.

`memory_notes` has a text primary key `id` plus `scope, scope_key, note_type, name, description, body, source_sessions_json, rel_path, etag_sha256, updated_at_ms, archived`. The `archived` flag is 0 or 1. Insert, update and delete triggers maintain the contentless FTS5 tables `observations_fts` and `memory_notes_fts`. Join each hit back to its base table by SQLite `rowid`. Text IDs are separate identifiers.

1. Check the version before writing. For **`v > 7`**, return `SESSIONGRAPH_UNSUPPORTED_NEWER` and preserve the database, `-wal` and `-shm`. Never rebuild, downgrade or overwrite it, even during `force`, automatic sync or maintenance.
2. Set `busy_timeout` before enabling WAL. Build a replacement in the same directory, verify checkpoint completion and close it. Coordinate access to the old database before atomic replacement so the new database never picks up the old WAL. If the swap is unsafe, keep the original. Never manually remove live sidecars.
3. Deduplicate equivalent paths for the same session using a normalized `source_key`. Preserve source and session identity so sessions sharing one database stay distinct.
4. `db_quick_check` needs write access to an existing database for complete checks and runs with `query_only=ON`. `vacuum_and_checkpoint` reclaims space and handles WAL. `prune_older_than` trims index rows by age while retaining source history and Vault notes.

### L1–L4 progressive disclosure

| Level | Operation | When to use it |
| --- | --- | --- |
| L1 | `memory_index` | Pick candidates by ID, title and short summary. |
| L2 | `memory_timeline` | Inspect chronological chunks, intent, conclusions and files. |
| L3 | `memory_details` | Read redacted entry snippets. |
| L4 | `memory_evidence` | Retrieve redacted evidence only when verification requires it. |

Local admins can pass these names as `operation` with `node=local` to `POST /api/v1/sessiongraph/query`. L1–L2 fall back to entries if digests are missing. L2–L4 require `session_id`. Results include `level, total, truncated` and either `items` (L1–L3) or `evidence` (L4). L4 reads the index only, up to 20 entries including the anchor and 64 KiB of compact JSON.

With a usable query, L1 also searches `observations` and `memoryNotes`. Specifying `kinds`, `file` or `has_errors` skips both sets of standalone records. Specifying `session_id` or `source` skips notes. Only hits with `archived=0` qualify, restricted to the named `workspace` if provided.

`session_page` supports composite sequence and row ID cursors. `build_session_start_context` selects recent entries by session within 1,000 UTF-8 bytes. Vault `GET /context` draws from notes. Both use a conservative estimate of one token per UTF-8 byte, capped at 1,000. MCP `context` also charges the formatted JSON envelope against that cap.

### Markdown Vault

HTTP and MCP read Markdown directly from `<flock_home>/memory/`. **The Hub automatically syncs the Vault to SQLite `memory_notes` after a save, deletion or applied consolidation.** `prune_drafts` also syncs after removing drafts. Previews leave the database untouched.

Each note has a lowercase key `vault:v1:<root-hash>/<scope>/<scope_key>/<id>`. The root hash is the SHA-256 of the canonical Vault path. The `meta` table tracks each owned ETag. Ordinary sync skips unchanged notes and removes only rows owned by this Vault that disappeared from a complete snapshot or became drafts. Rebuilt Markdown indexes also omit drafts. Managed search hits must match the current published Markdown identity and ETag before pagination. Triggers maintain `memory_notes_fts` for notes with `archived=0`.

Hub SessionGraph indexing also scans the Vault and picks up manual edits. Even a `force` rebuild of a v7 index preserves other Vaults and unmanaged notes. A missing root or incomplete scan preserves existing notes. A detected change between scan and publication aborts the write.

Markdown commits first. If SQLite sync fails, the published edit stands. Check Hub logs and response `warnings` where available, verify the note with `vault list`, resolve any lock or file issue and repeat local indexing. A standalone `VaultStore::new` has no database attached.

| Dimension | Values |
| --- | --- |
| Scope | `global`, `workspace`, `agent` or `shared` |
| Type | `user` for user preferences, `feedback` for corrections, `project` for project decisions, `reference` for reference material |

Notes live under `global/<type>/<id>.md`, `workspaces/<workspace>/<type>/<id>.md`, `agents/<agent>/<type>/<id>.md` or `shared/<type>/<id>.md`. Each name must be a safe path component. YAML frontmatter includes `scope`, `scope_key`, `memory_type`, `created_at_ms`, `updated_at_ms` and `source_refs`. Writers share the cross-process `.vault.lock`. A note ETag hashes newline-normalized text with SHA-256. A snapshot ETag covers all note revisions and the root index.

- **Review**　`MemoryHeader` contains only `metadata, path, age_days, is_stale, staleness_notice`. Read the full note for its `etag`. For new notes, `staleness_days` defaults to 30. Age must exceed the threshold to set `stale`.
- **Concurrency**　Send the HTTP snapshot ETag in the optional `If-Match` header on each write. Multiple candidates are accepted. For updates and deletes, the existing note ETag also works. `*` matches an existing target only. Use a snapshot for creation and the preview ETag for consolidation. On 409 or 412, reload and reconcile before retrying.
- **Paths and deletion**　The Vault converts an absolute workspace path to a project partition. Note filenames and directory names still reject traversal, escaping links, absolute paths and Windows device names. Deleting a local note updates the Markdown indexes and corresponding SQLite row and leaves other notes, source files and remote copies alone. The engine returns `propagates_remote=false`.
- **Write gate**　`scan_for_secrets` and the default `SecretPolicy::Reject` reject suspected sensitive content. Shared notes have an additional content check.

#### Root index and Auto-Dream

Root and scoped `MEMORY.md` indexes each allow **200 lines and 25,000 UTF-8 bytes** (`INDEX_MAX_BYTES = 25_000`). The Hub imports Vault constants and MCP uses the same store. Snapshot warnings start at 80% of either limit (160 lines or 20,000 bytes). Doctor reports capacity only above the root limit. Ordinary saves crossing a limit return 413. Compact indexes group links and may summarize overflow as a count while preserving note bodies.

**Set `dry_run=true` explicitly. Omission applies the changes.** A preview creates no directory, lock file, temporary file or index. Inspect `would_remove`. Within the same scope, scope key, type and draft state, matching titles can have different bodies. Consolidation keeps the newest body and merges tags. Untitled notes must have identical bodies. `prune_stale=true` also drops stale drafts. Apply a reviewed plan with the same filters, `dry_run=false` and the preview's `etag` in `If-Match` (`--if-match` in the CLI, `if_match` in MCP).

A preview keeps the original snapshot in `snapshot_etag`. Its `ETag` header and `etag` field cover that snapshot, the filters and pruning options, `would_remove` and the retained revisions after merging. Apply recomputes the plan under lock. If a draft expires and changes the plan, the server returns 412 without deleting anything. Preview again before retrying. Conditional writes with `prune_stale` or `stale_only` require the plan ETag. Other consolidations still accept a snapshot ETag. Omitting `If-Match` applies the current plan unconditionally.

Standalone save, delete, migration, recovery, `consolidate` and `conflicts` use an existing `<flock_home>/sessiongraph.db` for the default Vault and never create a database. For a custom Vault, specify an existing `--sessiongraph-db`. If consolidation reports skipped sync, preview again with the same `--memory-dir` and its associated database, then review and apply to refresh full-text search.

#### Learn from local history

Open **Markdown Memory Vault → Learn from history**. Choose the exact local SessionGraph workspace path and a separate Vault workspace name. The standalone command `flock-memory learn --source-workspace /dev/repo --workspace repo` previews suggestions as JSON. After review, append `--approve <id> --if-match <etag>` or `--dismiss <id> --if-match <etag>`. Use the latest response version for each decision. A 412 requires a fresh preview.

With `learn` enabled in the [Memory Refiner](memory-models.md#refiner-previews), HTTP previews can also send candidate text to the selected model or peer. The optional `refiner` field contains suggestions only. Approval still uses the local candidates and preview version.

Learning excludes Grok `subagents` logs. Antigravity `USER_INPUT` accepts `USER_EXPLICIT` and legacy records without `source`. Unresolved truncations are marked `clipped`. Older Antigravity sessions are excluded until the next ordinary index reparses them.

The on-demand scan takes the last 256 entries per session from up to 100 recent eligible local sessions and checks up to 500 short, unclipped user turns. It recognizes explicit English and Chinese preferences, corrections and project decisions using text patterns. It counts each supporting session once. Suggestions remain in memory until review. Skipping leaves a suggestion pending. Dismissal stores only fingerprints in a hidden `.dismissed-*.json` file and allows new supporting sessions to reopen the suggestion. Approval creates a workspace note with evidence in `source_refs`. Review contradictory notes manually.

The scan skips recognizable quotes, temporary instructions and vague deferrals. A concrete conditional rule such as “If you change the API, always update the docs” can still qualify. A separate “Scratch that.” or “撤回上一条” withdraws only the immediately preceding user turn in that session. It cannot remove a published note.

Check related rules, their sources and stale flags before publishing. The comparison covers some package manager, database and reply language choices, plus similar positive and negative instructions. It checks single-line workspace rules up to 320 characters and excludes drafts and references. These text patterns can miss matches or suggest unrelated notes.

- **Keep existing and publish** allows both versions into context. **Dismiss suggestion** leaves the old rules active.
- Select the old rules to archive and **Confirm replacement**, or append `--replace <old-id>` to the CLI approval command once per selected ID. Publication and archiving share one conditional write. Unselected rules stay active. To undo, restore the old revision in **Review conflicts and archives**, then review whether to archive the new rule. Restoration keeps the new rule active.

The local admin endpoint `POST /api/v1/sessiongraph/learning` takes `source_workspace`, `workspace` and `action` (`preview`, `approve`, `dismiss`, `replace`). Decisions also require the candidate `id` and a single preview ETag in `If-Match` (428 if missing). The response includes `etag, scanned, truncated, candidates, related, published, replaced, warnings`. Look up the candidate's optional `topic` in `related` to see any prior rules and their `source_refs`. Only `replace` takes `replace_ids`, a required nonempty array of distinct IDs from that group. Unrelated targets return 409. The response lists archived IDs in `replaced`.

Each candidate's `startup` predicts `full`, `partial` or `omitted` for the default unfiltered REST/CLI workspace context without an agent, assuming one addition with existing rules retained. MCP budgets its JSON envelope separately and exposes no learning actions.

#### Small startup budgets and conflict review

Default queries still use literal substrings. For workspace context with `adaptive=true`, the whole query labels `install dependencies` / `安装依赖`, `package manager` / `包管理器`, `database` / `数据库` and `reply language` / `回复语言` can also match fresh workspace rules on that topic. For example, `flock-memory context --workspace repo --adaptive --query "install dependencies" --json` can retrieve “以后统一用 pnpm”. Stale notes retain the original literal matching behavior. Seeing the rule in context confirms recall. Model adherence requires separate evaluation.

Use `flock-memory context --workspace repo --max-tokens 256 --adaptive`, `flock sessiongraph context --workspace repo --budget-tokens 256 --adaptive`, or set `adaptive=true` for REST or MCP context. The default order remains global, workspace, agent, shared. After filtering, a count or byte shortage gives priority to fresh workspace project and feedback notes, favoring individually fitting notes and preserving order within each priority. Before applying the count limit, MCP checks each note against the formatted JSON budget including escapes, IDs, counters and the truncation flag. With `limit=1`, adaptive mode can select a complete older correction if the newer decision would be cut short. Skipping other notes due to the count limit alone sets `truncated=true`. Tiny budgets can still omit text.

Learning accepts optional `max_tokens` (default and maximum 1,000) or `--max-tokens`. The desktop preview and the fields `startup` and `adaptive_startup` compare the two REST/CLI policies for one approval at that budget. Keep the same budget and the latest ETag for each decision. Previewing does not change startup settings.

Learning computes cumulative byte counts once per order. Every preview rereads the workspace archive one file at a time. The process keeps up to 2,048 fingerprint entries from the previous scan and reuses a match only when the path, workspace and contents are unchanged. Previews write no cache files. MCP's JSON overhead can produce different results from the REST/CLI forecast.

Open **Review conflicts and archives** or run `flock-memory conflicts --workspace repo` to compare published workspace notes with different bodies. Groups include notes sharing a type and nonempty trimmed title, plus possibly related rules as described above. Append `--archive <note-id> --if-match <report-etag>` or `--restore <archived-note-etag> --if-match <report-etag>` after review. Local administrators can POST `workspace` and `action` to `/api/v1/sessiongraph/conflicts`. Use `preview`, `archive` with `id`, or `restore` with `revision`. Both writes require a single current report ETag in `If-Match`. Missing and stale versions return 428 and 412. An occupied ID returns 409.

Protect the local `.archive/` directory like the Vault itself. It stores the original bytes in plaintext outside startup, Markdown and full-text indexes. Successful restoration consumes the archived revision. Existing consolidation still retains the newest body and now backs up divergent published workspace notes it merges away. Ordinary deletion, draft pruning and other scopes are outside this archive.

Desktop shows ten archived revisions per page and clears pending confirmations when you change pages. For reused IDs, compare update times, text and revision digests. Restoring one revision leaves the others in the archive. Use the latest report ETag from the response or a new preview for the next write. Review endpoints reject wildcard and multiple ETags. Ordinary note writes retain their existing precondition rules.

### HTTP, CLI and MCP

| Local HTTP endpoint | Purpose | Subcommand after `flock sessiongraph` |
| --- | --- | --- |
| `GET /api/v1/sessiongraph/vault-search` | Search published notes with optional separate evidence via `history=true` | Standalone `flock-memory search` |
| `GET /api/v1/sessiongraph/vault` | Read a `MemoryVaultSnapshot` | `vault list` |
| `POST /api/v1/sessiongraph/vault` | Create or update a note | `vault save` |
| `DELETE /api/v1/sessiongraph/vault/{id}` | Delete one note without cascading | `vault delete <id>` |
| `POST /api/v1/sessiongraph/vault/consolidate` | Plan or apply consolidation | `vault consolidate` |
| `GET /api/v1/sessiongraph/context` | Build workspace startup context | `context --workspace <name>` |
| `POST /api/v1/sessiongraph/maintenance` | Check, reclaim space or prune by age | `maintenance quick-check`, `maintenance vacuum`, `maintenance prune` |

Use the [`/api/v1/memory` routes](memory-models.md#rest-api) for model configuration, indexing jobs and Refiner previews. Search still uses `vault-search`. Inspect `retrieval` and each note’s `score_breakdown` to see how vectors contributed.

#### HTTP requests and responses

Paths below omit `/api/v1/sessiongraph`. Success returns 200. GET uses query parameters and POST uses JSON. Field names below preserve wire casing.

```text
MemoryVaultSnapshot { notes, total, etag, indexLines, indexBytes, staleness_days, stale, memory_md, warnings }
MemoryVaultSaveResponse { note, etag, indexLines, indexBytes, memory_md, warnings }
VaultNote { id, scope, type, title, content, workspace, agent, tags, draft, updated_at, staleness_days, stale, etag }
ConsolidateReport { etag, snapshot_etag?, memory_md, would_remove, dry_run, scanned, duplicates, merged, removed, stale_removed, index_lines, index_bytes, warnings }
```

| Request | Parameters and result |
| --- | --- |
| `GET /vault-search` | Requires `query`. Optional `workspace, agent, limit, history`. For `history=true`, supply an absolute workspace path without a trailing separator. Returns `{kind, retrieval, total, notes, truncated, history?}`. History is scoped by workspace only. |
| `GET /vault` | Optional `id, scope, type, workspace, agent, query, stale_only, staleness_days, offset, limit`. The default and maximum `limit` are 200. Returns a snapshot with pre-pagination `total` and `stale` if any match is stale. Filters leave the root index and snapshot ETag global. |
| `POST /vault` | Requires `scope, type, content`. Aliases include `kind, body`. Optional `id, title, workspace, agent, tags, draft, staleness_days`. Supply the matching name only for a named scope. Omitting `id` generates one. Returns `MemoryVaultSaveResponse`. |
| `DELETE /vault/{id}` | Disambiguate with `scope` and the corresponding `workspace` or `agent`. Returns `{deleted, id, etag}`. These three endpoints return the resulting snapshot version in both the HTTP ETag and top-level `etag`. |
| `POST /vault/consolidate` | Accepts `id, scope, kind` (or `type`), `workspace, agent, query, stale_only, staleness_days, dry_run, prune_stale`. Returns `ConsolidateReport` with the plan version on preview and the new snapshot version on apply in the `ETag` header and `etag` field. Previews report zero for `removed` and `stale_removed`. Inspect `would_remove` for the plan. |
| `GET /context` | `workspace, agent, query, limit, max_tokens, adaptive`. Includes published global, shared and matching named notes. Defaults to at most 200 notes and 1,000 UTF-8 bytes of text, both hard caps. Returns `{context, note_ids, tokens, truncated}`. |
| `POST /maintenance` | Requires `action`. Optional `days, max_mb, dry_run`. Returns `{ok, status, details, warnings, action, days, max_mb, dry_run}`. Inspect `ok` even on HTTP 200. |

Database previews for `quick_check`, `vacuum` and `prune` check files and the SQLite header without opening SQLite. `prune` defaults to 30 days and preserves Vault and source files. Only `prune_drafts` removes drafts by age or `max_mb`. The default for `dry_run` is `false`.

Vault `MemoryError` returns `{status, error}`. Expect 400 for parameters, paths, metadata or the extra shared content check, 404 for a missing target, 409 for ambiguity, path conflicts or concurrent changes, 412 for version mismatch, 413 for oversized requests or indexes, 422 for suspected sensitive content and 500 for I/O or internal failures. Insufficient privileges return 403. See [operations](operations-runbook.md#english) for query and maintenance errors.

#### CLI and MCP actions

After `flock sessiongraph`, use `vault list --type project`, `vault consolidate --scope global --dry-run` or `context --workspace repo --budget-tokens 500`. The command `vault save --type project --title "Migration" --content "Upgrade the Hub first"` also accepts `--file` or stdin. Check the target before `vault delete <id> --scope global`. Query and sync options include `--has-errors=false` and `--save-setup`.

`flock_memory` requires one of 9 values for `action`. History actions call `flock_sessiongraph` with applicable `query, session_id, workspace, source, node, since, until, limit, offset, max_snippet_chars` and window fields. The `vault` and `combined` index modes and the last five actions use the local Vault. See the [local retrieval and import guide](memory-reliability.md) and [evaluation](memory-evaluation.md).

| `action` | Semantics |
| --- | --- |
| `index` | Read only. Default `mode=cards` calls `recall`. `mode=search` looks for entries. `mode=vault` searches published notes. `mode=combined` also returns history cards for an exact absolute workspace path. |
| `timeline` | Calls `timeline` with optional time and source filters. |
| `details` | Calls `session` with `session_id`. `around_seq` takes priority over `seq`. Supports `start_seq, end_seq, before_seq, window_turns, fold_tools, max_chars`. |
| `evidence` | Calls `event` with `session_id, seq` and optional `window_before, window_after`. |
| `context` | Filters drafts, scopes and query before limiting the count. Supports optional `adaptive`. The `max_tokens` range is 2–1,000 bytes including pretty JSON. Normally returns `context, noteIds, tokens, truncated`. Very small budgets can yield `{}`. |
| `vault_list` | List filters and pagination, plus `hasMore, nextOffset` on output. |
| `vault_save` | Requires `type` and nonempty `content`. Other note fields follow HTTP. |
| `vault_delete` | Requires `id`. Both save and delete default to `scope=global` and require the matching name for named scopes. |
| `vault_consolidate` | Uses consolidation options. Previews zero `removed, stale_removed`. Inspect `would_remove` for the plan. Also returns `indexLines, indexBytes`. |

Use `if_match` for conditional writes. MCP maps 404, 409, 412 and 413 to `MEMORY_NOT_FOUND`, `MEMORY_CONFLICT`, `MEMORY_ETAG_MISMATCH` and `MEMORY_INDEX_LIMIT` respectively. Both 400 and 422 map to `SESSIONGRAPH_INVALID_REQUEST`. Other failures can surface as internal MCP errors.

### Six read-only `flock doctor` checks

In order, these are `sessiongraph_db` (readability), `sessiongraph_quick_check` (integrity), `sessiongraph_wal` (over 64 MiB), `sessiongraph_schema` (differs from 7), `memory_index` (root over 200 lines or 25,000 bytes) and `sessiongraph_sync` (estimated age over 24 hours). Without `sqlite3` both SQL probes are skipped with warnings. File modification times can supply the age estimate. See the [operations runbook](operations-runbook.md#english) for interpretation and recovery.

## 源码入口 / Source map

- [路径 / Paths](../crates/flock-core/src/paths.rs) · [同步请求 / Sync DTO](../crates/flock-core/src/wire.rs) · [联邦权限 / Scopes](../crates/flock-core/src/federation.rs)
- [索引引擎 / Engine](../crates/flock-sessiongraph/src/lib.rs) · [写入与版本 / Writer and schema](../crates/flock-sessiongraph/src/write.rs) · [检索 / Queries](../crates/flock-sessiongraph/src/query.rs) · [房间指针 / Room pointers](../crates/flock-sessiongraph/src/flock_rooms.rs)
- [脱敏 / Redaction](../crates/flock-sessiongraph/src/redact.rs) · [解压 / Decoding](../crates/flock-sessiongraph/src/decode.rs) · [工作记录 / Work records](../crates/flock-sessiongraph/src/work_record.rs)
- [扫描器注册 / Scanner registration](../crates/flock-hub/src/state.rs) · [HTTP 路由 / Routes](../crates/flock-hub/src/lib.rs) · [MCP](../crates/flock-hub/src/mcp.rs) · [认证 / Auth](../crates/flock-hub/src/auth.rs) · [跨机路由 / Federation](../crates/flock-hub/src/federation.rs)
- [CLI](../crates/flock-cli/src/main.rs) · [安装体检 / Installer checks](../crates/flock-installer/src/doctor.rs)
- [Vault](../crates/flock-sessiongraph/src/vault.rs) · [Memory v2 HTTP](../crates/flock-hub/src/memory_v2.rs) · [查询与同步 / Query and sync](../crates/flock-hub/src/routes.rs) · [进度 / Progress](../crates/flock-hub/src/ws.rs)
