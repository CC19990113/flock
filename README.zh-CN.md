# Flock

[English](./README.md) | 简体中文

[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](./LICENSE)
[![Rust](https://img.shields.io/badge/Rust-Edition%202024-orange.svg)](./Cargo.toml)
[![Tauri v2](https://img.shields.io/badge/Desktop-Tauri%20v2-24C8DB.svg)](./apps/flock-desktop/src-tauri/tauri.conf.json)
[![Platforms](https://img.shields.io/badge/Platform-macOS%20arm64%2Fx64%20%7C%20Windows%20x64-lightgrey.svg)](https://github.com/CC19990113/flock/releases/latest)

**Flock** 是一个本地优先、零侵入的 **多端 Agent 自主协作总线、统一 MCP/Skills 资产中心与跨端历史图谱（SessionGraph）**。

Flock 的核心定位**不是把别的 Agent 接进来做成又一个聊天聚合壳**，而是让编码 Agent 通过统一索引发现彼此的工作区与历史会话，并**自主调用和驱动另一个 Agent 协作**（自动判断复用已有 `Existing` 会话或新建 `New { cwd }` 会话），由空闲防抖队列安全投递。

**`v0.2.0`** 是 Flock 的**核心与适配器彻底解耦里程碑**：所有核心 crate 完全与具体 Harness 解耦，每个接入端均作为独立 `crates/flock-adapter-*` crate 维护（当前内置 `flock-adapter-antigravity` 与 `flock-adapter-dsh`，其余 Harness 将按此标准逐个干净接入）。

---

## 核心设计理念

### 1. 让 Agent 自主调 Agent（而非聚合聊天壳）
- **实时房间 = 纯只读观测台**：实时观察 Agent↔Agent 协作房间、流式输出（`text` / `thinking` / `tool_call` / `tool_result` / `status`）、可折叠按需工作记录时间线、自治跳数护栏与投递生命周期；点击 **打开原端**（`open_in_harness`）可在 macOS / Windows 上直达对应应用或终端会话。
- **跨端会话与工作区发现**：Agent 通过 `flock_roster`、`flock_list_sessions` 和 9 合 1 `flock_sessiongraph` MCP 工具检索过往上下文，自主决定继续已有会话或在目标工作区（`cwd`）开启新会话。
- **Busy-Aware 空闲防抖队列**：目标会话忙时自动排队，空闲后合并防抖（`debounce_ms` 默认 `2000ms`）再安全投递；支持失败指数退避重试与全局 Kill Switch 一键熔断。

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
- 绝不向 `~/.agents/skills/` 写入 Flock 软链。
- 全链路执行逐字节安全守卫、`cordis.patch.yml` 仅管理 `# >>> flock-managed >>>` 围栏块，并支持基于备份与 `stash.json` / `assets-stash.json` 的原子精确回滚。

### 4. 本地安全边界
- `flockd` 仅监听 `127.0.0.1:47200`，全路由校验 `Host` / `Origin` 白名单，防浏览器 CSRF 与 DNS Rebinding。
- 自动生成 64 位随机 Bearer 密钥 `~/.config/flock/auth.token`（Unix 下 `0600` 权限），CLI、桌面控制台与各端配置自动同步注入。
- 敏感资产库文件（`mcp-library.json`、`assets-stash.json`）在 Unix 下原子写入并强制 `0600` 权限，扫描与 API 返回自动对密钥与 URL 敏感参数脱敏掩码。

---

## `v0.2.0` 核心亮点

- **统一 MCP 网关与跨端 Skills 管理**：
  - 提供 3 个扁平代理网关工具（`flock_mcp_list`、`flock_mcp_schema`、`flock_mcp_call`），支持 `stdio`、Streamable HTTP 与 SSE 下游服务按需拉起、Schema 缓存与按端权限门控。
  - **外部资产可逆统一接管**：自动发现并可逆接管来自外部工具（Cursor、Windsurf、Claude Desktop、VS Code、Magpie、`~/.agents/skills`、软链技能库及自定义 `asset-sources.json`）的 MCP 与 Skills，支持 Dry-Run Diff 预览、冲突多端对比与一键精确回滚。
  - **宿主独占不可移植资产过滤**：自动跳过强依赖宿主 OAuth 的 MCP、宿主内部二进制/相对路径、`.` 开头隐藏系统项（如 `.system`）及不含 `SKILL.md` 的目录，确保跨端同步干净可靠。
- **3 源 SessionGraph 与按需工作记录回看**：
  - 纯 Rust 增量扫描 `dsh`、`antigravity` 与纯指针 `flock_rooms` 三大数据源，支持中文二元组分词 + BM25 检索与 9 合 1 `flock_sessiongraph` 工具（`search`、`session`、`event`、`trace`、`timeline`、`workspaces`、`status`、`touched`、`index`）。
  - 按需源日志工作记录接口（`GET /api/v1/rooms/{id}/messages/{message_id}/work-record`）直接按回合提取思考过程与工具调用轨迹，不冗余膨胀 `flock.db`。
- **Flock Desktop 全面焕新**：
  - **3 套 UI 风格 × 浅/深色 6 套完整主题**（支持跟随系统）：`Instrument`（黑曜仪表）、`Graphite`（原生石墨默认）、`Ledger`（建筑台账）。
  - **统一 `48px` 顶栏与可折叠导航**（支持 `⌘B` / `Ctrl+B` 快捷切换）、平滑页签动效与首次启动 SessionGraph 星轨同步向导。
  - **实时流式输出与折叠工作记录时间线**、独立 `MCP` 与 `Skills` 管理视图、macOS / Windows `open_in_harness` 原端直达以及完整中英双语 i18n。

---

## 当前支持的接入端

| 接入端 | 独立适配器 Crate | 接入方式 | 能力模式与打开原端（Open in App） | SessionGraph 索引 |
| --- | --- | --- | --- | --- |
| **Antigravity** | [`flock-adapter-antigravity`](./crates/flock-adapter-antigravity) | 官方插件包（`~/.gemini/config/plugins/flock/`）、`hooks.json`（`SessionStart` / `PreInvocation` / `Stop`）生命周期同步、原生 MCP 后台工具 `flock_wait_inbox` | **双模支持**：Desktop App + `agy` CLI（`app_first` / `app_only` / `cli_only`）；可唤起 App 或回退 `agy --resume` 终端 | 支持（`antigravity`），跨全部 3 个数据目录（`antigravity`、`antigravity-cli`、`antigravity-ide`）只读索引 `conversation_summaries.db` 与转录日志 |
| **DeepSeek Harness Desktop (DSH)** | [`flock-adapter-dsh`](./crates/flock-adapter-dsh) | 加固版 Cordis 插件（`~/.dsh/profiles/desktop/`，围栏 `cordis.patch.yml`）+ 泛型 `WsAdapterBus` | **GUI 应用**：唤起 DeepSeek Harness（`dsh://open` / 应用聚焦）+ 复制 `session_id` | 支持（`dsh`），只读多帧 zstd 日志（兼容 `session.v<N>.jsonl.zstd` 与旧版 `session.jsonl.zstd`） |

> **其他 Harness 后续规划**：`v0.2.0` 已将早期强耦合在核心里的旧端实现彻底剥离。后续其他 Harness（如 Claude Code、Codex、OpenCode、Gemini CLI、Cursor 等）将严格遵循解耦 Trait 边界，以独立 `crates/flock-adapter-*` crate 形式逐个干净接入。

> **纯指针 `flock_rooms` 图谱**：`sessiongraph.db` 中 `flock_rooms` 仅记录房间标题与参与过的 `(peer_id, session_id)` 指针边（`session_link`），不重复索引消息正文，彻底避免与原生端检索结果重复；完整房间正文保留在 `flock.db`（带 FTS5 全文搜索）。

---

## 下载与安装（macOS & Windows）

**`v0.2.0`** 预编译安装包已内置 **Flock Desktop** 与 **`flock` / `flock.exe` CLI 及自包含适配器**，开箱即用，无需本地配置 Rust 或 Node 环境。

前往 **[GitHub Releases](https://github.com/CC19990113/flock/releases/latest)** 下载：

| 平台 | 安装包 | 说明 |
| --- | --- | --- |
| **macOS Apple Silicon**（M 芯片，`arm64`） | `Flock_0.2.0_arm64.dmg` | 拖入 `/Applications` 即可；当前为 ad-hoc 签名，首次打开前请执行一次 `xattr -cr /Applications/Flock.app`。 |
| **macOS Intel**（`x86_64`） | `Flock_0.2.0_x86_64.dmg` | 拖入 `/Applications` 即可；当前为 ad-hoc 签名，首次打开前请执行一次 `xattr -cr /Applications/Flock.app`。 |
| **Windows x64**（NSIS 安装包） | `Flock_0.2.0_x64-setup.exe` | 推荐 Windows 安装包；自动适配 `%USERPROFILE%`（`C:\Users\<user>\.config\flock`）。 |
| **Windows x64**（MSI 安装包） | `Flock_0.2.0_x64_en-US.msi` | 企业级 MSI 安装包。 |
| **Windows x64**（独立 CLI） | `flock.exe` | 独立 CLI 与 `flockd` 守护进程单文件。 |

每次发布均附带 `SHA256SUMS.txt` 供校验。

---

## 架构概览

```mermaid
flowchart LR
  subgraph Harnesses["本机 AI Harnesses"]
    AG["Antigravity\n(App + agy CLI / hooks.json)"]
    DSH["DSH Desktop\n(加固版 Cordis WS 插件)"]
  end

  subgraph Adapters["独立适配器 Crates"]
    AGA["flock-adapter-antigravity"]
    DSHA["flock-adapter-dsh"]
    NEXT["后续 flock-adapter-*"]
  end

  subgraph Hub["flockd 核心总线 (127.0.0.1:47200)"]
    MCP["/mcp Streamable HTTP\n与 REST / WsAdapterBus"]
    Q["Busy-Aware 空闲\n防抖投递队列"]
    GW["统一 MCP 网关\n与 Skills 引擎"]
    Store[("flock.db\nSQLite WAL + FTS5")]
    SG[("sessiongraph.db\n3 源中文二元组 + BM25")]
  end

  UI["Flock Desktop\n(Tauri v2 · 3 风格 × 6 主题)"]

  AG <--> AGA
  DSH <--> DSHA
  AGA <--> MCP
  DSHA <--> MCP
  NEXT -.-> MCP
  MCP --> Q
  Q <--> Store
  MCP <--> GW
  MCP <--> SG
  UI <--> MCP
```

### 仓库结构

- [`crates/flock-core`](./crates/flock-core) — 与 Harness 解耦的领域模型、`HarnessRuntimeAdapter` 与 `WsAdapterTransport` Trait、原子文件工具、零侵入路径红线守卫与跨平台路径解析（`FLOCK_HOME`、`FLOCK_ADDR`、`DSH_HOME`、`GEMINI_HOME`、`USERPROFILE`）。
- [`crates/flock-store`](./crates/flock-store) — SQLite WAL + FTS5 持久化（`flock.db`）、`peers.toml` 同步、启动迁移与崩溃恢复。
- [`crates/flock-sessiongraph`](./crates/flock-sessiongraph) — 纯 Rust 可插拔 `SessionSourceScanner` 引擎（`dsh` / `antigravity` / `flock_rooms`）、中文二元组分词 + BM25、9 合 1 查询引擎与按需源日志工作记录提取。
- [`crates/flock-installer`](./crates/flock-installer) — 可插拔 `HarnessInstallerAdapter` 注册表、零侵入 `detect` / `apply` / `rollback`、`stash.json` 状态管理与 `doctor` 体检。
- [`crates/flock-assets`](./crates/flock-assets) — 可插拔 `HarnessAssetProvider` 注册表、统一 MCP 资产库与跨端 Skills 管理、外部资产可逆接管、宿主独占过滤与 `assets-stash.json` 回滚引擎。
- [`crates/flock-hub`](./crates/flock-hub) — Axum HTTP/WS 服务端、泛型 `WsAdapterBus`、Streamable HTTP `/mcp` 工具集（`flock_roster`、`flock_list_sessions`、`flock_sessiongraph`、`flock_send`、`flock_room_history`、`flock_report_status`、`flock_wait_inbox`、`flock_mcp_list`、`flock_mcp_schema`、`flock_mcp_call`）、`McpHubRuntime` 代理网关与空闲防抖队列。
- [`crates/flock-adapter-antigravity`](./crates/flock-adapter-antigravity) — 独立 Antigravity 适配器（Desktop App + `agy` CLI 双模、`hooks.json` 生命周期同步、`flock_wait_inbox`、3 目录只读 `conversation_summaries.db` 与转录解析、安装器及资产提供器）。
- [`crates/flock-adapter-dsh`](./crates/flock-adapter-dsh) — 独立 DeepSeek Harness Desktop 适配器（基于泛型 `WsAdapterBus` 运行时、多帧 zstd 会话扫描、围栏 `cordis.patch.yml` 安装器及资产提供器）。
- [`crates/flock-cli`](./crates/flock-cli) — `flock` CLI 与 `flockd` 守护进程（macOS 下含 `service` LaunchAgent 管理，以及 `mcp` / `skill` / `sessiongraph` / `agy` 等子命令）。
- [`adapters/`](./adapters) — 原生端插件包：`antigravity-flock`（`hooks.json`、`mcp_config.json`、`SKILL.md`）与 `dsh-plugin-flock`（加固版 Cordis WebSocket 插件）。
- [`apps/flock-desktop`](./apps/flock-desktop) — Tauri v2 + React + TypeScript 桌面控制台（实时房间、跨端历史图谱、MCP 网关、Skills 管理、节点名录、接入管理、状态与队列、设置页；3 套风格 × 浅/深色 6 主题；中英双语）。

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

# 3. 应用接入并运行体检
flock apply all
flock doctor

# 4. 检索跨端历史、扫描 MCP/Skills 或手动派发测试消息
flock sessiongraph search "auth token"
flock mcp scan
flock skill scan
flock send --to dsh --new --cwd /path/to/repo "Review the latest diff"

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
#   dist/Flock_0.2.0_arm64.dmg
#   dist/Flock_0.2.0_x86_64.dmg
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
