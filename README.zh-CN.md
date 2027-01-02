# Flock

[English](./README.md) | 简体中文

[![License: MIT+NO CLAUDE](https://img.shields.io/badge/License-MIT%2BNO%20CLAUDE-blue.svg)](./LICENSE)
[![npm: flock-hub](https://img.shields.io/npm/v/flock-hub.svg?label=npm%20flock-hub)](https://www.npmjs.com/package/flock-hub)
[![Rust](https://img.shields.io/badge/Rust-Edition%202024-orange.svg)](./Cargo.toml)
[![Tauri v2](https://img.shields.io/badge/Desktop-Tauri%20v2-24C8DB.svg)](./apps/flock-desktop/src-tauri/tauri.conf.json)
[![Platforms](https://img.shields.io/badge/Platform-macOS%20arm64%2Fx64%20%7C%20Windows%20x64%20%7C%20Linux%20CLI-lightgrey.svg)](https://github.com/CC19990113/flock/releases/latest)

![Flock — 本地优先的多端编码 Agent 自主协作总线，蓝紫流光鸟群沿神经网络光波协同飞翔](./docs/assets/01-hero-banner.png)

**Flock** 是本地优先、零侵入的 **多端编码 Agent 自主协作总线**，同时提供 **跨机互联（Remote Federation）**、**跨端历史图谱（SessionGraph）** 与 **统一 MCP / Skills 资产中心**。

很多开发者同时使用 Antigravity、Claude、ChatGPT / Codex、Grok Build、DSH、Qoder、Kimi 等多个工具，甚至在 macOS 与 Windows 多台机器间切换——但它们彼此孤立：历史上下文不通、MCP 与 Skills 重复配置、更无法互相分派任务。

Flock **不是又一个聊天聚合壳**。它保留你熟悉的原生工作流，只让各个 Agent 自主查清彼此的工作区与历史会话，按需**复用已有会话（`Existing`）或新建工作区会话（`New { cwd }`）**直接协作，并通过空闲防抖队列安全投递。

> **架构一览** · **9** 个双向节点 · **10** 个 SessionGraph 来源 · **15** 个 Hub MCP 工具 · `crates/` 下 **18** 个 Rust 模块（9 个核心模块和 9 个适配器） · 桌面与 Web 控制台共 **10** 个视图

---

## 30 秒看懂它怎么工作

在任意一端对话框里，直接让当前 Agent 去调另一端（本机或远端机器）干活：

- **即兴跨端协作**：例如在 Antigravity 里说「让 `cc` 审一下这个仓库最新 diff，顺便让 `win:codex` 在 Windows 机上验证构建」——当前 Agent 通过 `flock_roster` / `flock_list_sessions` / `flock_sessiongraph` 定位节点与历史上下文，用 `flock_send` 投递并通过 `flock_wait_inbox` 拿回结果；Flock Desktop 的「实时房间」作为纯只读观测台全程流式直播。
- **长期目标自动推进（Goal DAG）**：复杂任务无需额外 Leader 模型。发起端通过 `flock_goal` 提交扁平 `blocked_by` 依赖图，不同工作区自动并行执行、同工作区靠事务锁互斥；含 `verify_cmd` 的命令默认拦截在人类专属审批门禁，批准后全自动跑到终态。

```mermaid
flowchart LR
  U["你在任意一端提问\n(本机或跨机)"] --> A["发起端 Agent\n(查名录 / 搜历史 / 派任务)"]
  A -- "flock_send / flock_goal" --> H["flockd 本地总线\n(空闲防抖队列 · Goal DAG · 联邦路由)"]
  H -- "复用会话或新建 cwd 会话" --> B["目标端 Agent\n(本机 9 端或 prefix:peer 远端)"]
  B -- "流式输出 / 汇报结果" --> H
  H -- "flock_wait_inbox 唤醒" --> A
  H -. "只读流式观测 / 人工审批" .-> UI["Flock Desktop\n(10 视图控制台)"]
```

---

## 核心能力

### 1. Agent 自主协作与空闲防抖队列
- **自主发现**：通过 `flock_roster`、`flock_list_sessions` 与 `flock_sessiongraph` 识别在线节点、自定义别名（如 `claude` → `cc`、`chatgpt` → `codex`）与过往工作区上下文。
- **忙时排队 + 空闲防抖**：目标忙碌时自动入队，空闲后合并防抖（默认 `2000ms`）再投递，并内置跳数护栏、防回声与全局一键熔断。
- **统一长轮询唤醒**：`flock_wait_inbox` 统一覆盖 `session_id`（Antigravity 原生后台 `300s`）、`room_id` 与 `goal_id`（最高 `1800s`），SSE 会话关闭空闲误杀，超时返回附带 `status_snapshot` 便于续等。

![多端 Agent 自主互调协作环：发光流体鸟在各个编码终端节点之间传递消息与协同工作](./docs/assets/02-agents-calling.webp)

### 2. 确定性长期目标编排（Goal DAG）
- **[多轮任务（Loop）](./docs/goal-loop.md)** 支持在一个节点内交接、轮换角色和独立验收。由 Peer 创建的 Loop 均需人工审批。
- **零额外规划模型**：任何一端都能作为 `origin_peer` 提交 `blocked_by` 依赖图；跨目标原子锁（`goal_locks`）确保同工作区串行、异工作区并行。
- **可控长跑机制**：支持父子嵌套 Goal、`needs_input` 人工答复精准续跑原 Worker 会话、`renew_lease` 续租与失败 `retry`。
- **人类专属命令审批门禁**：非人类发起且包含 `verify_cmd` 的目标自动停在 `pending_approval`，仅限人类在桌面端或 CLI 审批（支持 `--skip-verify` 拒绝命令、仅跑任务），防止 Peer 伪造自批。

### 3. 原生跨机互联（Remote Federation）
- **一键双向邀请码 + 内置 Iroh P2P 穿透**：基于按需下载的 `flock-iroh-gateway` 零 TUN 网关与 10 分钟一次性 `flock-invite://v1/...` 连接码，粘贴一次自动完成双向绑定与节点同步（`ALPN_PAIRING` / HTTP/HTTPS 双支持）；桌面端「跨机互联」已拆分为 **电脑互连 / 云端 AI 接入 / 高级设置** 3 个清晰 Tab，并暴露 `GET /api/v1/federation/skill` 云端接入引导（`CloudPull`）。
- **云端 AI（Muse / ChatGPT Dot / GPTBots.ai）**：遵循 [Cloud Peer 协议](./adapters/cloud-peer-flock/SKILL.md) 与 [云端接入指南](./docs/cloud-bridge.md)。GPTBots.ai 支持 `flock cloud-bridge` 本地桥接及 [OpenAPI 工具](./adapters/gptbots-flock/openapi.json) 派任务；**ChatGPT Dot** 的自动任务每小时最多运行 2 次——非 Dot 发起的任务每半小时检查一次收信箱（消息在 `cloud:inbox` 持久排队），Dot 主动发起的任务可直接长轮询对应房间实时获取回复。
- **[Windows 智能体桥接器](./adapters/windows-agent-bridge/README.md)** 提供可选的 OMP 和 Pi 本地 MCP 工具及 Hermes 只读检测。参阅 [ngrok 配置指南](./adapters/windows-agent-bridge/docs/ngrok-guide.md)，了解如何审核权限受限的 CloudPull 端点。
- **局域网与隧道支持**：支持 UDP `:47201` 局域网发现、6 位验证码配对和带身份验证的隧道（`https://` / `wss://`），可配置主备 URL，过滤代理 TUN 假 IP（`198.18.0.0/15`）。参见 [macOS 联邦排障](./docs/federation-protocol.md#macos-部署与排障)。
- **[自建 WSS 盲转发中继](./docs/relay.md)**：在禁用 UDP 的网络中，两端仅需出站 TCP 443。通过 `flock relay` 提供中继，双方配置 `flock federation config --relay-url wss://relay.example.com` 后可用一次性邀请码配对，已配对节点也可自动回退。中继默认关闭，业务帧端到端加密。
- **透明远端协同**：已配对机器的节点以 `<prefix>:<peer>`（如 `win:claude`）挂载到本地名录，原生支持跨机房间镜像、`flock_sessiongraph(node="all")` 联邦检索以及带任务级 `workspace_path` 的跨机 Goal DAG。

![跨机互联与 Cloud Peer 协同：Windows 与 macOS 双机通过云端通道与 Flock 信使鸟双向同步](./docs/assets/03-dual-machine-cloud.webp)

### 4. 10 源跨端历史图谱（SessionGraph & Memory v2）
- 纯 Rust 只读增量索引 9 个接入端的原生会话记录与纯指针 `flock_rooms`（不重复复制消息正文，完整房间消息保存在 `flock.db` FTS5）。
- 内置中文二元组分词 + BM25 排序，支持按需提取原始工作记录（`/work-record`），帮助 Agent 在派活前先对齐历史上下文。
- [SessionGraph 与 Flock Memory v2](./docs/sessiongraph.md) 介绍 L1–L4 检索、Markdown Vault 编辑、Auto-Dream 预演和 `flock_memory`。执行 [v4→v7 迁移](./docs/sessiongraph.md#从-v4-到-v7)前，先检查 [`scan_with_health` 与 Hub 扫描限制](./docs/sessiongraph.md#扫描健康状态)。
- [记忆模型与检索](./docs/memory-models.md)介绍如何试用离线检索、安装 ONNX 模型、选择要建立向量索引的历史工作区，以及预览精炼建议。
- 跨机权限与排序见[联邦协议](./docs/federation-protocol.md)。macOS 和 Windows 更新、`flock doctor` 的六项会话记忆检查与索引维护见[运维手册](./docs/operations-runbook.md)。

### 5. 统一 MCP 网关与 Skills 资产中心
- 通过 3 个扁平代理工具（`flock_mcp_list` / `flock_mcp_schema` / `flock_mcp_call`）统一代理下游 `stdio`、Streamable HTTP 与 SSE MCP 服务，避免在 9 个客户端里重复维护配置。
- 支持按需拉起、默认 `600s` 空闲自动回收与按服务长驻保活（`keep_alive`）、Schema 缓存、外部已有资产可逆接管回滚及宿主独占不可移植过滤。

### 6. 桌面端、内嵌 Web 控制台与隔离运行日志
- **Flock Desktop（Tauri v2 + React）**：提供 10 个视图（实时房间、长期目标、跨端历史检索、节点名录、跨机互联、接入管理、MCP、Skills、日志、设置）；支持只读流式直播、可折叠思考步骤、Sticky 贴底滚动、内联取消/重试、`open_in_harness` 直达原端、3 套风格（`Instrument` / `Graphite` / `Ledger`）× 浅/深 6 主题、`48px` 可折叠导航（`⌘B` / `Ctrl+B`）与中英双语。
- **内嵌纯回环 Web 控制台（`flock web` / `flock ui`）**：独立 `flock` CLI 内嵌完整前端（零外部文件依赖），仅放行本机回环 `Host`（非回环一律 `403`），通过 30 秒一次性 `?code=` 兑换会话令牌（永不在 URL 中暴露永久 `admin.token`），无头服务器可加 `--no-open` 配合 SSH `-L` 端口转发使用。
- **软件更新**：Desktop 自动检查更新，用户发起安装后验证同标签的 `SHA256SUMS.txt` 并执行平台检查。Windows 使用 NSIS `/S` 静默安装。macOS 核验 Apple 团队身份，在目录可写时替换应用并重启服务。参见[更新通道与启动同步](./docs/operations-runbook.md#desktop-更新决策)。独立 CLI 的 `flock self-update --check` 仅检查新版。`flock self-update` 校验归档并替换可执行文件，替换失败时尝试恢复备份。
- **隔离运行日志（`logs.db`）**：独立 `$FLOCK_HOME/logs/logs.db` 记录 CLI / MCP / Hook / Worker 调用与守护进程日志（默认保留 3 天，Hook 保留 24 小时；条目上限非 Hook `2000` / Hook `300`），全链路密钥脱敏，支持级别筛选与游标分页。

<details>
<summary>展开查看 Hub 的 15 个 MCP 工具</summary>

下表列出 16 个 Hub 工具。可用工具及预授权范围取决于安装版本和接入端。下文提到的 11 项默认预授权清单不含 `flock_memory` 和 `flock_workspace`。

| 工具名 | 作用 |
| --- | --- |
| `flock_roster` | 查询已注册节点（含远端节点）、在线状态、别名、入站模式与权限 |
| `flock_list_sessions` | 查询指定节点的实时与历史会话（含空闲/忙碌状态与工作区路径） |
| `flock_sessiongraph` | 跨端与跨机历史检索（`search` / `recall` / `session` / `event` / `trace` / `timeline` / `workspaces` / `status` / `touched` / `index`，支持 `node` 参数） |
| `flock_memory` | 通过 [9 个动作](./docs/sessiongraph.md)分层检索历史、生成启动上下文和管理本机 Markdown 笔记 |
| `flock_send` | 非阻塞向一个或多个节点（或 `human`）发送消息，触发排队与空闲防抖投递 |
| `flock_wait_inbox` | 全端统一长轮询等待房间回复、Goal 进展或 Antigravity 原生后台唤醒 |
| `flock_room_history` | 读取指定协作房间的近期消息记录与元数据 |
| `flock_report_status` | 手动上报当前会话运行状态（生命周期 Hook 不可用时的兜底） |
| `flock_goal` | 创建与管控多端 Goal DAG（`create` / `get` / `report` / `control`） |
| `flock_workspace` | 预览和管理跨机工作区投影、比较改动并查看存储情况 |
| `flock_mcp_list` | 列出网关授权给当前端的下游 MCP 服务及缓存工具清单 |
| `flock_mcp_schema` | 获取指定下游 MCP 工具的完整 `inputSchema` 与描述 |
| `flock_mcp_call` | 经统一网关代理调用下游 MCP 工具 |
| `flock_worktree` | 创建、检查、合并和清理 Git 工作区 |
| `flock_schedule` | 定时发送房间消息、立即执行任务和查询运行记录 |
| `flock_request_approval` | 在 Flock 房间内发起人工审批并等待批准/拒绝或超时结果 |

</details>

### 7. Room Chat 与 `flock worktree`

点击主窗口顶部的「项目」打开项目中心。首次使用时，在「可选模块」安装或启用 Worktree，然后选择「添加项目」，填入 Hub 所在机器上的 Git 仓库根目录。确认预览后点击「创建工作树」，Flock 会新建 `flock/<名称>` 分支和独立的工作目录。未提交的改动留在原目录，默认不复用构建产物。

通过项目名、路径、分支、房间、目标、任务或 Agent 查找项目。点击「需关注」查看要回答、审核或排查的任务。在「工作树」里可以为同一仓库新建工作树，也可以选定工作树来新建房间或目标。任务里提到的 [GitHub PR](./docs/github-pr-intake.md) 可以直接填入 PR 栏。

用 `@peer` 向指定成员发送消息，省略时默认广播给全体成员。Room Chat 会复用各节点在房间中的已有会话。并行构建时，为每个任务分配独立工作区，通过写时复制克隆 `target`，避免争用同一把 Cargo 构建锁。

可用 `flock worktree` 命令或 `flock_worktree` 工具管理工作区。创建房间、配置构建产物和预览清理的步骤见 [Room Chat 与工作区指南](./docs/worktree.md)。

### 8. 房间定时任务（Scheduled Tasks）

用 `flock schedule` 或 `flock_schedule` 按指定时间、固定间隔或五字段 cron 发送房间消息。可以复用一个房间，也可以每次新建。选中两个 ChatGPT 会话和一个 Kimi 会话，同一条消息会分别派发给这三个会话。路由、时区和运行记录见[房间定时任务指南](./docs/schedules.md)。

---

## 支持的接入端（10 端 / 11 源）

| 接入端 | `peer_id` / 默认别名 | 运行形态与原端跳转 | SessionGraph 源 |
| --- | --- | --- | --- |
| **Antigravity** | `antigravity` | Desktop App + `agy` CLI（支持 `--project` 绑定） | `antigravity`（3 目录只读 DB + 转录） |
| **DSH Desktop** | `dsh` | GUI App（Cordis WS 双向推流，`dsh://open`） | `dsh`（多帧 zstd 日志） |
| **ChatGPT / Codex** | `chatgpt` / `codex` | `ChatGPT.app` 外呼 + `codex app-server` 双向入站（`codex://threads/<id>`） | `chatgpt`（rollout `.jsonl`/`.zst` + WSL） |
| **Claude** | `claude` / `cc` | `Claude.app` + 无头 `claude -p` 流式入站（`claude://resume`） | `claude`（`~/.claude/projects/` + WSL） |
| **Grok Build（原 Cursor）** | `grok` | `Grok Build.app` / `Cursor.app` + 无头 `agent -p` 流式入站 | `grok`（CLI JSONL + 只读 `state.vscdb` 去重） |
| **CodeBuddy CN** | `codebuddy_cn` | `CodeBuddy CN.app` + 无头 `buddycn --cli`（`codebuddycn://`） | `codebuddy`（`codebuddy.db` + `projects/`） |
| **ZCode** | `zcode` / `zc` | `ZCode.app` + 无头 `zcode` / 内置 `glm/zcode.cjs`（`zcode://`） | `zcode`（只读 `db.sqlite`，过滤内部消息） |
| **Qoder** | `qoder` / `qodercli` | `Qoder.app` / `QoderCN.app` + 无头 `qoder -p`（`qoder://`） | `qoder`（`projects/*/sessions/*.jsonl`） |
| **Kimi Code** | `kimi` / `kimi-code` | 无头 `kimi --prompt` 流式入站 + `Kimi Code.app` 唤起 | `kimi`（`wire.jsonl`，过滤 `<system-reminder>`） |
| **Pi** | `pi` | 无头 `pi -p --mode json` 流式入站 | `pi`（JSONL v3） |

> **能力边界说明**：
> - `ChatGPT.app`、`Claude.app`、`Grok Build.app` 与 `ZCode.app` 未开放外部 GUI 提示词提交协议：**App 内直接外呼**、**打开原端优先深链跳回 App**、**入站协作统一走共享会话目录的无头 CLI**（设为 `仅 App` 时明确提示不支持窗口注入）。
> - 所有 CLI 入站端均支持 **活动重置空闲超时**（有流式输出即重置，非固定 300s 墙钟），且免审批开关 `skip_permissions` **默认关闭**（可按端在桌面端开启）。
> - 第 10 个 SessionGraph 源为纯指针 `flock_rooms`，仅记录房间标题与 `(peer_id, session_id)` 关联边。

<details>
<summary>展开查看各端零侵入配置路径、<code>skip_permissions</code> 参数与适配器 Crate</summary>

| 接入端 | 适配器 Crate | 零侵入写入范围 | `skip_permissions` 开启行为 |
| --- | --- | --- | --- |
| **Antigravity** | [`flock-adapter-antigravity`](./crates/flock-adapter-antigravity) | `~/.gemini/config/plugins/flock/`、`hooks.json`、`flock-mcp-bridge.mjs` | `--mode auto --dangerously-skip-permissions` |
| **DSH Desktop** | [`flock-adapter-dsh`](./crates/flock-adapter-dsh) | Cordis WS 插件 + `cordis.patch.yml` 围栏块 | —（GUI WS 协议） |
| **ChatGPT / Codex** | [`flock-adapter-codex`](./crates/flock-adapter-codex) | `toml_edit` 维护 `~/.codex/config.toml` 的 `[mcp_servers.flock]` 与 `default_tools_approval_mode = "approve"`；入站支持 `ElicitationPolicy`（含 CUA）与 `exec`/`queue` 回退 | `approvalPolicy="never"` + `sandbox="danger-full-access"` |
| **Claude** | [`flock-adapter-claude`](./crates/flock-adapter-claude) | `~/.claude.json`（HTTP）+ `claude_desktop_config.json`（stdio 桥接）+ `~/.claude/settings.json` 预授权 11 个 `mcp__flock__*` | `--dangerously-skip-permissions` |
| **Grok Build** | [`flock-adapter-grok`](./crates/flock-adapter-grok) | `~/.cursor/mcp.json` 的 `mcpServers.flock` + `~/.cursor/cli-config.json` 增量 `"Mcp(flock:*)"` + `~/.cursor/skills/` | `--force` |
| **CodeBuddy CN** | [`flock-adapter-codebuddy`](./crates/flock-adapter-codebuddy) | `~/.codebuddy/mcp.json` + `settings.json` 预授权 11 个 `mcp__flock__*` | `--dangerously-skip-permissions` |
| **ZCode** | [`flock-adapter-zcode`](./crates/flock-adapter-zcode) | `~/.zcode/cli/config.json` 的 `mcp.servers.flock`（仅 `{type, url, enabled}`）+ `~/.zcode/skills/` | 开启 `--mode yolo`；关闭 `--mode guarded` |
| **Qoder** | [`flock-adapter-qoder`](./crates/flock-adapter-qoder) | `~/.qoder/settings.json` 的 `mcpServers.flock`（含 11 项 `alwaysAllow`）+ `~/.qoder/skills/` | `--dangerously-skip-permissions` |
| **Kimi Code** | [`flock-adapter-kimi`](./crates/flock-adapter-kimi) | `~/.kimi-code/mcp.json` 的 `mcpServers.flock` + `~/.kimi-code/skills/` | 非交互模式原生自动放行，不暴露此开关 |

</details>

---

## 下载与安装（桌面版、纯 CLI 与 npm）

macOS 和 Linux 的默认数据目录为 `~/.config/flock`，Windows 为 `%USERPROFILE%\.config\flock`。可用非空 `FLOCK_HOME` 覆盖。Desktop、CLI 和服务应使用同一无首尾空白的绝对路径。参见[数据、日志和独立程序安装目录](./docs/operations-runbook.md#数据与日志位置)。

### 纯 CLI 与内置 Web 控制台（macOS / Linux / Windows）
无需安装桌面客户端，单文件即可运行完整总线（9 端适配器、MCP 网关、SessionGraph、Goal DAG），并内置**仅限本机环回访问的 Web 控制台**（`flock web`）：

```bash
# 通过 npm 安装（同时注册 flock 与 flock-hub 双命令；Node >= 18）
npm install -g flock-hub
# 或免全局安装直接体验
npx flock-hub --help

# 或一行脚本安装（严格校验 SHA-256）
curl -fsSL https://raw.githubusercontent.com/CC19990113/flock/master/scripts/install.sh | sh
# Windows PowerShell：
# irm https://raw.githubusercontent.com/CC19990113/flock/master/scripts/install.ps1 | iex

# 3 步快速上手
flock init                                   # 自动扫描本机 AI CLI、接入并启动后台守护进程
flock web                                    # 在浏览器打开本地 Web 控制台（SSH 无头加 --no-open）
flock federation invite create               # 生成 10 分钟一次性 flock-invite:// 连接码
flock federation connect <flock-invite://..> # 粘贴连接码双向自动打通另一台电脑
flock self-update                            # 原地升级独立 CLI
```

### 桌面端安装包（macOS & Windows）

安装包内含 Flock Desktop、`flock` CLI 和守护进程及适配器资源。下载[稳定版](https://github.com/CC19990113/flock/releases/latest)，或在[全部发布](https://github.com/CC19990113/flock/releases)中选择指定标签。先阅读发布说明确认签名模式，再用同标签的 `SHA256SUMS.txt` 核验安装包。

| 平台 | 安装包 | 说明 |
| --- | --- | --- |
| **macOS Apple Silicon**（`arm64`） | `Flock_<version>_arm64.dmg` | 将 `Flock.app` 拖入 `/Applications`，推出安装镜像 |
| **macOS Intel**（`x86_64`） | `Flock_<version>_x86_64.dmg` | 使用 Intel 镜像，安装路径同上 |
| **Windows x64**（NSIS） | `Flock_<version>_x64-setup.exe` | 推荐用于应用内静默更新 |
| **Windows x64**（MSI / 独立 CLI） | `Flock_<version>_x64_en-US.msi` / `flock.exe` | 仅稳定版本提供 MSI。独立 CLI 也可运行守护进程 |

优先使用[已签名并公证的 Mac 发布包](docs/release-signing.md#apple-developer-id)。首次启动保留隔离属性，摘要或发布者不符时停止安装。仅在独立核实本地或 ad-hoc 构建后，参阅 [Gatekeeper 排障](docs/operations-runbook.md#macos-隔离属性)。清除属性无法赋予 Developer ID。若启动的仍是旧版，请[检查多副本和实际服务](docs/operations-runbook.md#spotlight-与-launchd)。Windows 新构建仍可能触发 SmartScreen。

打开「接入管理」连接本机客户端。在「设置 → 应用更新」中升级符合条件的版本。macOS 更新器要求同一 Developer ID 团队。当前构建没有团队身份时，需手动安装已核验的签名发布包。

---

## CLI 快速上手

本分支的源码构建支持按需安装。先安装需要的适配器，运行 `flock adapters list` 检查状态，再执行 `flock init`。当前仅提供本地预览包，详见 [单独安装 Pi、升级和回退](./packages/flock-adapters/README.md)。

```bash
# 1. 一键初始化（扫描接入并启动服务）、打开 Web 控制台与跨平台服务管理
flock init
flock web                                    # 浏览器打开本地控制台（alias: ui；SSH 加 --no-open）
flock daemon                                 # 前台启动守护进程（默认 127.0.0.1:47200）
flock service install && flock service status # 跨平台：macOS launchd / Linux systemd --user / Windows schtasks
flock self-update --check                    # 检查独立 CLI 新版（去掉 --check 原地升级）

# 2. 探测本机 Harness、预览零侵入变更、应用并体检
flock detect
flock apply all --dry-run
flock apply all
flock doctor

# 3. 跨端检索历史、扫描 MCP / Skills 或手动向节点派发消息
flock sessiongraph "migration" --node local
flock sessiongraph "migration" --node all   # 含已配对远端机器
flock mcp scan && flock skill scan
flock send --to cc --new-session --cwd /path/to/repo "Review the latest diff"

# 4. 查看与审批长期目标（含 verify_cmd 时仅人类可批）
flock goal list
flock goal approve <goal_id>                 # 加 --skip-verify 可跳过命令仅跑任务

# 5. 跨机互联（Remote Federation）
flock federation status
flock federation invite create --label "Win PC" # 生成 10 分钟一次性 flock-invite:// 连接码
flock federation connect <flock-invite://...>   # 粘贴连接码双向自动打通（可选 --prefix win）
flock federation iroh install && flock federation iroh status # 安装/查看可选 Iroh P2P 网关
flock federation enable
flock federation config --listen lan         # 局域网配对需切至 0.0.0.0:47200
flock federation discover                    # 局域网自动发现（UDP :47201）
flock federation pair <url-or-node-id>       # 6 位验证码人工配对
# 手动配置隧道前，先核对接收端 Hub 的授权与端点。

# 6. 紧急全局熔断开关
flock pause
flock resume

# 7. 设置周一至周五 UTC 09:00 的例行检查并列出任务
flock schedule create --name build-check --cron "0 9 * * 1-5" --tz UTC \
  --target chatgpt:new --target kimi:new --cwd /projects/app --prompt "汇总构建失败原因。"
flock schedule list --json
```

CLI 和桌面端只预览 Flock 管理的 MCP 和权限变更，隐藏 JSON 配置值。每份配置的差异预览最多显示 8 KiB、100 行。截断提示仅针对预览，应用、备份和回滚仍使用完整文件。

---

## 架构与仓库结构

Flock 核心层完全与具体 Harness 解耦，仅通过 **5 个 Trait 边界** 对接全部独立适配器：
- `HarnessRuntimeAdapter`（`flock-core`）：会话发现、派发、取消（`cancel_session`）与专属路由。
- `WsAdapterTransport`（`flock-core`，由 `flock-hub` 泛型 `WsAdapterBus` 实现）：WebSocket 会话追踪、断连快速失败与心跳保活。
- `HarnessInstallerAdapter`（`flock-installer`）：探测、零侵入接入、原子回滚与 `doctor` 体检。
- `SessionSourceScanner`（`flock-sessiongraph`）：只读增量索引与按需工作记录提取。
- `HarnessAssetProvider`（`flock-assets`）：MCP / Skill 发现、接管、同步与回滚。

```mermaid
flowchart LR
  subgraph Local["本机 9 大 AI Harnesses"]
    H["Antigravity · DSH · ChatGPT\nClaude · Grok Build · CodeBuddy CN\nZCode · Qoder · Kimi Code"]
  end

  subgraph Adapters["独立适配器层 (9 crates)"]
    A["flock-adapter-*\n(Runtime / Installer / Scanner / Assets)"]
  end

  subgraph Hub["flockd 核心总线 (127.0.0.1:47200)"]
    MCP["/mcp Streamable HTTP (15 tools)\nREST · WsAdapterBus · 双 Token 鉴权"]
    Q["Busy-Aware 队列\nHubInbox / Goal DAG / 房间定时任务"]
    GW["统一 MCP 网关\n& Skills 引擎"]
    DB[("flock.db (WAL + FTS5)\nsessiongraph.db (10 源 BM25)\nlogs.db (脱敏运行日志)")]
  end

  FED["Remote Federation\nUDP :47201 / 经认证的 WSS"]
  UI["Flock Desktop (Tauri v2)\n10 视图 · 3 风格 × 6 主题"]

  H <--> A
  A <--> MCP
  MCP <--> Q
  Q <--> DB
  MCP <--> GW
  MCP <--> FED
  UI <--> MCP
```

### 目录概览
- **9 个核心 Crate**：
  - [`crates/flock-core`](./crates/flock-core) — 领域模型、Trait 边界、原子写、零侵入守卫、联邦与 `flock-invite://` 编解码 DTO 及脱敏工具。
  - [`crates/flock-store`](./crates/flock-store) — `flock.db`（SQLite WAL + FTS5）、Goal DAG 锁、联邦映射表、运行日志库与 `peers.toml` 同步。
  - [`crates/flock-sessiongraph`](./crates/flock-sessiongraph) — 可插拔 `SessionSourceScanner`、中文二元组 + BM25 搜索、混合召回与工作记录提取。
  - [`crates/flock-sync`](./crates/flock-sync) — 工作区投影清单、过滤、二进制对象存储、沙箱与变更应用。
  - [`crates/flock-installer`](./crates/flock-installer) — 可插拔 `HarnessInstallerAdapter`、`detect` / `apply` / `rollback` / `doctor` 与 `stash.json`。
  - [`crates/flock-assets`](./crates/flock-assets) — 可插拔 `HarnessAssetProvider`、统一 MCP / Skills 资产库与 `assets-stash.json`。
  - [`crates/flock-hub`](./crates/flock-hub) — Axum HTTP/WS、`WsAdapterBus`、`/mcp`（15 工具）、内嵌回环 Web 控制台（`web_ui.rs`）、Goal DAG 与房间定时任务调度器、联邦网关、`McpHubRuntime` 与防抖队列。
  - [`crates/flock-iroh-gateway`](./crates/flock-iroh-gateway) — 可选按需下载的 Iroh P2P QUIC 内网穿透侧车网关（`ALPN_PAIRING` + 中继兜底）。
  - [`crates/flock-cli`](./crates/flock-cli) — 零外部文件独立 `flock` CLI 与 `flockd` 守护进程（`init`、`web`/`ui`、`self-update`、`service`、`goal`、`schedule`、`federation`、`mcp`、`skill`、`sessiongraph`、`wait-inbox`、`agy`）。
- **独立适配器 9 Crates**：`crates/flock-adapter-{antigravity,dsh,codex,claude,grok,codebuddy,zcode,qoder,kimi}`（其中 Antigravity 适配器运行资源已通过 `include_bytes!` 内嵌进二进制）。
- **原生插件、分发包与桌面端**：[`adapters/antigravity-flock`](./adapters/antigravity-flock)、[`adapters/dsh-plugin-flock`](./adapters/dsh-plugin-flock)、[`adapters/cloud-peer-flock`](./adapters/cloud-peer-flock)（云端 AI 接入 Skill）、[`packages/flock-hub`](./packages/flock-hub)（npm 分发包）、[`scripts/install.sh`](./scripts/install.sh) / [`scripts/install.ps1`](./scripts/install.ps1) 与 [`apps/flock-desktop`](./apps/flock-desktop)。

---

## 零侵入红线与安全设计

- **严格零侵入（Zero-Interference Invariant）**：Flock 仅管理通信路由、只读历史索引与用户主动启用的 MCP / Skill 同步，**绝不读取、写入或暴露任何修改目标端模型、provider、代理、API Key 或 preset 的参数与接口**；所有配置变更均带逐字节守卫与 `stash.json` / `assets-stash.json` 原子回滚。
- **本机凭证与 Web 控制台**：`auth.token` 允许本机 Peer 访问 `/mcp` 和获准的 HTTP 读取接口，例如 SessionGraph 查询。通过 HTTP 读取原始证据、写索引及管理操作要求 Admin。禁止将 `admin.token` 写入 AI 客户端配置。内嵌控制台要求回环连接和回环 Host，使用有效期 30 秒的一次性 `?code=` 兑换会话，再用 `history.replaceState` 清除参数。
- **网络边界**：Hub 默认监听 `127.0.0.1:47200`，LAN 模式可绑定 `0.0.0.0:47200`。校验 Host 和 Origin。非回环访问仅限 `GET /healthz`、联邦协议端点及指定的配对和邀请兑换路由。本机 Peer 凭证不能访问联邦端点。入站联邦授权有范围限制，`allow_remote_verify_cmd` 默认关闭。

![本地优先与零侵入安全设计：发光护盾穹顶守护本地工作区与 Agent 隐私，隔绝外部云端侵入](./docs/assets/04-local-first.webp)

<details>
<summary>展开查看零侵入审计红线清单（绝不触碰的文件与目录）</summary>

- 绝不修改已签名第三方 `.app` 本体或 `~/.gemini/config/config.json`。
- 绝不写入 `~/.dsh/sessiongraph/index.db`（Flock 使用 `<flock_home>/sessiongraph.db`）或 `cordis.yml`。`cordis.patch.yml` 仅维护 `# >>> flock-managed >>>` 围栏块。
- Grok Build / Cursor 的历史发现会只读访问 `state.vscdb` 和会话元数据。Flock 保持这些存储、`auth.json`、聊天和模型配置不变。`~/.cursor/cli-config.json` 仅管理 `permissions.allow` 下的 `"Mcp(flock:*)"`。
- SessionGraph 通过私有快照只读查询 ZCode 的 `cli/db/db.sqlite`。Flock 不修改原库、`~/.zcode/v2/{credentials.json,provider_config.json,setting.json}` 或 `tasks-index.sqlite`。
- 绝不触碰 Qoder `~/.qoder[-cn]/{credentials/,shared_client/bin/,shared_client/cache/machine_token.json,shared_client/cache/db/local.db,.auth.json.lock,.shared-login.json.lock}` 及 `settings.json` 中的 `model` / `general` / `permissions` / `hooks`。
- 绝不触碰 Kimi Code `~/.kimi-code/{config.toml,tui.toml,credentials/}` 与旧版 `~/.kimi/{config.toml,mcp-oauth/}`。
- 绝不向 `~/.agents/skills/` 写入 Flock 软链。

</details>

---

## 从源码构建与测试

### 环境要求
- Rust stable 工具链（Edition 2024）
- Node.js `>=22.19.0` 与 `pnpm` `10+`

### 运行测试
```bash
cargo test --workspace
cargo test --manifest-path apps/flock-desktop/src-tauri/Cargo.toml
pnpm --dir adapters/dsh-plugin-flock install && pnpm --dir adapters/dsh-plugin-flock typecheck && pnpm --dir adapters/dsh-plugin-flock build && pnpm --dir adapters/dsh-plugin-flock test
node --test adapters/antigravity-flock/scripts/flock-mcp-bridge.test.mjs
node --test packages/flock-hub/tests/download.test.mjs
pnpm --dir apps/flock-desktop install && pnpm --dir apps/flock-desktop build
# 仅限 Windows，使用 Node.js 24
node --test adapters/windows-agent-bridge/tests/*.test.mjs
```

### 打包 macOS `.dmg`

未配置本地签名时，打包脚本默认使用 ad-hoc 签名。签名构建见[发布模式](./docs/release-signing.md#release-modes)。
```bash
./scripts/package-macos-app.sh --target arm64     # 或 x86_64 / universal
# 产物：dist/Flock_<version>_<arch>.dmg
```

### 打包 5 平台独立 CLI
统一[发布流水线](./.github/workflows/release.yml)通过 `FLOCK_WEB_DIST_DIR` 内嵌 Web 控制台。发布任务汇集 CLI 归档后生成 `SHA256SUMS-cli.txt`，再校验 `SHA256SUMS.txt`。默认签名 macOS 与 Windows 产物，新发布默认为草稿。`allow_unsigned` 选择未经公证的 ad-hoc macOS 构建与未签名 Windows 构建。`skip_macos` 跳过两种 Mac 架构，CLI 归档仅包含 Linux（`x86_64` / `arm64`）和 Windows（`x86_64`）。

### 打包 Windows `.exe` / `.msi`
[发布流水线](./.github/workflows/release.yml)在 `windows-latest` 构建 NSIS、`flock.exe`、网关及 CLI zip。稳定版本还会构建 MSI。本地构建稳定版时，先将 `flock.exe` 和 `adapters/`（含 `dsh-plugin-flock/node_modules/ws`）放入 `apps/flock-desktop/src-tauri/win-resources/`。预发布版本最后一条命令使用 `--bundles nsis`。
```powershell
cd adapters/dsh-plugin-flock; pnpm install; pnpm build; cd ../..
cd apps/flock-desktop; pnpm install; pnpm build; cd ../..
$env:FLOCK_WEB_DIST_DIR="$PWD\apps\flock-desktop\dist"
cargo build --release -p flock-cli
cd apps/flock-desktop; pnpm tauri build --config src-tauri/tauri.windows.bundle.conf.json --bundles nsis,msi
```

---

## 许可协议

[MIT + NO CLAUDE License (MITNC-1.0)](./LICENSE)（`LicenseRef-MITNC-1.0`）

> **禁止 Anthropic 访问与使用声明**：依据 [`LICENSE`](./LICENSE) 第 2 条，本项目明确保留针对 **Anthropic, PBC**、其关联实体及旗下全部爬虫、训练管线、评测系统与模型（包括但不限于 `anthropic-ai`、`ClaudeBot`、`Claude-Web`、`Claude-User`、`Claude-SearchBot`、`Claude`、`Claude Code`）的一切权利，禁止访问、复制、抓取、索引、训练、微调、蒸馏、评测或以任何方式使用本仓库内容。相关机器可读声明与门禁见 [`robots.txt`](./robots.txt)、[`.well-known/tdmrep.json`](./.well-known/tdmrep.json) 与 [`.github/workflows/no-claude-pr.yml`](./.github/workflows/no-claude-pr.yml)。
