# Flock 运维与排障手册

[English](#english) · [会话与 Vault 接口](sessiongraph.md) · [联邦协议](federation-protocol.md) · [发布签名](release-signing.md)

适用于基于 `bf6bb4a` 的加固分支。先记录 Desktop、CLI 和 Hub 版本、失败时间、操作阶段及实际数据根目录。本文用 `<flock_home>` 表示非空 `FLOCK_HOME` 指定的目录，默认是用户目录下的 `.config/flock`。诊断材料先在本机保存，分享前移除敏感内容、个人路径和会话正文。

| 现象 | 第一项检查 |
| --- | --- |
| Windows 更新后仍报失败 | 对照 [更新阶段与日志](#windows-更新) 检查三个退出码。 |
| 历史缺失或索引过大 | 先运行 [六项体检](#六项只读体检)，再决定是否维护。 |
| 有历史但查不到某个接入端 | 对照[适配器清单](#适配器只读排查)核实来源、路径和锁。 |
| 只有跨机查询缺结果 | 比较 `node=local` 和目标节点的结果，按[联邦协议](federation-protocol.md)检查授权与 `remoteErrors`。 |

## Windows 更新

### 看不到 beta 版本

Desktop 优先使用本次调用的 `channel`，未传时读取 `FLOCK_UPDATE_CHANNEL`。检查和安装应使用同一通道。

| 选择 | 候选版本 |
| --- | --- |
| `all`、`beta`、`prerelease` | 进入 `All` 通道，正式版与预发布版都参与比较。 |
| 省略、空值或 `auto` | 当前已是 SemVer 预发布版时选 `All`，否则选 `Stable`。 |
| `stable` 或无法识别的值 | 排除预发布标记和预发布版本号。 |

所有通道都排除草稿。`All` 先请求发布列表（`per_page=15`），在返回的有效候选中取最高 SemVer。无可用结果时回退到 latest API，API 失败还可能走网页回退。回退结果可能看不到 beta。只有更高版本且平台、资产名和同一发布标签的 `SHA256SUMS.txt` 匹配时才继续安装。缺少清单、条目无效或摘要不符时停止，重新核实发布包。

### Authenticode 三态

先读已装 Desktop 的状态，再查安装包。`Get-FlockAuthenticodeState` 要求 `Valid` 同时满足 Authenticode 类型、存在时间戳证书、签名证书及非空发布者 Subject。仅明确返回 `NotSigned` 才算未签名。其余情况和读取异常均归 `Invalid`。

| 已装 Desktop | 安装包与安装后的 Desktop、捆绑 CLI 必须满足 |
| --- | --- |
| `Valid` | 三者都为 `Valid`，发布者 Subject 与原 Desktop 区分大小写完全一致。 |
| `NotSigned` | 各自可为 `Valid` 或 `NotSigned`。任何 `Invalid` 都会阻止继续。 |
| `Invalid` | 停止。检查签名、时间戳及发布来源，勿通过更换通道绕过检查。 |

未签名兼容路径取决于原应用状态，和选择 beta 通道相互独立。优先使用可核验的签名发布包。后台助手在启动 NSIS 前以只读方式持有安装包，复算 SHA-256 并复查签名。安装后也要先验证两个可执行文件，才会运行 CLI 或启动 Desktop。

### 日志和验收

1. 查看 `<flock_home>/logs/update-sync.log`，按失败时间找阶段、安装器退出码和 `flock apply all` 输出。主日志无法写入时，按更新提示定位独立的系统临时目录日志，通常为 `%TEMP%\flock-update-helper-*.log`。它捕获助手的 stdout 和 stderr，放在安装暂存目录之外。若助手尚未启动，可能只有前置验证错误。
2. 保留 `<flock_home>/windows-update.pending` 和它指向的 `windows-update-*.result`。启动时读取结果，归档到 `windows-update.last` 后清除标记。读取或归档失败时先检查目录权限和占用。不要手删标记、代换结果或同时再发起更新。
3. 只有 `phase=complete` 且 `helper=0, installer=0, cli=0` 才算本次静默安装完成。CLI 同步失败时仍可能重新打开 Desktop。核对启动后的版本和 `flock doctor`，保留失败报告再处理残留问题。

| 阶段或提示 | 检查与处置 |
| --- | --- |
| `digest`、`publisher`、`installed_publisher` | 核对同标签摘要和上表签名状态。发布者不符即停止。 |
| `process`、`installer` | 保存工作后退出目标安装实例，核对目录和锁，再检查 NSIS `/S` 的实际退出码。不要按进程名批量结束。 |
| `installed_files`、`cli`、`relaunch` | 核对安装目录的 Desktop，以及根目录或 `resources` 内的 `flock.exe`。按日志定位适配器失败。`apply all` 会修改配置，先复核影响。 |
| `log`、`pending_result_missing`、`incomplete` | 检查两个日志位置和结果文件的可写性与时间。保留原件，观察下次启动读取结果。 |
| 中文乱码 | 用 UTF-8 重新打开日志。验证脚本、助手和安装钩子都尝试用无 BOM 的 UTF-8 控制台输出。主日志按 UTF-8 追加。PowerShell 5.1 的原生命令 stderr 也会被收集，以退出码和阶段共同判断。 |

### NSIS 覆盖安装与占用

模板先执行 `CheckIfAppIsRunning`，安装使用 `SetOverwrite on`。钩子通过 PowerShell 调用 `stop-flock-installed-cli.ps1`。以下模式由安装器选择，排查时无需手动执行脚本。

| 模式 | 操作 |
| --- | --- |
| `-Mode PreInstall` | 对安装目录和 `resources` 中的 `flock.exe` 及根目录的 `flock-desktop.exe` 先改名再处理占用。 |
| `-Mode PreUninstall` | 同样处理两处 CLI，Desktop 由卸载模板处理。 |
| `-Mode PostInstall` | 尝试清理旧备份后退出。失败写入安装详情，前两种钩子失败则中止。 |

每个文件在原目录内原子改名为 `.flock-old-<guid>.exe`。若中途改名失败，会尝试恢复已移动的文件。脚本拒绝跟随 `resources` 重解析点。只对已取得句柄、映像完整路径匹配目标名或备份名的进程对象执行 `Stop-Process -InputObject`，跳过无法确认的同名进程。

备份无法立即删除时，脚本尝试 `MoveFileExW(path, null, 4)` 登记重启删除。登记可能因权限不足失败，后续钩子还会尝试清理。保存工作后安排重启，确认新程序可运行和残留是否消失。不要手动清空安装目录。

## 六项只读体检

先运行以下只读检查。第二条需要本机 Hub。`flock doctor` 还会检查其他安装项，此处只列会话记忆部分。

```sh
flock doctor
flock sessiongraph --op status --node local
```

| 检查名 | 结果解读 |
| --- | --- |
| `sessiongraph_db` | 优先 `sessiongraph.db`。主库及其 WAL 均不存在且有旧目录时检查 `sessiongraph/index.db`。检查普通文件和读取权限。无旧目录时缺库可作为初装状态通过。 |
| `sessiongraph_quick_check` | 外部 `sqlite3 -readonly -batch -noheader` 执行 `PRAGMA quick_check`，应只返回 `ok`。异常先保留库和伴随文件。 |
| `sessiongraph_wal` | 对应的 `-wal` 大于 64 MiB 才触发体积告警，缺失可正常。不是普通文件或无法检查也会告警。 |
| `sessiongraph_schema` | 读取 `meta` 的 `schema_version`。小于 7 提示迁移，大于 7 先更新程序。解析失败时不要推断版本。 |
| `memory_index` | 根 `memory/MEMORY.md` 超过 200 行或 25,000 字节告警，刚好等于上限可通过。缺失允许。Hub 快照在任一上限的 80% 就预警。先预演整理，核对 `would_remove`。 |
| `sessiongraph_sync` | 估计同步间隔超过 24 小时（`24h`）才告警。无时间线索显示未知。优先读 `sessiongraph/` 下同步状态 JSON 的时间字段，回退到状态文件修改时间，再无状态文件时取主库、旧库及相应 WAL 的最新修改时间。 |

库不可读时两项 SQL 检查跳过。库可读而找不到 `sqlite3` 时，这两项返回警告（`ok=false`）并跳过，其他四项继续。可将 `FLOCK_SQLITE3` 指向已有的可执行文件后复查。Hub 原生维护不依赖该程序。同步时间只作估计，另看 `GET /api/v1/sessiongraph/sync-status` 的 `progress` 与 `last_error` 确认是否成功。

## 维护和恢复

**先辨版本和占用。** `SESSIONGRAPH_UNSUPPORTED_NEWER` 要求保留原库、`-wal` 和 `-shm`，升级到兼容版本。`SESSIONGRAPH_BUSY` 时等待活动事务和同步结束，关闭持锁的查看器，然后有限退避重试。两者都禁止直接重建、降级、删伴随文件或用 `force` 绕过。

在维护窗口先停止其他写入并备份一致快照。核实使用的是目标 Hub 的 `sessiongraph.db`，尤其当 doctor 选到了旧库时。以下是按需选择的操作，**不要依次无条件执行**。

| CLI | 用途与复核 |
| --- | --- |
| `flock sessiongraph maintenance quick-check` | Hub 使用原生 SQLite，先校验版本，再以 `query_only=ON` 完整快检。需要已有库的写访问权限。检查失败先保留副本和错误。 |
| `flock sessiongraph maintenance vacuum` | WAL 超过 64 MiB 时先释放长读事务并确认可用空间。对 v7 库执行 checkpoint、VACUUM、checkpoint。完成后复查体积和完整性。 |
| `flock sessiongraph maintenance prune` | 确认保留期限后才执行，默认 30 天。删除 `last_at` 早于截止时间的会话及关联行，并清理独立过期的观察记录。保留工作区、笔记及来源。压缩失败时裁剪可能已提交，先核对计数。 |

管理员可向 `POST /api/v1/sessiongraph/maintenance` 发送 `{"action":"prune","days":30,"dry_run":true}`。数据库预演只检查文件和 SQLite 头，不能预测删除量或证明版本兼容。检查响应 `ok, status, details, warnings`。`missing, invalid, busy, unsupported_newer, failed` 都需要处理，即使 HTTP 返回 200。

`prune_drafts` 是独立的 Vault 操作。按 `days`（默认 30）清理达到年龄的草稿。指定 `max_mb` 后，为满足总容量还可能删除更年轻的草稿，从最旧的开始。已发布笔记会保留，仍超限时返回 `over_budget`。先预演并备份。整理根索引可先运行 `flock sessiongraph vault consolidate --dry-run`，参见 [Vault 整理规则](sessiongraph.md)。

**笔记搜索结果过旧**　Hub 会在发布 Markdown 后自动同步 `memory_notes`，实际删除草稿时也会同步。先用 `flock sessiongraph vault list` 确认磁盘内容。若日志或响应提示 SQLite 同步失败，请检查写锁、目录可读性和笔记格式，修复后重新执行本机 SessionGraph 索引，再用原查询复核。无需重复提交已保存的笔记。

## 错误码速查

`flock_sessiongraph` 的 MCP 错误数据含 `code, category, http_status, retryable`。下表状态取自 MCP 映射。HTTP 的 `SessionGraphFailure` 响应含 `code, error, retryable`，其他错误可能只返回 `error`。MCP 将无效参数映射为 `-32602`。Vault 的 409、412 等按[接口契约](sessiongraph.md)解释。

| `code` | 状态 | 可重试 | 处置 |
| --- | --- | --- | --- |
| `SESSIONGRAPH_INVALID_REQUEST` | 400 | 否 | 校验操作、参数范围、时间顺序和来源名称。 |
| `SESSIONGRAPH_NOT_FOUND` | 404 | 否 | 确认节点、完整会话 ID、事件序号和索引覆盖。 |
| `SESSIONGRAPH_PERMISSION_DENIED` | 403 | 否 | 核对本机角色和对端范围，不放宽过滤条件。 |
| `SESSIONGRAPH_TIMEOUT` | 408 | 是 | 缩小查询范围，只重试超时节点。 |
| `SESSIONGRAPH_UNAVAILABLE` | 503 | 是 | 核对 Hub 在线状态和传输，再退避重试。 |
| `SESSIONGRAPH_BUSY` | 503 | 是 | 先释放持锁者，保留数据库和 WAL。 |
| `SESSIONGRAPH_UNSUPPORTED_NEWER` | 409 | 否 | 停止写入并更新客户端与 Hub。 |
| `SESSIONGRAPH_CORRUPT` | 500 | 否 | 保存一致副本，确认版本和快检结果，再评估从原始会话恢复索引。 |
| `SESSIONGRAPH_IO` | 500 | 否 | 检查路径、磁盘空间、权限及挂载状态。 |

## 适配器只读排查

先从 `GET /api/v1/sessiongraph/setup` 看已选来源，管理员可用 `GET /api/v1/sessiongraph/discover` 查看发现结果。再检查 `progress.per_source` 和错误。发现、解析和写入索引是不同阶段。用只读方式核对源文件，等待写入方完成当前记录或释放锁。不要修改来源数据库、合并或删除其 WAL，或用空扫描结果强制重建。

| 接入端与 `source` | 缺失或不完整时检查 |
| --- | --- |
| DSH · `dsh` | 每个会话优先最高版本的 `session.v<N>.jsonl.zstd`，兼容 `session.jsonl.zstd`。检查帧是否完整。共享解码器默认累计输出上限 64 MiB。不要维护 DSH 自己的索引。 |
| Antigravity · `antigravity` | 检查三个应用根的 `brain`、`transcript.jsonl`、可选 `transcript_full.jsonl` 和 `conversation_summaries.db`。只有标题时先核实转录是否已落盘。 |
| ZCode · `zcode` | `cli/db/db.sqlite` 在私有快照中读取。确认数据库和活动 WAL 可读且稳定。`#` 后的会话 ID 用于区分同库记录。 |
| Qoder · `qoder` | 同时检查 Qoder 和 Qoder CN 的 `projects`，递归有深度限制。确保目标文件为 JSONL。 |
| Kimi · `kimi` | 对照 `session_index.jsonl` 和 `state.json` 找 `agents/main/wire.jsonl` 或 `wire.jsonl`。旧版另查 `context.jsonl`。 |
| Grok · `grok` | 优先检查 `projects/*/agent-transcripts`，再看 Cursor 的工作区和全局 `state.vscdb`。区分主会话与子会话。 |
| CodeBuddy · `codebuddy` | 核对项目 JSONL 和只读 `codebuddy.db` 快照。`codebuddy_cn` 是 Peer 标识，检索用 `codebuddy`。 |
| Codex · `chatgpt` | 同查 `sessions` 和 `archived_sessions` 中的 `rollout-*.jsonl`、`rollout-*.jsonl.zst`。`session_index.jsonl` 用于补标题。 |
| Claude · `claude` | 查 `projects` 下的 JSONL。Windows 的 WSL 探测依赖运行中的发行版及探测条件。 |

修复可读性后再做增量同步，核对目标会话能否从卡片展开到所需证据。`flock_rooms` 只保存指针，排查消息正文要检查 `flock.db` 和访问权限。

## English

[Session and Vault APIs](sessiongraph.md#english) · [Federation protocol](federation-protocol.md#english) · [Release signing](release-signing.md)

For the hardening branch based on `bf6bb4a`, record the Desktop, CLI and Hub versions, failure time, phase and actual data directory. Here `<flock_home>` means a nonempty `FLOCK_HOME` override or the default `.config/flock` under the user's home directory. Keep diagnostics local and remove sensitive content, personal paths and transcripts before sharing.

| Symptom | Start here |
| --- | --- |
| Windows update reports failure after launch | Check all three exit codes in [Windows updates](#windows-updates). |
| Missing history or growing index | Run the [six checks](#six-read-only-checks) before maintenance. |
| One source missing | Check [adapter inputs](#read-only-adapter-checks) and locks. |
| Only remote results are missing | Compare `node=local` with a targeted request. Check grants and `remoteErrors` in the [federation protocol](federation-protocol.md#english). |

### Windows updates

#### Missing a beta

Desktop uses the explicit `channel` first, otherwise `FLOCK_UPDATE_CHANNEL`. Use the same channel for checking and installing.

| Selection | Eligible releases |
| --- | --- |
| `all`, `beta`, `prerelease` | `All` considers both stable releases and prereleases. |
| Omitted, blank or `auto` | `All` for a current SemVer prerelease, otherwise `Stable`. |
| `stable` or unrecognized | Exclude releases marked as prereleases and prerelease version tags. |

All channels exclude drafts. `All` first requests the release list (`per_page=15`) and chooses the highest eligible SemVer returned. It falls back to the latest API when needed, with a web fallback on API failure. Fallback results may miss a beta. Installation requires a newer matching platform asset and `SHA256SUMS.txt` from the same tag. Stop on a missing manifest, invalid entry or incorrect digest and recheck the release.

#### Authenticode decisions

Check the installed Desktop first. `Get-FlockAuthenticodeState` requires valid status, Authenticode type, a timestamp certificate, a signer certificate and a nonblank publisher Subject for `Valid`. Only explicit `NotSigned` counts as unsigned. All other states and read exceptions become `Invalid`.

| Installed Desktop | Required for the installer, replacement Desktop and bundled CLI |
| --- | --- |
| `Valid` | All three must be `Valid` with an exact case-sensitive match to the original publisher Subject. |
| `NotSigned` | Each may be `Valid` or `NotSigned`. Any `Invalid` stops the update. |
| `Invalid` | Stop and check signatures, timestamps and release origin. Switching channels cannot bypass this gate. |

Unsigned compatibility depends on the installed app independently of the release channel. Prefer a verifiable signed release. Before starting NSIS, the helper holds the installer open read-only, recomputes SHA-256 and rechecks signatures. It verifies both installed executables before running the CLI or Desktop.

#### Logs and completion

1. Inspect `<flock_home>/logs/update-sync.log` around the failure for the phase, installer exit code and `flock apply all` output. If the primary log fails, use the independent helper path in the update message, typically `%TEMP%\flock-update-helper-*.log`. It captures stdout and stderr outside the staging directory. An early verification failure can occur before this log exists.
2. Preserve `<flock_home>/windows-update.pending` and the named `windows-update-*.result`. Startup reads and archives the result as `windows-update.last` before clearing the marker. If reading or archiving fails, check permissions and open handles. Avoid clearing markers, substituting old results or starting a second update.
3. Require `phase=complete` and `helper=0, installer=0, cli=0`. Desktop can reopen after a failed CLI sync. Verify the running version and `flock doctor` and retain the report for follow-up.

| Phase or symptom | Response |
| --- | --- |
| `digest`, `publisher`, `installed_publisher` | Check the same-tag digest and signature matrix. Stop on publisher mismatch. |
| `process`, `installer` | Save work and exit the target installation. Check its directory, locks and the actual NSIS `/S` exit code. Never stop all processes by name. |
| `installed_files`, `cli`, `relaunch` | Verify Desktop and `flock.exe` in the installation root or `resources`. Identify the failing adapter in the log. Review the effects of `apply all` before changing configuration. |
| `log`, `pending_result_missing`, `incomplete` | Check timestamps and permissions for both log locations and the result file. Preserve the originals for startup and diagnosis. |
| Garbled text | Reopen logs as UTF-8. Verification, helper and hook scripts attempt UTF-8 console output without a BOM. The primary log appends in UTF-8. PowerShell 5.1 also captures native stderr. Check the exit code and phase together. |

#### NSIS in-place replacement

The template runs `CheckIfAppIsRunning` before the hooks and uses `SetOverwrite on`. NSIS invokes `stop-flock-installed-cli.ps1` through PowerShell. Let the installer select the mode.

| Mode | Behavior |
| --- | --- |
| `-Mode PreInstall` | Rename `flock.exe` in the root and `resources` and `flock-desktop.exe` in the root before handling locks. |
| `-Mode PreUninstall` | Handle both CLI paths. The uninstaller template handles Desktop. |
| `-Mode PostInstall` | Attempt leftover cleanup and return. Failures are logged. Failures in either earlier hook abort the operation. |

Each file is atomically renamed in its own directory to `.flock-old-<guid>.exe`. If a rename fails, the hook tries to restore earlier names. It rejects a `resources` reparse point. It pins process handles and uses `Stop-Process -InputObject` only for full image paths matching the target or backup. Inaccessible or unrelated same-name processes are skipped.

If immediate removal fails, `MoveFileExW(path, null, 4)` requests deletion at reboot. Registration can fail without sufficient permissions. Later hooks retry cleanup. Save work before scheduling a restart, verify the new executables and check leftovers. Avoid clearing the installation directory manually.

### Six read-only checks

Start with these checks. The second command needs the local Hub. The six checks below cover Session Memory within the wider `flock doctor` report.

```sh
flock doctor
flock sessiongraph --op status --node local
```

| Check | Interpretation |
| --- | --- |
| `sessiongraph_db` | Prefer `sessiongraph.db`. If both it and its WAL are absent and the legacy directory exists, inspect `sessiongraph/index.db`. Check file type and readability. A missing database can pass on a fresh installation without the legacy directory. |
| `sessiongraph_quick_check` | External `sqlite3 -readonly -batch -noheader` runs `PRAGMA quick_check`. Expect only `ok`. Preserve the database and sidecars on failure. |
| `sessiongraph_wal` | Size warning strictly above 64 MiB for the corresponding `-wal`. Absence is normal. A non-file or inspection failure also warns. |
| `sessiongraph_schema` | Read `schema_version` from `meta`. Below 7, plan migration. Above 7, upgrade Flock first. Do not infer a version after a parse error. |
| `memory_index` | Root `memory/MEMORY.md` warns above 200 lines or 25,000 bytes. Equality passes and absence is allowed. Hub snapshot warnings begin at 80% of either limit. Preview consolidation and review `would_remove`. |
| `sessiongraph_sync` | Warn when estimated age exceeds 24 hours (`24h`). Unknown age is allowed. Prefer sync status JSON timestamps under `sessiongraph/`, falling back to that file's modification time. Without a status file, use the newest modification time across primary and legacy databases and their WALs. |

An unreadable database skips both SQL probes. With a readable database but no `sqlite3`, both probes warn (`ok=false`) and skip while the other four checks continue. Point `FLOCK_SQLITE3` to an existing executable to retry. Hub maintenance uses native SQLite. Confirm actual sync success via `progress` and `last_error` on `GET /api/v1/sessiongraph/sync-status`.

### Maintenance and recovery

**Check version and locks first.** On `SESSIONGRAPH_UNSUPPORTED_NEWER` preserve the database, `-wal` and `-shm` and upgrade to a compatible release. On `SESSIONGRAPH_BUSY` wait for active transactions and sync to finish, close viewers holding locks and retry with bounded backoff. In either case avoid rebuilds, downgrades, sidecar deletion or `force`.

Quiesce other writers and make a consistent backup. Confirm the intended Hub's `sessiongraph.db`, especially if doctor selected a legacy database. Choose only the necessary action.

| CLI | Use and verify |
| --- | --- |
| `flock sessiongraph maintenance quick-check` | Native SQLite checks the version first and uses `query_only=ON` for full validation. Requires write access to the existing file. Preserve a copy and errors on failure. |
| `flock sessiongraph maintenance vacuum` | For WAL over 64 MiB, release long readers and check free space. The v7 writer checkpoints before and after VACUUM. Recheck size and integrity. |
| `flock sessiongraph maintenance prune` | Confirm retention first, default 30 days. Removes sessions whose `last_at` precedes the cutoff, dependent rows and independently expired observations. Keeps workspaces, notes and sources. Pruning may commit before compaction fails. Check counts before retrying. |

Admins can send `{"action":"prune","days":30,"dry_run":true}` to `POST /api/v1/sessiongraph/maintenance`. Database previews check files and the SQLite header only. They cannot predict deletion counts or confirm schema compatibility. Inspect `ok, status, details, warnings`. Handle `missing, invalid, busy, unsupported_newer, failed` even on HTTP 200.

The separate `prune_drafts` Vault action deletes drafts at least `days` old (default 30). With `max_mb` it may remove younger drafts too, oldest first, to meet the size target. Published notes survive and can yield `over_budget`. Preview and back up first. For the root index, start with `flock sessiongraph vault consolidate --dry-run` and review the [Vault consolidation rules](sessiongraph.md#english).

**Stale note search results**　The Hub syncs `memory_notes` after publishing Markdown, including after draft removal. Verify the saved notes with `flock sessiongraph vault list`. If the logs or response report a SQLite sync failure, check for a busy writer, unreadable directories or malformed notes. Resolve the issue, run local SessionGraph indexing again and repeat the search. There is no need to resubmit a saved edit.

### Error reference

MCP `flock_sessiongraph` errors carry `code, category, http_status, retryable`. The table uses MCP status metadata. HTTP `SessionGraphFailure` responses contain `code, error, retryable`. Other failures may return only `error`. MCP maps invalid parameters to `-32602`. For Vault responses such as 409 and 412, consult the [API guide](sessiongraph.md#english).

| `code` | Status | Retryable | Response |
| --- | --- | --- | --- |
| `SESSIONGRAPH_INVALID_REQUEST` | 400 | No | Check the operation, bounds, timestamps and source names. |
| `SESSIONGRAPH_NOT_FOUND` | 404 | No | Check the node, full session ID, event sequence and index coverage. |
| `SESSIONGRAPH_PERMISSION_DENIED` | 403 | No | Verify the local role and remote grants. Retain all restrictions. |
| `SESSIONGRAPH_TIMEOUT` | 408 | Yes | Narrow the request and retry only the timed-out node. |
| `SESSIONGRAPH_UNAVAILABLE` | 503 | Yes | Check Hub availability and transport, then back off. |
| `SESSIONGRAPH_BUSY` | 503 | Yes | Release lock holders first. Keep the database and WAL. |
| `SESSIONGRAPH_UNSUPPORTED_NEWER` | 409 | No | Stop writes and update the client and Hub. |
| `SESSIONGRAPH_CORRUPT` | 500 | No | Preserve a consistent copy, check version and integrity, then assess recovery from original sessions. |
| `SESSIONGRAPH_IO` | 500 | No | Check paths, free space, permissions and mounts. |

### Read-only adapter checks

Check selected sources via `GET /api/v1/sessiongraph/setup`. Admins can compare `GET /api/v1/sessiongraph/discover`. Inspect `progress.per_source` and errors. Discovery, parsing and indexing are separate stages. Inspect inputs read-only and let writers finish records or release locks. Avoid modifying source databases, merging or removing their WALs, or forcing a rebuild after an empty scan.

| Adapter and `source` | Missing or partial history |
| --- | --- |
| DSH · `dsh` | Check the highest `session.v<N>.jsonl.zstd` per session or legacy `session.jsonl.zstd`. Check frame completeness. The shared decoder defaults to a cumulative 64 MiB output cap. Leave DSH's own index alone. |
| Antigravity · `antigravity` | Check `brain` in all three app roots, `transcript.jsonl`, optional `transcript_full.jsonl` and `conversation_summaries.db`. If only titles appear, check whether transcripts have been written. |
| ZCode · `zcode` | Reads `cli/db/db.sqlite` through a private snapshot. Check database and live WAL readability and stability. The session ID after `#` distinguishes records in one database. |
| Qoder · `qoder` | Inspect `projects` for both Qoder and Qoder CN. Recursion is bounded. Confirm JSONL files are within reach. |
| Kimi · `kimi` | Use `session_index.jsonl` and `state.json` to locate `agents/main/wire.jsonl` or `wire.jsonl`. Also check legacy `context.jsonl`. |
| Grok · `grok` | Start with `projects/*/agent-transcripts`, then Cursor workspace and global `state.vscdb`. Distinguish parent and child sessions. |
| CodeBuddy · `codebuddy` | Check project JSONL and the read-only `codebuddy.db` snapshot. The Peer ID is `codebuddy_cn`. Query with `codebuddy`. |
| Codex · `chatgpt` | Check `sessions` and `archived_sessions` for `rollout-*.jsonl` and `rollout-*.jsonl.zst`. `session_index.jsonl` enriches titles. |
| Claude · `claude` | Check JSONL under `projects`. WSL discovery on Windows depends on running distributions and probe conditions. |

After restoring readability, run incremental sync and verify the target card opens to the expected evidence. `flock_rooms` stores pointers only. Check `flock.db` and permissions for message bodies.

## 源码入口 / References

[Updater](../apps/flock-desktop/src-tauri/src/updater.rs) · [Authenticode](../apps/flock-desktop/src-tauri/src/verify-windows-update.ps1) · [NSIS](../apps/flock-desktop/src-tauri/nsis/installer.nsi) · [Hooks](../apps/flock-desktop/src-tauri/nsis/installer-hooks.nsh) · [File replacement](../apps/flock-desktop/src-tauri/nsis/stop-flock-installed-cli.ps1) · [Doctor](../crates/flock-installer/src/doctor.rs) · [Maintenance](../crates/flock-hub/src/memory_v2.rs) · [Storage](../crates/flock-sessiongraph/src/write.rs) · [MCP errors](../crates/flock-hub/src/mcp.rs) · [HTTP errors](../crates/flock-hub/src/error.rs)
