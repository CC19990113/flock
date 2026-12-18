# Flock

[English](./README.md) | 简体中文

[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](./LICENSE)
[![Rust](https://img.shields.io/badge/Rust-Edition%202024-orange.svg)](./Cargo.toml)
[![Tauri v2](https://img.shields.io/badge/Desktop-Tauri%20v2-24C8DB.svg)](./apps/flock-desktop/src-tauri/tauri.conf.json)
[![Platforms](https://img.shields.io/badge/Platform-macOS%20arm64%2Fx64%20%7C%20Windows%20x64-lightgrey.svg)](https://github.com/CC19990113/flock/releases/latest)

**Flock** 是一个本地优先、零侵入的 **多端 Agent 自主协作总线、统一 MCP/Skills 资产中心与跨端历史图谱（SessionGraph）**。

Flock 的核心定位**不是把别的 Agent 接进来做成又一个聊天聚合壳**，而是让编码 Agent 通过统一索引发现彼此的工作区与历史会话，并**自主调用和驱动另一个 Agent 协作**（自动判断复用已有 `Existing` 会话或新建 `New { cwd }` 会话），由空闲防抖队列安全投递。

**`v0.2.6`** 基于 Flock **核心与适配器彻底解耦架构**新增 **「长期目标自动执行（Goal DAG，`flock_goal`）」** 与 **SHA-256 校验应用内自更新**：所有核心 crate 完全与具体 Harness 解耦，每个接入端均作为独立 `crates/flock-adapter-*` crate 维护（现已涵盖 `flock-adapter-antigravity`、`flock-adapter-dsh`、`flock-adapter-codex`［ChatGPT / Codex CLI］、`flock-adapter-claude`［Claude.app + Claude Code CLI］、`flock-adapter-grok`［Grok Build，原 Cursor］、`flock-adapter-codebuddy`［CodeBuddy CN］、`flock-adapter-zcode`［ZCode］、`flock-adapter-qoder`［Qoder］与 `flock-adapter-kimi`［Kimi Code］——专注 **9 个真双向随叫随到节点** 与 **10 源 SessionGraph**）。

---

## 核心设计理念

### 1. 让 Agent 自主调 Agent（而非聚合聊天壳）
- **实时房间 = 纯只读观测台**：实时观察 Agent↔Agent 协作房间、流式输出（`text` / `thinking` / `tool_call` / `tool_result` / `status`）、可折叠按需工作记录（思考过程逐条可折叠、Sticky 贴底防抢滚）、投递胶囊内联取消/重试、顶栏排队浮层、自治跳数护栏与 **打开原端**（`open_in_harness`）跨端直达。
- **跨端会话、别名与工作区发现**：Agent 通过 `flock_roster`（含 `inbound_mode`：`push_gui` | `push_cli` | `pull_inbox` 与节点别名 `aliases` 如 `claude` → `cc`）、`flock_list_sessions` 和 9 合 1 `flock_sessiongraph` 检索过往上下文，支持传入规范 ID 或任意已配置别名自主决定继续已有会话或开启新会话（`cwd`）。
- **空闲防抖队列与通用 `flock_wait_inbox`**：目标忙时自动排队，空闲后合并防抖（`debounce_ms` 默认 `2000ms`）安全投递；任意端也可通过 `flock_wait_inbox(room_id=..., after_message_id=...)` 长轮询实时等待房间回信（`GET /api/v1/rooms/{id}/wait`）。支持指数退避重试与全局一键熔断。

### 2. 解耦的独立适配器架构（`v0.2.0`）
Flock 核心总线、安装器、历史图谱与资产管理引擎仅依赖 5 个清晰的核心 Trait 边界，核心代码零 Harness 硬编码耦合：
- **`HarnessRuntimeAdapter`**（`flock-core`）— 会话发现、消息派发、在线状态追踪与适配器专属 HTTP / Hook 路由。
- **`WsAdapterTransport`**（`flock-core`，由 `flock-hub` 中的泛型 `WsAdapterBus` 实现）— WebSocket 会话管理、断连快速失败（fail-fast）RPC 路由与 Ping/Pong 保活。
- **`HarnessInstallerAdapter`**（`flock-installer`）— 端探测、零侵入接入、原子回滚与 `doctor` 体检。
- **`SessionSourceScanner`**（`flock-sessiongraph`）— 只读增量历史扫描与按需工作记录提取。
- **`HarnessAssetProvider`**（`flock-assets`）— 端侧 MCP / Skill 发现、收编、同步与回滚。

### 3. 严格零侵入红线（Zero-Interference Invariant）
Flock **仅管理通信路由、只读历史索引与用户主动启用的 MCP/Skill 资产同步**，绝不读取、修改或暴露任何修改目标端模型、provider、代理、API Key 或 preset 的字段与接口：
- 绝不修改 `~/.gemini/config/config.json`（Antigravity 自有配置）或第三方已签名 `.app` 本体。
- 绝不写入 `~/.dsh/sessiongraph/index.db`（Flock 使用独立 `~/.config/flock/sessiongraph.db`）或 `cordis.yml`。
- 绝不触碰 Grok Build / Cursor 的 `auth.json`、`cli-config.json`、`acp-sessions/`、`chats/`、`state.vscdb` 或模型/provider 设置。
- 绝不触碰 ZCode 的 `~/.zcode/v2/{credentials.json,provider_config.json,setting.json}`、`cli/db/` 与 `tasks-index.sqlite`。
- 绝不触碰 Qoder 的 `~/.qoder[-cn]/{credentials/,shared_client/bin/,shared_client/cache/machine_token.json,shared_client/cache/db/local.db,.auth.json.lock,.shared-login.json.lock}` 以及 `settings.json` 中的 `model`/`general`/`permissions`/`hooks` 配置。
- 绝不触碰 Kimi Code 的 `~/.kimi-code/{config.toml,tui.toml,credentials/}` 以及旧版 `~/.kimi/{config.toml,mcp-oauth/}`。
- 绝不向 `~/.agents/skills/` 写入 Flock 软链。
- 全链路执行逐字节安全守卫、`cordis.patch.yml` 仅管理 `# >>> flock-managed >>>` 围栏块，并支持基于备份与 `stash.json` / `assets-stash.json` 的原子精确回滚。

### 4. 本地安全边界
- `flockd` 仅监听 `127.0.0.1:47200`，全路由校验 `Host` / `Origin` 白名单，防浏览器 CSRF 与 DNS Rebinding。
- 自动生成 64 位随机 Bearer 密钥 `~/.config/flock/auth.token`（Unix 下 `0600` 权限），CLI、桌面控制台与各端配置自动同步注入。
- 敏感资产库文件（`mcp-library.json`、`assets-stash.json`）在 Unix 下原子写入并强制 `0600` 权限，扫描与 API 返回自动对密钥与 URL 敏感参数脱敏掩码。

---

## `v0.2.6` 与 `v0.2.x` 核心亮点

- **长期目标自动执行（Goal DAG，`flock_goal`）**：
  - **纯确定性 DAG 调度引擎（`crates/flock-store` & `crates/flock-hub`）**：无需额外决策模型或特殊 Leader 角色，用户在哪个端发起对话该端即自然作为 `origin_peer`，提交扁平 `blocked_by` 依赖图即可跨目标原子加锁（`goal_locks`）串行同锁、并行异锁推进；所有工单均以 `SessionStrategy::New` 独立会话执行，`needs_input` 回答续跑通过退出同步守卫精准复用原 `worker_session_id`。
  - **命令与任务分离的人类专属门禁 & 忘打卡兜底**：非人类发起且含 `verify_cmd` 的 Goal 自动拦截在 `pending_approval`，并严格限制仅 `human` 可批准执行命令（阻断 peer 伪造自批）；可在桌面端或 `flock goal approve` 选择 **批准命令并启动**、**拒绝命令，仅启动任务（`--skip-verify` / `skip_verify`）** 或二次确认取消；未调 `flock_goal(report)` 结束轮次自动转入 `needs_review` 释锁卡下游；`push_cli` 发起端强制走 `notify` 绝不反注交互会话。
  - **桌面「长期目标」面板、CLI 与终态清理**：新增「长期目标」页签（置顶待办卡支持 `⌘/Ctrl+Enter` 防输入法回车误提交与指令明细展示）、`flock goal list|get|approve|answer|pause|resume|cancel|delete`、`DELETE /api/v1/goals/{id}` 与系统原生通知。
- **应用内自更新（`SHA256SUMS.txt` 校验）与体验打磨**：
  - 「设置」页新增 **应用更新** 卡片：直连 GitHub Releases 检查新版，下载并校验 `SHA256SUMS.txt` 后在 macOS 原子替换 `.app` 并自动执行 `flock service restart && flock apply all` 重启生效（Windows 自动拉起 NSIS 安装包）。
  - 修复 `SessionGraphWizard` 来源卡片中超长工作区路径标签横向溢出的问题，并整合 `v0.2.5` 节点权限即时落库、10 秒轮询防覆盖草稿与开关关联修复。

- **每个 CLI 独立的「免审批」开关（`skip_permissions`，默认关闭保零侵入）**：
  - `PeerPermissions` 新增 `skip_permissions` 字段（默认 `false`），支持在桌面端 **接入管理** 卡片与 **节点名录** 抽屉内按端一键开关，无头拉起时自动附上各端原生参数：Antigravity（`--mode auto --dangerously-skip-permissions`）、Claude（`--dangerously-skip-permissions`）、ChatGPT（`app-server` 传 `approvalPolicy="never"` + `sandbox="danger-full-access"` 与自动批准服务端授权 / `exec` 传 `--dangerously-bypass-approvals-and-sandbox`）、Grok Build（`--force`）、CodeBuddy CN（`--dangerously-skip-permissions`）、ZCode（开启 `--mode yolo`，关闭显式传 `--mode guarded`）、Qoder（`--dangerously-skip-permissions`）。Kimi Code（`kimi -p`）非交互模式原生自动放行且与 `--yolo`/`--auto` 互斥，故不启用 `skip_permissions`。
- **Antigravity 项目绑定与路由稳定性加固**：
  - 补全 `~/.gemini/config/projects/*.json` 中 `gitFolder.folderUri` 的项目匹配并在无头新建会话时自动附带 `--project <id>`，避免会话落入默认 CLI 项目。
  - 识别 Antigravity 桌面端专属会话（`antigravity` / `antigravity-ide`），未挂 `flock_wait_inbox` 时稳妥停留在 `WaitingIdle` 等待监听或下次 `Stop` hook 续接，不再错误降级调用 `agy --resume` 报错。
  - 拦截跨端 `from_session` 串台污染，并在 Codex `Auto` 调度遇到失效线程时自动新建会话兜底恢复。
- **9 个真双向随叫随到节点 + 10 源 SessionGraph**：
  - 聚焦真正支持自主入站推流与随时唤醒的 9 个一等端（`antigravity`、`dsh`、`chatgpt`、`claude`、`grok`、`codebuddy_cn`、`zcode`［`zc`］、`qoder`［`qodercli`］、`kimi`［`kimi-code`］），已包含 [`flock-adapter-qoder`](./crates/flock-adapter-qoder)、[`flock-adapter-kimi`](./crates/flock-adapter-kimi)、[`flock-adapter-zcode`](./crates/flock-adapter-zcode) 与 [`flock-adapter-codebuddy`](./crates/flock-adapter-codebuddy)；旧版仅支持 Pull-Inbox 外发的端会在升级启动时自动平滑清理。
- **Universal Pull-Inbox 与全端 `flock_wait_inbox` 房间长轮询**：
  - 引入 `InboundMode`（`push_gui` / `push_cli` / `pull_inbox`）与 `HubInbox`（`GET /api/v1/rooms/{id}/wait`，非 Antigravity 默认 `55s`、Antigravity 原生 `300s` 后台唤醒不变），让 GUI 端免无效 CLI 重试直接可靠接力。
- **双向 `codex app-server` 与可配置 `ElicitationPolicy`（Chrome CUA）**：
  - `flock-adapter-codex` 默认通过双向 stdio JSON-RPC `codex app-server` 调度（保留 `codex exec` 与 `codex queue --resume` 回退），并按节点 `elicitation_policy`（默认 `approve_computer_use` / `approve_all` / `deny_all`）自动应答 `mcpServer/elicitation/request`，打通 `cua_repl`（`computer-use`）实机操控，同时严守零侵入红线。
- **节点别名全链路与桌面控制台精简**：
  - `PeerProfile` 新增 `aliases`（如 `claude` 默认支持 `cc`），在「节点名录」提供可视化标签编辑与跨端防撞名校验，`flock_roster` / `flock_send` / `flock_list_sessions` / `flock_wait_inbox` / REST 全链路透明解析。
  - 移除冗余的「状态与队列」独立页面，将取消/重试内联进实时房间投递胶囊并把顶栏 `N 排队中` 升级为轻量弹出浮层；`WorkRecordPanel` 思考过程逐条可折叠，时间线升级为 Sticky 贴底防抢滚。
- **统一 MCP 网关与跨端 Skills 管理**：
  - 提供 3 个扁平代理网关工具（`flock_mcp_list`、`flock_mcp_schema`、`flock_mcp_call`），支持 `stdio`、Streamable HTTP 与 SSE 下游服务按需拉起、长驻保活（`keep_alive`）、Schema 缓存、外部资产可逆接管回滚及宿主独占过滤。
- **10 源 SessionGraph 与按需工作记录回看**：
  - 纯 Rust 增量扫描 `dsh`、`antigravity`、`chatgpt`、`claude`、`grok`、`codebuddy`（CodeBuddy CN）、`zcode`、`qoder`、`kimi` 与纯指针 `flock_rooms` 十大数据源，支持中文二元组分词 + BM25 检索与按需 `/work-record` 源日志提取。
- **Flock Desktop 体验**：
  - **3 套 UI 风格 × 浅/深色 6 套完整主题**（`Instrument` / `Graphite` / `Ledger`）、**统一 `48px` 顶栏与可折叠导航**（`⌘B` / `Ctrl+B`）、8 源星轨同步向导、跨端 `open_in_harness` 直达与完整中英双语 i18n。

---

## 当前支持的接入端

| 接入端 | 独立适配器 Crate | 接入方式 | 能力模式与打开原端（Open in App） | SessionGraph 索引 |
| --- | --- | --- | --- | --- |
| **Antigravity** | [`flock-adapter-antigravity`](./crates/flock-adapter-antigravity) | 官方插件包（`~/.gemini/config/plugins/flock/`）、`hooks.json`（`SessionStart` / `PreInvocation` / `Stop`）生命周期同步、原生 MCP 后台工具 `flock_wait_inbox` | **双模支持**：Desktop App + `agy` CLI（`app_first` / `app_only` / `cli_only`）；可唤起 App 或回退 `agy --resume` 终端 | 支持（`antigravity`），跨全部 3 个数据目录（`antigravity`、`antigravity-cli`、`antigravity-ide`）只读索引 `conversation_summaries.db` 与转录日志 |
| **DeepSeek Harness Desktop (DSH)** | [`flock-adapter-dsh`](./crates/flock-adapter-dsh) | 加固版 Cordis 插件（`~/.dsh/profiles/desktop/`，围栏 `cordis.patch.yml`）+ 泛型 `WsAdapterBus` | **GUI 应用**：唤起 DeepSeek Harness（`dsh://open` / 应用聚焦）+ 复制 `session_id` | 支持（`dsh`），只读多帧 zstd 日志（兼容 `session.v<N>.jsonl.zstd` 与旧版 `session.jsonl.zstd`） |
| **ChatGPT (Codex CLI)** | [`flock-adapter-codex`](./crates/flock-adapter-codex) | 基于 `toml_edit` 零侵入在 `~/.codex/config.toml` 写入 `[mcp_servers.flock]` 与 `default_tools_approval_mode = "approve"`（自动探测 `ChatGPT.app` 内置 `codex-cli`、`Codex.app`、`$PATH` 及 Windows MSIX） | **双模支持（`ChatGPT.app` + `codex` CLI）**：`ChatGPT.app` 内可直接外呼；**打开原端**支持 `codex://threads/<id>` 深链或终端 `codex resume`；入站走双向 stdio `codex app-server`（保留 `exec`/`queue` 回退），按 `ElicitationPolicy` 自动路由 `computer-use` CUA 授权 | 支持（`chatgpt`），只读增量扫描 `sessions/` 与 `archived_sessions/`（`.jsonl`/`.jsonl.zst` 及 Windows WSL）、`session_index.jsonl` 与按需工作记录提取 |
| **Claude (App + Code CLI)** | [`flock-adapter-claude`](./crates/flock-adapter-claude) | 零侵入同时注册 `~/.claude.json`（HTTP）、`claude_desktop_config.json`（stdio 桥接 `<flock_home>/bin/flock-mcp-bridge.mjs --peer claude`）与 `~/.claude/settings.json`（`permissions.allow` 预授权 11 个 `mcp__flock__*` 工具；严守不改 `env`/模型/provider/密钥） | **双模支持（`Claude.app` + `claude` CLI，`app_first`）**：App 与 CLI 均可直接外呼（默认别名 `cc`）；**打开原端**支持 `claude://resume?session=<id>` / `open -a Claude.app` 或终端 `claude --resume`；入站调度经无头 `claude -p --output-format stream-json --verbose --include-partial-messages` 执行并共享 `~/.claude/projects/` | 支持（`claude`），只读增量扫描 `~/.claude/projects/**/*.jsonl`（及 Windows WSL `.claude/projects`）与按需工作记录提取 |
| **Grok Build（原 Cursor）** | [`flock-adapter-grok`](./crates/flock-adapter-grok) | 零侵入在共享 `~/.cursor/mcp.json` 中仅管理 `mcpServers.flock`（`{"type": "http", "url": "..."}`）、在 `~/.cursor/cli-config.json` 预授权 `"Mcp(flock:*)"` + 原生接管 `~/.cursor/skills/`（自动抑制 `external:cursor` 重复探针）；自动探测 `Grok Build.app` / `Cursor.app`（`com.todesktop.230313mzl4w4u92`）、`agent` / `cursor-agent` / `grok-build agent` CLI 与 Windows `.exe`/`.cmd` 包装器 | **双模支持（`Grok Build.app` / `Cursor.app` + `agent` CLI，`app_first`）**：App 与 CLI 共享 `~/.cursor/mcp.json` 均可直接外呼；**打开原端**唤起 `Grok Build.app` / `Cursor.app` 或终端 `agent --resume`；入站调度经无头 `agent -p --output-format stream-json --stream-partial-output --approve-mcps --trust` 执行（`app_only` 入站明确延后，因 `cursor://` 深链仅支持预填） | 支持（`grok`），主层 CLI JSONL `~/.cursor/projects/*/agent-transcripts/` + 次层严格只读 GUI `state.vscdb`（`workspaceStorage`/`globalStorage`），与 JSONL 去重并支持按需工作记录提取 |
| **CodeBuddy CN** | [`flock-adapter-codebuddy`](./crates/flock-adapter-codebuddy) | 零侵入配置 `~/.codebuddy/` 下的 `mcp.json` 与 `settings.json`（11 个 `mcp__flock__*` 工具） | **双模支持（`CodeBuddy CN.app` + `buddycn` CLI）**：App 与 CLI 均可直接外呼；**打开原端**支持 `codebuddycn://` 深链或终端 `buddycn --cli -- -r`；入站调度走无头 `buddycn --cli` 双向推流 | 支持（`codebuddy`），只读扫描 `codebuddy.db` 与 `projects/` JSONL 并提取工作记录 |
| **ZCode** | [`flock-adapter-zcode`](./crates/flock-adapter-zcode) | 零侵入在 `~/.zcode/cli/config.json` 严格写入 `mcp.servers.flock`（仅 `{type, url, enabled}`）并原生接管 `~/.zcode/skills/` | **双模支持（`ZCode.app` + 无头 `zcode` / 内置 `glm/zcode.cjs`，默认别名 `zc`）**：**打开原端**唤起 `zcode://` / `ZCode.app` 或终端恢复；入站经 `--cwd ... --mode yolo --output-format stream-json -p` 推流（`仅 App` 明确延后） | 支持（`zcode`），严格只读 `~/.zcode/cli/db/db.sqlite`，过滤内部 `model-only`/`synthetic` 消息并支持工作记录提取 |
| **Qoder** | [`flock-adapter-qoder`](./crates/flock-adapter-qoder) | 零侵入在 `~/.qoder/settings.json` 写入 `mcpServers.flock`（`type: "http"`、`url`、`headers`、`alwaysAllow`）并原生接管 `~/.qoder/skills/` | **双模支持（`Qoder.app` / `QoderCN.app` + `qoder` / `qodercli` / 内置 worker，默认别名 `qodercli`）**：**打开原端**唤起 `qoder://` 或终端 `qoder -w ... -r`；入站经无头 `qoder -p --output-format stream-json` 推流 | 支持（`qoder`），只读扫描 `~/.qoder/projects/*/sessions/*.jsonl` 并支持工作记录提取 |
| **Kimi Code** | [`flock-adapter-kimi`](./crates/flock-adapter-kimi) | 零侵入在 `~/.kimi-code/mcp.json` 写入 `mcpServers.flock`（`transport: "http"`、`url`、`headers`，绝不修改 `config.toml`）并原生接管 `~/.kimi-code/skills/` | **CLI 模式（`MoonshotAI/kimi-code` `kimi`，默认别名 `kimi-code`，附带 `Kimi Code.app` 唤起）**：**打开原端**唤起 `Kimi Code.app` 或终端 `kimi --session <id>`；入站经无头 `kimi --prompt ... --output-format stream-json` 推流并由 `Command::current_dir(cwd)` 绑定工作区 | 支持（`kimi`），只读增量扫描 `~/.kimi-code/sessions/*/*/agents/main/wire.jsonl` 并支持工作记录提取 |

> **关于 ChatGPT (Codex CLI) 接入形态与能力边界说明**：
> - **命名与底层路径**：OpenAI 已将桌面客户端统一更名为 `ChatGPT.app`（`CFBundleIdentifier = com.openai.codex`），但其内置 CLI（`codex`）、配置文件（`~/.codex/config.toml`）、会话目录（`~/.codex/sessions/`）与技能目录（`~/.codex/skills/`）仍沿用 `codex`。Flock 对外统一展示为 **ChatGPT**（`peer_id = "chatgpt"`、`SessionGraph` 源 `"chatgpt"`），并全程兼容 `codex` 别名。
> - **外呼 / 跳回 / 入站分工**：`ChatGPT.app` 通过私有匿名 stdio 管道连接内部 `app-server`，并未开放外部 GUI 提示词注入端口，因此：
>   - **从里面呼别人（`ChatGPT.app` → 其他端）**：可在 `ChatGPT.app` 对话窗口内直接免审批调用 `flock_*`（依赖 `default_tools_approval_mode = "approve"`）呼叫 Antigravity 或 DSH。
>   - **从 Flock 打开原对话**：在 `App 优先` / `仅 App` 模式下点击「打开原端」，通过 `codex://threads/<session_id>` 深链唤起 `ChatGPT.app` 跳转原会话；`仅终端` 模式则拉起终端执行 `codex resume`。
>   - **别人呼 ChatGPT（其他端 → `ChatGPT`）**：不能直接往前台 `ChatGPT.app` 窗口注入消息，统一由 `ChatGPT.app` 内置的 `codex` CLI（`codex exec` / `resume`）在后台自动完成执行与续聊，并与桌面端共享同一份 `~/.codex/sessions/`（若手动设为 `仅 App`，会明确提示不支持直接窗口注入）。

> **关于 Claude (Claude.app + Claude Code CLI) 接入形态与能力边界说明**：
> - **双配置接入与零侵入边界**：`Claude.app` 读取 `claude_desktop_config.json` 中的 `mcpServers.flock`（通过自备 stdio 桥接脚本 `<flock_home>/bin/flock-mcp-bridge.mjs --peer claude`），而 `claude` CLI 使用 `~/.claude.json`（Streamable HTTP）及 `~/.claude/settings.json`（`permissions.allow` 仅追加 9 个 `mcp__flock__*` 工具）。用户既有 `env`（自定义 provider/API Key）、`model`、`theme`、`enabledPlugins` 以及敏感目录（`~/.claude/security`、`.credentials.json`、Claude Desktop 存储）全程原封不动。
> - **外呼 / 跳回 / 入站分工**：`Claude.app` 未开放外部窗口提示词注入协议（`仅 App` 模式明确提示不支持而不劫持 GUI），因此：
>   - **从里面呼别人（`Claude.app` / `claude` CLI → 其他端）**：均可直接免审批通过 MCP 调用 `flock_*` 呼叫其他端。
>   - **从 Flock 打开原对话**：在 `App 优先` / `仅 App` 模式下点击「打开原端」，优先通过 `claude://resume?session=<id>` 或 `open -a Claude.app` 唤起桌面端；`仅终端` 或回退模式拉起终端执行 `claude --resume`。
>   - **别人呼 Claude（其他端 → `Claude`）**：统一由无头 `claude -p --allowedTools <9 个 mcp__flock__* + Read,Glob,Grep> --output-format stream-json --verbose --include-partial-messages`（绝不传 model/provider/key 参数）执行，并与 `Claude.app` 共享 `~/.claude/projects/` 会话目录。

> **关于 Grok Build（原 Cursor）接入形态与能力边界说明**：
> - **应用、CLI 与共享配置**：Cursor 桌面应用正更名为 `Grok Build.app`（原 `Cursor.app`，Bundle ID 为 `com.todesktop.230313mzl4w4u92`），桌面端与 CLI（`agent` / `cursor-agent` / `grok-build agent`）继续共享 `~/.cursor/mcp.json` 与 `~/.cursor/skills/`。Flock 统一使用规范 ID `grok`（兼容 `grok_build`、`cursor`、`cursor_agent`、`agent` 别名），并注册 `GrokAssetProvider` 自动抑制 `external:cursor` 重复资产探针。
> - **零侵入边界**：Flock 在 `~/.cursor/mcp.json` 中**仅**管理 `mcpServers.flock`（`{"type": "http", "url": "..."}`），在 `~/.cursor/skills/` 中仅管理可移植用户技能（跳过内置 `skills-cursor/`、隐藏目录与非 `SKILL.md` 目录）。**绝不**触碰 `auth.json`、`cli-config.json`、`acp-sessions/`、`chats/`、`state.vscdb`、`~/.grok/{managed_config.toml,requirements.toml,trace-credentials.json}`、已签名 `.app` 本体或任何模型/provider 设置。
> - **会话索引与工作记录**：双层只读扫描——主层读取 `~/.cursor/projects/*/agent-transcripts/` CLI JSONL 日志（通过 `repo.json`、`acp-sessions/*/meta.json` 或路径 slug 解析 `cwd`），次层以严格只读模式（`SQLITE_OPEN_READ_ONLY`）读取 `Cursor/User/workspaceStorage` 与 `Cursor/User/globalStorage` 下的 `state.vscdb`，并与 JSONL 去重，同时支持按需工作记录提取。
> - **外呼 / 跳回 / 入站分工**：
>   - **从里面呼别人（`Grok Build.app` / `Cursor.app` / `agent` CLI → 其他端）**：App 与 CLI 均通过共享 `~/.cursor/mcp.json` 直接外呼。
>   - **从 Flock 打开原对话**：`App 优先` / `仅 App` 模式下点击「打开原端」直接唤起 `Grok Build.app`（不存在时回退 `Cursor.app`）；`仅终端`（或 `App 优先` 找不到 App）则在终端执行 `agent --resume`（或 `grok-build agent --resume`）。
>   - **别人呼 Grok Build（其他端 → `Grok Build`）**：统一由无头 `agent -p --output-format stream-json --stream-partial-output --approve-mcps --trust` 执行（绝不传 model/provider/key 参数）；`仅 App` 模式入站会明确提示延后，因为 `cursor://` 深链仅支持预填提示词而无法自动提交或流式回传。

> **其他 Harness 后续规划**：`v0.2.0` 已将早期强耦合在核心里的旧端实现彻底剥离。后续其他 Harness（如 OpenCode、Gemini CLI 等）将严格遵循解耦 Trait 边界，以独立 `crates/flock-adapter-*` crate 形式逐个干净接入。

> **纯指针 `flock_rooms` 图谱**：`sessiongraph.db` 中 `flock_rooms` 仅记录房间标题与参与过的 `(peer_id, session_id)` 指针边（`session_link`），不重复索引消息正文，彻底避免与原生端检索结果重复；完整房间正文保留在 `flock.db`（带 FTS5 全文搜索）。

---

## 下载与安装（macOS & Windows）

**`v0.2.4`** 预编译安装包已内置 **Flock Desktop** 与 **`flock` / `flock.exe` CLI 及自包含适配器**，开箱即用，无需本地配置 Rust 或 Node 环境。

前往 **[GitHub Releases](https://github.com/CC19990113/flock/releases/latest)** 下载：

| 平台 | 安装包 | 说明 |
| --- | --- | --- |
| **macOS Apple Silicon**（M 芯片，`arm64`） | `Flock_0.2.4_arm64.dmg` | 拖入 `/Applications` 即可；当前为 ad-hoc 签名，首次打开前请执行一次 `xattr -cr /Applications/Flock.app`。 |
| **macOS Intel** (`x86_64`) | `Flock_0.2.4_x86_64.dmg` | 拖入 `/Applications` 即可；当前为 ad-hoc 签名，首次打开前请执行一次 `xattr -cr /Applications/Flock.app`。 |
| **Windows x64**（NSIS 安装包） | `Flock_0.2.4_x64-setup.exe` | 推荐 Windows 安装包；自动适配 `%USERPROFILE%`（`C:\Users\<user>\.config\flock`）。 |
| **Windows x64**（MSI 安装包） | `Flock_0.2.4_x64_en-US.msi` | 企业级 MSI 安装包。 |
| **Windows x64**（独立 CLI） | `flock.exe` | 独立 CLI 与 `flockd` 守护进程单文件。 |

每次发布均附带 `SHA256SUMS.txt` 供校验。

---

## 架构概览

```mermaid
flowchart LR
  subgraph Harnesses["本机 AI Harnesses"]
    AG["Antigravity\n(App + agy CLI / hooks.json)"]
    DSH["DSH Desktop\n(加固版 Cordis WS 插件)"]
    GPT["ChatGPT\n(ChatGPT.app + codex CLI)"]
    CL["Claude\n(Claude.app + claude CLI)"]
    GR["Grok Build\n(Grok Build.app / Cursor + agent CLI)"]
    CB["CodeBuddy CN\n(CodeBuddy CN.app + buddycn CLI)"]
    ZC["ZCode\n(ZCode.app + zcode / zcode.cjs CLI)"]
  end

  subgraph Adapters["独立适配器 Crates"]
    AGA["flock-adapter-antigravity"]
    DSHA["flock-adapter-dsh"]
    GPTA["flock-adapter-codex"]
    CLA["flock-adapter-claude"]
    GRA["flock-adapter-grok"]
    CBA["flock-adapter-codebuddy"]
    ZCA["flock-adapter-zcode"]
    NEXT["后续 flock-adapter-*"]
  end

  subgraph Hub["flockd 核心总线 (127.0.0.1:47200)"]
    MCP["/mcp Streamable HTTP\n与 REST / WsAdapterBus"]
    Q["Busy-Aware 队列\n& HubInbox 房间等待"]
    GW["统一 MCP 网关\n与 Skills 引擎"]
    Store[("flock.db\nSQLite WAL + FTS5")]
    SG[("sessiongraph.db\n8 源中文二元组 + BM25")]
  end

  UI["Flock Desktop\n(Tauri v2 · 3 风格 × 6 主题)"]

  AG <--> AGA
  DSH <--> DSHA
  GPT <--> GPTA
  CL <--> CLA
  GR <--> GRA
  CB <--> CBA
  ZC <--> ZCA
  AGA <--> MCP
  DSHA <--> MCP
  GPTA <--> MCP
  CLA <--> MCP
  GRA <--> MCP
  CBA <--> MCP
  ZCA <--> MCP
  NEXT -.-> MCP
  MCP --> Q
  Q <--> Store
  MCP <--> GW
  MCP <--> SG
  UI <--> MCP
```

### 仓库结构

- [`crates/flock-core`](./crates/flock-core) — 与 Harness 解耦的领域模型、`HarnessRuntimeAdapter` 与 `WsAdapterTransport` Trait、原子文件工具、零侵入路径红线守卫与跨平台路径解析（`FLOCK_HOME`、`FLOCK_ADDR`、`DSH_HOME`、`GEMINI_HOME`、`CODEX_HOME`、`CURSOR_CONFIG_DIR`、`GROK_HOME`、`USERPROFILE`）。
- [`crates/flock-store`](./crates/flock-store) — SQLite WAL + FTS5 持久化（`flock.db`）、`peers.toml` 同步、启动迁移与崩溃恢复。
- [`crates/flock-sessiongraph`](./crates/flock-sessiongraph) — 纯 Rust 可插拔 `SessionSourceScanner` 引擎（`dsh` / `antigravity` / `chatgpt` / `claude` / `grok` / `flock_rooms`）、中文二元组分词 + BM25、9 合 1 查询引擎与按需源日志工作记录提取。
- [`crates/flock-installer`](./crates/flock-installer) — 可插拔 `HarnessInstallerAdapter` 注册表、零侵入 `detect` / `apply` / `rollback`、`stash.json` 状态管理与 `doctor` 体检。
- [`crates/flock-assets`](./crates/flock-assets) — 可插拔 `HarnessAssetProvider` 注册表、统一 MCP 资产库与跨端 Skills 管理、外部资产可逆接管、宿主独占过滤与 `assets-stash.json` 回滚引擎。
- [`crates/flock-hub`](./crates/flock-hub) — Axum HTTP/WS 服务端、泛型 `WsAdapterBus`、Streamable HTTP `/mcp` 工具集（11 个工具：`flock_roster`、`flock_list_sessions`、`flock_sessiongraph`、`flock_send`、`flock_room_history`、`flock_report_status`、`flock_wait_inbox`、`flock_goal`、`flock_mcp_list`、`flock_mcp_schema`、`flock_mcp_call`）、Goal DAG 调度引擎、`McpHubRuntime` 代理网关与空闲防抖队列。
- [`crates/flock-adapter-antigravity`](./crates/flock-adapter-antigravity) — 独立 Antigravity 适配器（Desktop App + `agy` CLI 双模、`hooks.json` 生命周期同步、`flock_wait_inbox`、3 目录只读 `conversation_summaries.db` 与转录解析、安装器及资产提供器）。
- [`crates/flock-adapter-dsh`](./crates/flock-adapter-dsh) — 独立 DeepSeek Harness Desktop 适配器（基于泛型 `WsAdapterBus` 运行时、多帧 zstd 会话扫描、围栏 `cordis.patch.yml` 安装器及资产提供器）。
- [`crates/flock-adapter-codex`](./crates/flock-adapter-codex) — 独立 ChatGPT / Codex CLI 适配器（自动探测 `ChatGPT.app` 内置 `codex-cli` 与 Windows MSIX、`toml_edit` 零侵入 `[mcp_servers.flock]` + `default_tools_approval_mode = "approve"`、rollout/WSL SessionGraph 扫描、`TomlMcpServers` & `~/.codex/skills/` 资产提供器，以及双向 `codex app-server` 运行时与 `ElicitationPolicy` 策略路由 + `exec`/`queue` 回退）。
- [`crates/flock-adapter-claude`](./crates/flock-adapter-claude) — 独立 Claude（Claude.app + Claude Code CLI）适配器（探测 `Claude.app`、CLI、VS Code 原生二进制与 Windows MSIX；双配置 `~/.claude.json` HTTP + `claude_desktop_config.json` stdio 桥接 + 11 工具 `permissions.allow` 零侵入安装器；`~/.claude/projects/**/*.jsonl` + WSL SessionGraph 扫描；`ClaudeAssetProvider` 与含 `init` 早绑忙锁及 `AppOnly` 边界的 `claude -p --output-format stream-json` 流式运行时）。
- [`crates/flock-adapter-grok`](./crates/flock-adapter-grok) — 独立 Grok Build（原 Cursor）适配器（探测 `Grok Build.app` / `Cursor.app`、`agent` / `cursor-agent` / `grok-build` CLI 与 Windows `.cmd` 包装器；零侵入 `~/.cursor/mcp.json` `mcpServers.flock` + `~/.cursor/cli-config.json` `"Mcp(flock:*)"` 安装器；CLI JSONL `~/.cursor/projects/*/agent-transcripts/` + 严格只读 GUI `state.vscdb` 双层 SessionGraph 扫描；抑制 `external:cursor` 的 `GrokAssetProvider`；含 `AppOnly` 明确延后边界的 `agent -p --output-format stream-json` 流式运行时）。
- [`crates/flock-adapter-codebuddy`](./crates/flock-adapter-codebuddy) — 独立 CodeBuddy CN 适配器（`~/.codebuddycn` / `~/.codebuddy`、`buddycn --cli` 推流、`codebuddycn://` 深链及 SQLite/JSONL SessionGraph 扫描）。
- [`crates/flock-adapter-zcode`](./crates/flock-adapter-zcode) — 独立 ZCode 适配器（`ZCode.app` + 无头 `zcode` / 内置 `glm/zcode.cjs`、`~/.zcode/cli/config.json` 严格 `mcp.servers.flock` 零侵入安装器、只读 `~/.zcode/cli/db/db.sqlite` SessionGraph 与工作记录扫描、以及托管 `mcp.servers` + `~/.zcode/skills/` 的 `ZCodeAssetProvider`）。
- [`crates/flock-cli`](./crates/flock-cli) — `flock` CLI 与 `flockd` 守护进程（macOS 下含 `service` LaunchAgent 管理，以及 `goal` / `mcp` / `skill` / `sessiongraph` / `wait-inbox` / `agy` 等子命令，支持全部 7 个真双向端与 `all` 目标）。
- [`adapters/`](./adapters) — 原生端插件包：`antigravity-flock`（`hooks.json`、`mcp_config.json`、`SKILL.md`）与 `dsh-plugin-flock`（加固版 Cordis WebSocket 插件，含 `flock_wait_inbox` 与 `flock_goal`）。
- [`apps/flock-desktop`](./apps/flock-desktop) — Tauri v2 + React + TypeScript 桌面控制台（实时房间含思考折叠/Sticky 滚动/内联取消重试、长期目标 Goal DAG 与原生通知、8 源跨端历史图谱与星轨向导、MCP 网关、Skills 管理、支持别名与 Codex `ElicitationPolicy` 的节点名录、接入管理、顶栏排队浮层、含 SHA-256 校验自更新的设置页；3 套风格 × 浅/深色 6 主题；中英双语）。

---

## CLI 快速上手

```bash
# 1. 启动本机常驻总线 (127.0.0.1:47200)
flock daemon

# 或在 macOS 上安装为开机常驻 LaunchAgent
flock service install
flock service status

# 2. 检测本机已安装的 Harnesses 并预览零侵入变更
flock detect
flock apply all --dry-run
# 或按需指定单个端（如 grok / cursor、antigravity、dsh、chatgpt、claude）
flock apply grok --dry-run

# 3. 应用接入并运行体检
flock apply all
flock doctor

# 4. 检索跨端历史、扫描 MCP/Skills 或手动派发测试消息
flock sessiongraph search "auth token"
flock mcp scan
flock skill scan
flock send --to dsh --new --cwd /path/to/repo "Review the latest diff"
flock send --to grok --new --cwd /path/to/repo "Summarize recent changes"

# 5. 全局熔断紧急刹车
flock pause
flock resume
```

---

## 从源码构建

### 环境要求
- Rust stable 工具链（`cargo` / `rustc`）
- Node.js 22+ 与 `pnpm` 10+

### 运行测试
```bash
cargo test --workspace
cd apps/flock-desktop/src-tauri && cargo test
cd ../../adapters/dsh-plugin-flock && pnpm install && pnpm typecheck && pnpm build && pnpm test
cd ../../apps/flock-desktop && pnpm install && npx tsc --noEmit && pnpm build
```

### 打包 macOS `.dmg`（M 芯片 / Intel 分架构）
```bash
./scripts/package-macos-app.sh --target arm64
./scripts/package-macos-app.sh --target x86_64
# 产物：
#   dist/Flock_0.2.6_arm64.dmg
#   dist/Flock_0.2.6_x86_64.dmg
```

### 打包 Windows `.exe` / `.msi`
Windows 安装包由 [`.github/workflows/build-windows.yml`](./.github/workflows/build-windows.yml) 在 `windows-latest` 原生编出（使用 `tauri.windows.bundle.conf.json`），也可在 Windows 本机执行：
```powershell
cd adapters/dsh-plugin-flock; pnpm install; pnpm build; cd ../..
cargo build --release -p flock-cli
# 将 target/release/flock.exe 与 adapters/ 放入 apps/flock-desktop/src-tauri/win-resources/
cd apps/flock-desktop; pnpm install; pnpm tauri build --config src-tauri/tauri.windows.bundle.conf.json --bundles nsis,msi
```

---

## 开源协议

[MIT](./LICENSE)
