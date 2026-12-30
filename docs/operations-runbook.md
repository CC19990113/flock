# Flock 运维与排障手册

[English](#english) · [会话与 Vault 接口](sessiongraph.md) · [联邦协议](federation-protocol.md) · [发布签名](release-signing.md)

适用于 `v0.4.0-beta.6`。记录 Desktop、CLI 和 Hub 版本、失败时间、阶段及实际数据目录。诊断材料保留在本机，分享前去除凭证、个人路径和会话正文。

| 现象 | 第一项检查 |
| --- | --- |
| macOS 阻止启动或更新 | 先查[隔离属性](#macos-隔离属性)，再核对[签名与目标路径](#macos-安装决策)。 |
| 更新后仍启动旧版本 | 检查 [Spotlight 与 launchd](#spotlight-与-launchd)。 |
| Windows 更新后仍报失败 | 对照 [更新阶段与日志](#windows-更新) 检查三个退出码。 |
| 历史缺失或索引过大 | 先运行[六项体检](#六项只读体检)，再核对[迁移与扫描状态](#安全迁移与扫描诊断)。 |
| 有历史但查不到某个接入端 | 对照[适配器清单](#适配器只读排查)核实来源、路径和锁。 |
| 只有跨机查询缺结果 | 比较 `node=local` 和目标节点的结果，按[联邦协议](federation-protocol.md)检查授权与 `remoteErrors`。 |

## 数据与日志位置

`<flock_home>` 表示解析后的数据根目录。非空 `FLOCK_HOME` 优先。Core 按原值使用，Desktop 先去除首尾空白，结果为空则用默认路径。使用无首尾空白的绝对路径，确认终端、Desktop 和后台服务指向同一目录。

| 用途 | 位置 |
| --- | --- |
| macOS / Linux 默认目录 | `~/.config/flock` |
| Windows 默认目录 | `%USERPROFILE%\.config\flock` |
| 独立 CLI 安装脚本默认目录 | Unix `~/.local/bin`，Windows `%LOCALAPPDATA%\Flock\bin`。可用 `FLOCK_INSTALL_DIR` 覆盖 |
| 数据根目录下的文件 | `database.json`、`peers.toml`、`sessiongraph.db`、`sessiongraph.json`、`federation.json` 和 `memory/` |
| 聊天数据库 | 运行 `flock database status` 查看当前 `flock.db`、默认位置和待迁移路径 |
| 数据根目录下的日志 | `logs/update-sync.log`、`logs/logs.db`，macOS 服务另查 `logs/launchd.log` |
| 更新助手独立日志 | 系统临时目录中的 `flock-update-helper-*.log`，通常在 `$TMPDIR` 或 `%TEMP%`。重启提示不显示路径，按时间和 Desktop PID 定位 |

### 单独迁移 flock.db

首次启动时，已有库或显式设置的 `FLOCK_HOME` 优先。Windows 桌面版新安装会读取 NSIS 登记的实际安装目录，尝试使用 `<安装目录>\data\<用户 SID>\flock.db`。无法建立用户专属的可写目录时，首次启动会使用 `<flock_home>/flock.db` 并记录原因。其他平台默认使用后者。首次启动成功后位置固定在 `<flock_home>/database.json`，更新或重装不会自动切换。

1. 在桌面 **设置 → 数据库位置** 选择已有的本地目录并确认，或运行 `flock database set "D:\Flock Data"`。选择有足够空间、仅自己能访问的目录。修改只影响当前用户的本机配置。
2. 运行 `flock database status` 查看待迁移路径。可用 `flock database cancel` 撤销。完全退出并重开桌面应用。若使用独立后台服务，请重启该服务，确保其他实例均已关闭。
3. 守护进程在启动时复制包含已提交 WAL 数据的 SQLite 快照，校验后切换。原库留在原处作为备份。运行 `flock database status --json` 核对生效路径，再检查最近的消息。配置、日志、会话索引和记忆库保持原位。

运行 `flock database reset` 可安排迁回最初的默认位置。任何迁移都不会覆盖目标同名文件。如果原目录仍有备份，先停掉所有实例，完整归档旧备份及其同名 `-wal`、`-shm`、`-journal` 文件，再安排迁回。不要删除配置文件或单独复制运行中的主库。迁移失败时先查看状态，排除空间、权限或文件冲突后重新安排。当前库不可访问时，请重新连接磁盘或把完整备份恢复到显示的路径，随后重启。

## macOS 安装与更新

### macOS 隔离属性

先确认下载来源和同标签 SHA-256，退出应用并确认目标是预期副本。把应用拖入 `/Applications`。签名、公证包应保留隔离属性正常首次启动。受阻时运行以下只读检查。

```sh
xattr -lr /Applications/Flock.app
codesign --verify --deep --strict --verbose=2 /Applications/Flock.app
codesign -dv --verbose=4 /Applications/Flock.app
spctl --assess --type execute --verbose=4 /Applications/Flock.app
```

核对 `com.apple.quarantine`、签名完整性、`Identifier`、`TeamIdentifier` 和 Gatekeeper 结果。正式签名包应通过评估。来源不明、摘要不符、签名损坏、团队不符或有恶意软件警告时停止安装，重新获取[可验证的发布包](release-signing.md)。

**仅限已独立核实来源和摘要的可信本地或 ad-hoc 构建**。确认阻断源于未公证的可信构建后，优先在「系统设置 → 隐私与安全性」中为该应用选择「仍要打开」（如可用）。若确需处理该副本的隔离标记，最后才考虑 `xattr -cr /Applications/Flock.app`。它会递归删除包内**全部扩展属性**，移除隔离保护，也可能丢失其他元数据。不要扩大路径。重复以上四项检查，确认隔离标记已清除且签名未受损。Gatekeeper 仍可能拒绝该包。清理不会赋予 Developer ID 或公证。应用内更新会独立核验摘要和签名状态。

### Spotlight 与 launchd

```sh
mdfind "kMDItemFSName == 'Flock.app'"
type -a flock
flock service status
```

1. 保存工作，退出旧实例。对照运行路径检查 `/Applications`、`~/Applications`、下载目录和挂载的 DMG。Spotlight 可能漏掉未索引位置。
2. 保留核实过的目标副本，推出安装镜像，仅将确认废弃的副本逐一移至废纸篓。保留数据目录。用 `open /Applications/Flock.app` 明确启动目标。
3. 比对 shell 的 CLI 与 `~/Library/LaunchAgents/ai.flock.daemon.plist` 的 `ProgramArguments` 和 `FLOCK_HOME`。从应用内安装服务或设置 `FLOCK_USE_APP_BUNDLE=1` 时，安装器优先采用存在的 `/Applications/Flock.app/Contents/MacOS/flock`。在其他位置运行的独立 CLI 可能指向自身。
4. 路径错误时先核实预期服务、数据根目录和安装来源。重启不会改写过时的启动路径。仅在路径正确且可以中断服务时运行 `flock service restart`，再查 `flock service status`、`flock doctor` 和运行版本。

### macOS 安装决策

| 条件 | 结果 |
| --- | --- |
| 收到 Developer ID 签名的 DMG | 核对同标签 SHA-256。运行副本和已有目标中的每个团队签名都必须与新包同团队。允许从 ad-hoc 升级。Gatekeeper 评估镜像、挂载和暂存应用 |
| 收到明确未签名的 DMG | 核对同标签 SHA-256。仅当运行副本为有效 ad-hoc、目标不存在或同为 ad-hoc，且新应用和内嵌 CLI 均通过 ad-hoc 验证时允许更新 |
| 目标父目录可写 | 优先替换正在运行的应用。只读挂载或应用转移时可回退到可写的 `/Applications/Flock.app` |
| 两处均不可写 | 打开已验证的 DMG（`opened_installer`），需手动复制和复核 |
| 身份不明、团队变更、从 Developer ID 降级或验证失败 | 停止安装。签名损坏或读取失败不能按未签名镜像处理 |

每份应用与其内嵌 CLI 的签名身份必须一致。挂载和暂存副本的两个可执行文件摘要必须分别相同。助手在替换前复核目标、暂存签名和摘要。仅对已验证的 ad-hoc 暂存副本清除 `com.apple.quarantine`，不跟随软链。

助手备份旧应用，复验替换后的副本，尝试重启服务、运行会修改配置的 `flock apply all` 并打开新应用。替换或启动请求失败时尝试回滚。检查 `update-sync.log` 中的 `Previous installation retained at`、服务和接入失败记录。成功打开后仍须确认版本和服务状态。

## Desktop 更新决策

### 看不到 beta 版本

启动约 3 秒后 Desktop 静默检查更新，安装由用户触发。检查和安装都优先使用显式 `channel`，当前界面未传该参数，因此读取 `FLOCK_UPDATE_CHANNEL`。底层 `UpdateChannel` 只有 `Stable` 和 `All`。

| 选择 | 候选版本 |
| --- | --- |
| `all`、`beta`、`prerelease` | 进入 `All` 通道，正式版与预发布版都参与比较。 |
| 省略、空值或 `auto` | 当前已是 SemVer 预发布版时选 `All`，否则选 `Stable`。 |
| `stable` | 排除预发布标记和预发布版本号。 |
| 无法识别的值 | 显式参数报 `Invalid update channel`，环境变量去除首尾空白后仍不识别则选 `Stable`。 |

所有通道都排除草稿。`All` 先请求发布列表（`per_page=15`），在返回的有效候选中取最高 SemVer。无可用结果时回退到 latest API，API 失败还可能走网页回退。回退结果可能看不到 beta。只有更高版本且平台、资产名和同一发布标签的 `SHA256SUMS.txt` 匹配时才继续安装。缺少清单、条目无效或摘要不符时停止，重新核实发布包。

### 更新后同步三态

Desktop 联机后检查数据根目录中的 `last-synced-version` 和 `stash.json`。此决策独立于通道选择和签名验证。

| 状态 | 条件与行为 |
| --- | --- |
| `AlreadySynced` | 标记等于当前版本，跳过同步 |
| `FirstInstallNeedsStamp` | 标记缺失、不可读或为空，且无 `stash.json`，只记录版本 |
| `NeedsSync` | 非空标记与当前版本不同，或无可用标记但已有 `stash.json`。按需重启旧 Hub，实际应用全部接入并运行体检 |

应用成功后写入版本标记，仍须单独检查体检结果。独立 CLI 的 `flock self-update --check` 仅检查版本，`flock self-update` 替换当前 CLI，替换失败时尝试恢复备份。

## Windows 更新

### Authenticode 三态

先读已装 Desktop 的状态，再查安装包。`Get-FlockAuthenticodeState` 要求 `Valid` 同时满足 Authenticode 类型、存在时间戳证书、签名证书及非空发布者 Subject。仅明确返回 `NotSigned` 才算未签名。其余情况和读取异常均归 `Invalid`。

| 已装 Desktop | 安装包与安装后的 Desktop、捆绑 CLI 必须满足 |
| --- | --- |
| `Valid` | 三者都为 `Valid`，发布者 Subject 与原 Desktop 区分大小写完全一致。 |
| `NotSigned` | 各自可为 `Valid` 或 `NotSigned`。任何 `Invalid` 都会阻止继续。 |
| `Invalid` | 停止。检查签名、时间戳及发布来源，勿通过更换通道绕过检查。 |

未签名兼容路径取决于原应用状态，和选择 beta 通道相互独立。优先使用可核验的签名发布包。后台助手在启动 NSIS 前以只读方式持有安装包，复算 SHA-256 并复查签名。安装后也要先验证两个可执行文件，才会运行 CLI 或启动 Desktop。

### 日志和验收

1. 查看 `<flock_home>/logs/update-sync.log`，按失败时间找阶段、安装器退出码和 `flock apply all` 输出。主日志无法写入时，按时间到 `%TEMP%` 查找独立的 `flock-update-helper-*.log`。它捕获助手的 stdout 和 stderr，位于暂存目录外。助手启动前的失败可能没有独立日志。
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
| `sessiongraph_schema` | 从 `meta` 读取 `schema_version`。v4–v6 可迁移，低于 v4 或解析失败先保留原库，高于 v7 先升级程序。 |
| `memory_index` | 根 `memory/MEMORY.md` 超过 200 行或 25,000 字节告警，刚好等于上限可通过。缺失允许。Hub 快照在任一上限的 80% 就预警。先预演整理，核对 `would_remove`。 |
| `sessiongraph_sync` | 估计同步间隔超过 24 小时（`24h`）才告警。无时间线索显示未知。优先读 `sessiongraph/` 下同步状态 JSON 的时间字段，回退到状态文件修改时间，再无状态文件时取主库、旧库及相应 WAL 的最新修改时间。 |

库不可读时两项 SQL 检查跳过。库可读而找不到 `sqlite3` 时，这两项返回警告（`ok=false`）并跳过，其他四项继续。可将 `FLOCK_SQLITE3` 指向已有的可执行文件后复查。Hub 原生维护不依赖该程序。同步时间只作估计，另看 `GET /api/v1/sessiongraph/sync-status` 的 `progress` 与 `last_error` 确认是否成功。

## 安全迁移与扫描诊断

v4 是最低可读版本，写入使用 v7。先查 `flock --json sessiongraph status --node local` 的 `indexPath`、`schemaVersion` 和 `bySource`。暂停旧写入器，备份一致的数据库快照及 Vault。核对已选来源和挂载点后，先执行 `flock --json sessiongraph index --node local`。v4–v6 会尝试直接重建到 v7。v7 默认增量更新。复查版本、各源计数、`failed` 和快检结果，详见[迁移矩阵](sessiongraph.md#从-v4-到-v7)。

`flock doctor` 对低于 7 的版本可能建议 `--force`。仅在备份完成、来源齐全且确需重建时考虑该选项。限定来源的重建可能丢失未选来源的索引。显式强制迁移可在已诊断的来源降级时继续，可能丢失旧记录。优先恢复来源并重试普通索引。低于 v4、版本字段缺失或损坏、锁冲突或库版本过新时，停止并保留现场。

**扫描诊断**　Hub `JobScanner` 已转发 `scan_with_health` 和 `scan_for_index`，并传递已有索引快照。v4–v6 迁移时，仅一个来源降级为 `Partial` 且至少成功解析一个会话，可带警告继续。其他降级默认阻断迁移。若出现 `incomplete source scan, retaining legacy index`，保留旧库，根据报错逐项检查根目录、挂载、权限和解析失败路径。

| `ScanHealth` | 含义与恢复 |
| --- | --- |
| `Ok` | 正常发现记录，核对数量 |
| `Healthy` | 兼容健康状态，核对扫描范围 |
| `Empty` | 未发现记录，确认目录确实为空，完整空扫描可移除旧索引行 |
| `Unverified` | 扫描器无法证明完整性，核对版本和扫描器能力 |
| `RootMissing` | 根未配置或不存在，恢复目录或挂载 |
| `PermissionDenied` | 核对服务账号的读取和目录遍历权限 |
| `SharingViolation` | 等待文件占用或数据库锁释放 |
| `Disconnected` | 恢复网络或存储连接后重试 |
| `MetadataFailed` | 检查文件是否移动、链接异常或元数据不可读 |
| `Partial` | 保存可用结果，逐项排查失败路径 |
| `IoError` | 检查磁盘、文件系统和原始错误 |

仅 `issues` 为空且状态为 `Ok`、`Healthy` 或 `Empty` 时扫描完整。`/discover` 的 `available` 和 `progress.per_source` 的阶段都不能证明完整性。查看 `progress.per_source[].status` 中的 `degraded(...)` 原因，并检查 `progress.report.failed`、`progress.error` 和 `last_error`，接口不直接返回完整的健康枚举。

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

For `v0.4.0-beta.6`, record Desktop, CLI and Hub versions, failure time, phase and actual data directory. Keep diagnostics local and remove credentials, personal paths and transcripts before sharing.

| Symptom | Start here |
| --- | --- |
| macOS blocks launch or update | Inspect [quarantine](#gatekeeper-on-macos) and the [signature and destination](#macos-installation-decisions). |
| The old version still opens | Check [Spotlight and launchd](#spotlight-and-launchd). |
| Windows update reports failure after launch | Check all three exit codes in [Windows updates](#windows-updates). |
| Missing history or growing index | Run the [six checks](#six-read-only-checks), then review [migration and scan health](#safe-migration-and-scan-diagnostics). |
| One source missing | Check [adapter inputs](#read-only-adapter-checks) and locks. |
| Only remote results are missing | Compare `node=local` with a targeted request. Check grants and `remoteErrors` in the [federation protocol](federation-protocol.md#english). |

### Data and log locations

`<flock_home>` means the resolved data root. A nonempty `FLOCK_HOME` takes precedence. Core uses the value verbatim. Desktop trims surrounding whitespace and falls back to the default if the result is empty. Use an absolute path without surrounding whitespace. Check that the shell, Desktop and service resolve the same root.

| Purpose | Location |
| --- | --- |
| macOS / Linux default | `~/.config/flock` |
| Windows default | `%USERPROFILE%\.config\flock` |
| Standalone installer defaults | Unix `~/.local/bin`, Windows `%LOCALAPPDATA%\Flock\bin`. Override with `FLOCK_INSTALL_DIR` |
| Files under the data root | `database.json`, `peers.toml`, `sessiongraph.db`, `sessiongraph.json`, `federation.json` and `memory/` |
| Chat database | Run `flock database status` for the active, default and pending paths to `flock.db` |
| Logs under the data root | `logs/update-sync.log`, `logs/logs.db` and, for the macOS service, `logs/launchd.log` |
| Independent helper log | `flock-update-helper-*.log` in the system temporary directory, usually `$TMPDIR` or `%TEMP%`. The restart message omits the path. Match the timestamp and Desktop PID |

#### Moving flock.db separately

An existing home database or an explicit `FLOCK_HOME` takes priority on first launch. A new Windows desktop installation uses the directory registered by NSIS and tries `<install>\data\<user SID>\flock.db`. If a private writable directory cannot be prepared, the first launch records why it chose `<flock_home>/flock.db`. Other platforms default to the home database. After initialization, `<flock_home>/database.json` pins the location across upgrades and reinstalls.

1. Choose an existing private local folder with enough space in **Settings → Database location**, or run `flock database set "D:\Flock Data"`. Changes apply to this local profile.
2. Check `flock database status` or undo with `flock database cancel`. Fully quit and reopen Desktop. Restart any separate background service and close other instances.
3. On cold start the daemon copies a SQLite snapshot including committed WAL data, verifies it and switches paths. The original stays in place as a backup. Verify the path with `flock database status --json` and check recent messages. Settings, logs, the session index and memory stay in the data root.

Use `flock database reset` to schedule a move to the original default. Existing files are never overwritten. If the original backup occupies the destination, stop all instances and archive that backup together with any matching `-wal`, `-shm` and `-journal` files before scheduling the return. Keep the configuration file intact. Never copy just the main file from a live database. If a move fails, check status, resolve the space, permissions or file conflict and schedule again. If the active database is offline, reconnect the drive or restore a complete backup to the displayed path before restarting.

### macOS installation and updates

#### Gatekeeper on macOS

Verify the source and same-tag SHA-256, quit the app and confirm the intended copy. Drag the app into `/Applications`. Launch a signed, notarized build normally with quarantine intact. If blocked, start with these read-only checks.

```sh
xattr -lr /Applications/Flock.app
codesign --verify --deep --strict --verbose=2 /Applications/Flock.app
codesign -dv --verbose=4 /Applications/Flock.app
spctl --assess --type execute --verbose=4 /Applications/Flock.app
```

Inspect `com.apple.quarantine`, signature integrity, `Identifier`, `TeamIdentifier` and the Gatekeeper assessment. A signed release should pass. Stop on an unknown origin, digest mismatch, broken signature, unexpected team or malware warning. Obtain a [verifiable build](release-signing.md).

**Only for a trusted local or ad-hoc build whose origin and digest you have independently verified.** If the block is due to that build lacking notarization, first try System Settings → Privacy & Security → Open Anyway for that app, if available. As a last resort for a quarantine block on this exact copy, `xattr -cr /Applications/Flock.app` recursively removes **all extended attributes** in the bundle. This removes quarantine protection and can discard unrelated metadata. Never broaden the path. Repeat all four checks to confirm the attribute is gone and integrity is intact. Gatekeeper may still reject the build. Clearing attributes cannot confer Developer ID or notarization. In-app updates independently verify digests and signing state.

#### Spotlight and launchd

```sh
mdfind "kMDItemFSName == 'Flock.app'"
type -a flock
flock service status
```

1. Save work and quit old instances. Compare the running path with copies in `/Applications`, `~/Applications`, Downloads and mounted DMGs. Spotlight can miss unindexed locations.
2. Keep the verified target, eject the image and move only confirmed obsolete copies to Trash individually. Preserve the data directory. Launch the intended copy with `open /Applications/Flock.app`.
3. Compare the shell CLI with `ProgramArguments` and `FLOCK_HOME` in `~/Library/LaunchAgents/ai.flock.daemon.plist`. Service installation from a bundle or with `FLOCK_USE_APP_BUNDLE=1` prefers `/Applications/Flock.app/Contents/MacOS/flock` when present. An independent CLI elsewhere may point to itself.
4. If paths differ, verify the intended service, root and installation source first. Restarting cannot rewrite a stale launch path. Once paths match and downtime is safe, run `flock service restart`. Recheck `flock service status`, `flock doctor` and the running version.

#### macOS installation decisions

| Condition | Outcome |
| --- | --- |
| Developer ID signed DMG | Verify the same-tag SHA-256. Every team signature on the running app and existing destination must match the incoming team. Ad-hoc installations can upgrade. Gatekeeper assesses the image and the mounted and staged apps |
| Explicitly unsigned DMG | Verify the same-tag SHA-256. Require a verified ad-hoc running app, an absent or ad-hoc destination, and valid ad-hoc signatures on the incoming app and embedded CLI |
| Writable parent directory | Prefer replacing the running bundle. A read-only mount or App Translocation can fall back to writable `/Applications/Flock.app` |
| Neither directory writable | Open the verified DMG (`opened_installer`). Copy manually and verify |
| Unknown identity, team change, downgrade from Developer ID or failed verification | Stop installation. A damaged signature or read error cannot qualify as an unsigned image |

Each app and its embedded CLI must have matching signing identities. The updater compares both executable digests between the mounted and staged copies. Before replacement the helper rechecks the destination, staged signatures and digests. For a verified ad-hoc update it removes only `com.apple.quarantine` from the staged copy without following symlinks.

The helper backs up the app, verifies the replacement, attempts service restart, runs `flock apply all` (which can change configuration) and opens the new app. Placement or launch failure triggers an attempted rollback. Check `update-sync.log` for `Previous installation retained at` and service or apply failures. Verify version and service state even after a successful launch.

### Desktop update decisions

#### Missing a beta

Desktop checks silently about three seconds after startup. Installation requires user action. Both check and install prefer an explicit `channel`. The current UI omits it, so Desktop uses `FLOCK_UPDATE_CHANNEL`. The two internal `UpdateChannel` values are `Stable` and `All`.

| Selection | Eligible releases |
| --- | --- |
| `all`, `beta`, `prerelease` | `All` considers both stable releases and prereleases. |
| Omitted, blank or `auto` | `All` for a current SemVer prerelease, otherwise `Stable`. |
| `stable` | Exclude releases marked as prereleases and prerelease version tags. |
| Unrecognized | Explicit arguments return `Invalid update channel`. Unrecognized environment values after trimming select `Stable`. |

All channels exclude drafts. `All` first requests the release list (`per_page=15`) and chooses the highest eligible SemVer returned. It falls back to the latest API when needed, with a web fallback on API failure. Fallback results may miss a beta. Installation requires a newer matching platform asset and `SHA256SUMS.txt` from the same tag. Stop on a missing manifest, invalid entry or incorrect digest and recheck the release.

#### Three post-update sync states

Once online, Desktop checks `last-synced-version` and `stash.json` in the data root. This decision is independent of release selection and signature verification.

| State | Condition and behavior |
| --- | --- |
| `AlreadySynced` | The marker matches the current version. Skip synchronization |
| `FirstInstallNeedsStamp` | The marker is missing, unreadable or blank and `stash.json` is absent. Record the version only |
| `NeedsSync` | A nonblank marker differs, or `stash.json` exists without a usable marker. Restart an older Hub if needed, apply all integrations and run diagnostics |

Successful apply advances the version marker. Check the doctor result separately. For the standalone CLI, `flock self-update --check` checks only. `flock self-update` replaces the current CLI and attempts to restore its backup if replacement fails.

### Windows updates

#### Authenticode decisions

Check the installed Desktop first. `Get-FlockAuthenticodeState` requires valid status, Authenticode type, a timestamp certificate, a signer certificate and a nonblank publisher Subject for `Valid`. Only explicit `NotSigned` counts as unsigned. All other states and read exceptions become `Invalid`.

| Installed Desktop | Required for the installer, replacement Desktop and bundled CLI |
| --- | --- |
| `Valid` | All three must be `Valid` with an exact case-sensitive match to the original publisher Subject. |
| `NotSigned` | Each may be `Valid` or `NotSigned`. Any `Invalid` stops the update. |
| `Invalid` | Stop and check signatures, timestamps and release origin. Switching channels cannot bypass this gate. |

Unsigned compatibility depends on the installed app independently of the release channel. Prefer a verifiable signed release. Before starting NSIS, the helper holds the installer open read-only, recomputes SHA-256 and rechecks signatures. It verifies both installed executables before running the CLI or Desktop.

#### Logs and completion

1. Inspect `<flock_home>/logs/update-sync.log` around the failure for the phase, installer exit code and `flock apply all` output. If the primary log fails, look in `%TEMP%` for `flock-update-helper-*.log` by timestamp. It captures stdout and stderr outside the staging directory. An early failure can precede log creation.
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
| `sessiongraph_schema` | Read `schema_version` from `meta`. Versions 4–6 are eligible for migration. Preserve the index for versions below 4 or parse errors. Above 7, upgrade Flock first. |
| `memory_index` | Root `memory/MEMORY.md` warns above 200 lines or 25,000 bytes. Equality passes and absence is allowed. Hub snapshot warnings begin at 80% of either limit. Preview consolidation and review `would_remove`. |
| `sessiongraph_sync` | Warn when estimated age exceeds 24 hours (`24h`). Unknown age is allowed. Prefer sync status JSON timestamps under `sessiongraph/`, falling back to that file's modification time. Without a status file, use the newest modification time across primary and legacy databases and their WALs. |

An unreadable database skips both SQL probes. With a readable database but no `sqlite3`, both probes warn (`ok=false`) and skip while the other four checks continue. Point `FLOCK_SQLITE3` to an existing executable to retry. Hub maintenance uses native SQLite. Confirm actual sync success via `progress` and `last_error` on `GET /api/v1/sessiongraph/sync-status`.

### Safe migration and scan diagnostics

The minimum readable schema is v4. Writes use v7. Check `indexPath`, `schemaVersion` and `bySource` with `flock --json sessiongraph status --node local`. Quiesce older writers and back up a consistent database snapshot and the Vault. Confirm the selected sources and mounted volumes. Start with `flock --json sessiongraph index --node local`. Versions 4–6 trigger an attempted direct rebuild to v7. Version 7 defaults to incremental indexing. Recheck the version, per-source counts, `failed` and integrity against the [migration matrix](sessiongraph.md#from-v4-to-v7).

`flock doctor` may suggest `--force` for versions below 7. Consider it only with a backup, all intended sources available and a genuine need to rebuild. Selecting a subset can drop unselected index rows. Forcing migration with diagnosed source degradation can lose existing rows. Restore access and retry normal indexing first. Stop and preserve evidence for versions below 4, missing or invalid versions, lock conflicts or newer databases.

**Scan diagnostics**　The Hub `JobScanner` forwards `scan_with_health` and `scan_for_index`, including the previous index snapshot when available. Migration from v4–v6 can proceed with a warning if the only degraded source is `Partial` and at least one of its sessions parsed successfully. Other degradation blocks migration by default. On `incomplete source scan, retaining legacy index`, preserve the old index and check the reported roots, mounts, permissions and parse failures.

| `ScanHealth` | Meaning and recovery |
| --- | --- |
| `Ok` | Normal discovery. Check counts |
| `Healthy` | Compatible healthy state. Verify scope |
| `Empty` | No items. Confirm the store really is empty. A complete empty scan can remove old index rows |
| `Unverified` | Completeness unknown. Check the version and scanner capabilities |
| `RootMissing` | Unconfigured or missing root. Restore the directory or mount |
| `PermissionDenied` | Check read and traversal permissions for the service account |
| `SharingViolation` | Wait for file handles or database locks to clear |
| `Disconnected` | Restore network or storage connectivity before retrying |
| `MetadataFailed` | Check for moved files, unsafe links or unreadable metadata |
| `Partial` | Keep usable results and investigate each affected path |
| `IoError` | Check the disk, filesystem and underlying error |

A complete scan requires no `issues` and `Ok`, `Healthy` or `Empty`. Neither `available` from `/discover` nor the phase in `progress.per_source` proves completeness. Check `progress.per_source[].status` for `degraded(...)` details and inspect `progress.report.failed`, `progress.error` and `last_error`. These endpoints do not expose the full health enum.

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
