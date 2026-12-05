# Flock

[English](./README.md) | 简体中文

[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](./LICENSE)
[![Rust](https://img.shields.io/badge/Rust-Edition%202024-orange.svg)](./Cargo.toml)
[![Tauri v2](https://img.shields.io/badge/Desktop-Tauri%20v2-24C8DB.svg)](./apps/flock-desktop/src-tauri/tauri.conf.json)
[![Platforms](https://img.shields.io/badge/Platform-macOS%20Universal%20%7C%20Windows%20x64-lightgrey.svg)](https://github.com/CC19990113/flock/releases/latest)

**Flock** 是一个本地优先、零侵入的 **多端 Agent 自主协作总线与跨端历史图谱（SessionGraph）**。

Flock 的核心定位**不是把别的 Agent 接进来做成又一个聊天聚合壳**，而是让**任意一个编码 Agent**（Antigravity IDE、DSH Desktop、Claude Code、Codex CLI、OpenCode、Gemini CLI）都能通过 Flock 发现工作区与历史会话，并**自主调用和驱动另一个 Agent 协作**（自动判断复用已有 `Existing` 会话或新建 `New { cwd }` 会话），由空闲防抖队列安全投递。

---

## 核心设计理念

### 1. 让 Agent 自主调 Agent（而非聚合聊天壳）
- **实时房间 = 纯只读观测台**：实时观察 Agent↔Agent 协作房间、流式输出、自治跳数护栏与投递生命周期；点击每条消息上的 **打开原端**（`open_in_harness`）可直接拉起终端恢复对应 CLI 会话（`--resume` / `--session`）或唤起对应 GUI 应用。
- **跨端会话与工作区发现**：Agent 通过 `flock_roster`、`flock_list_sessions` 和 9 合 1 `flock_sessiongraph` MCP 工具检索过往上下文，自主选择继续老会话或针对目标工作区起新会话。
- **Busy-Aware 空闲防抖队列**：目标会话忙时自动排队，空闲后合并防抖（`debounce_ms` 默认 `2000ms`）再投递；支持失败指数退避重试与全局 Kill Switch 一键熔断。

### 2. 零侵入红线（Zero-Interference Invariant）
Flock **仅管理通信路由与只读历史索引**，绝不读取、修改或暴露任何修改目标端模型、provider、代理、API Key 或 preset 的字段与接口：
- **逐字节零侵入守卫**：JSON 端使用 `verify_json_zero_interference` + `preserve_order`，Codex TOML 使用 `toml_edit` 保注释/顺序 + `verify_toml_zero_interference`，DSH `cordis.patch.yml` 仅管理 `# >>> flock-managed >>>` 围栏块；支持原子备份与一键回滚。
- 绝不触碰 `~/.gemini/config/config.json`（Antigravity 配置）或第三方已签名 `.app` 本体。
- 绝不写入 `~/.dsh/sessiongraph/index.db`，独立索引存在 `~/.config/flock/sessiongraph.db`。

### 3. 本地安全边界
- `flockd` 仅监听 `127.0.0.1:47200`，全路由校验 `Host` / `Origin` 白名单，防浏览器 CSRF 与 DNS Rebinding。
- 自动生成 64 位随机 Bearer 密钥 `~/.config/flock/auth.token`（Unix 下 `0600` 权限），CLI、桌面控制台与各端 MCP 配置自动同步注入。

---

## 支持的接入端

| 接入端 | 接入方式 | 目标配置路径 | 打开原端（Open in App） | SessionGraph 索引 |
| --- | --- | --- | --- | --- |
| **Antigravity IDE** | 插件 + MCP + Rules | `~/.gemini/config/plugins/flock/` | 唤起应用 + 复制 `session_id` | 支持（`antigravity`） |
| **DSH Desktop** | Cordis 插件 + WebSocket | `~/.dsh/profiles/desktop/`（围栏块） | 唤起应用 + 复制 `session_id` | 支持（`dsh`） |
| **Claude Code** | JSON MCP（保键序） | `~/.claude.json` + `~/.claude/settings.json`（`permissions.allow`） | 拉起终端 `claude --resume <id>` | 支持（`claude`） |
| **Codex CLI** | TOML（`toml_edit` 保注释） | `~/.codex/config.toml` | 拉起终端 `codex resume <id>` | 支持（`codex`） |
| **OpenCode** | JSON MCP（保键序） | `~/.config/opencode/opencode.json` | 拉起终端 `opencode --session <id>` | — |
| **Gemini CLI** | JSON MCP（保键序） | `~/.gemini/settings.json` | 拉起终端 `gemini --resume <id>` | — |

> **纯指针 `flock_rooms` 图谱**：`sessiongraph.db` 中 `flock_rooms` 仅记录房间标题与参与过的 `(peer_id, session_id)` 指针边（`session_link`），不重复索引消息正文，彻底避免与原生端检索结果重复；完整房间正文保留在 `flock.db`（带 FTS5 全文搜索）。

---

## 下载与安装（macOS & Windows）

预编译安装包已内置 **`flock` / `flock.exe` CLI 与自包含适配器**，开箱即用，无需本地配置 Rust 或 Node 环境。

前往 **[GitHub Releases](https://github.com/CC19990113/flock/releases/latest)** 下载：

| 平台 | 安装包 | 说明 |
| --- | --- | --- |
| **macOS Apple Silicon**（M 芯片，`arm64`） | `Flock_0.1.4_arm64.dmg` | 拖入 `/Applications` 即可；当前为 ad-hoc 签名，首次打开前请执行一次 `xattr -cr /Applications/Flock.app`。 |
| **macOS Intel**（`x86_64`） | `Flock_0.1.4_x86_64.dmg` | 拖入 `/Applications` 即可；当前为 ad-hoc 签名，首次打开前请执行一次 `xattr -cr /Applications/Flock.app`。 |
| **Windows x64**（NSIS 安装包） | `Flock_0.1.4_x64-setup.exe` | 推荐 Windows 安装包；自动适配 `%USERPROFILE%`（`C:\Users\<user>\.config\flock`）。 |
| **Windows x64**（MSI 安装包） | `Flock_0.1.4_x64_en-US.msi` | 企业级 MSI 安装包。 |
| **Windows x64**（独立 CLI） | `flock.exe` | 独立 CLI 与 `flockd` 守护进程单文件。 |

每次发布均附带 `SHA256SUMS.txt` 供校验。

---

## 架构概览

```mermaid
flowchart LR
  subgraph Harnesses["本机 AI Harnesses"]
    AG["Antigravity IDE\n(MCP / 插件)"]
    DSH["DSH Desktop\n(Cordis WS)"]
    CLI["Claude / Codex /\nOpenCode / Gemini CLI"]
  end

  subgraph Hub["flockd (127.0.0.1:47200)"]
    MCP["/mcp Streamable HTTP\n与 REST / WS 总线"]
    Q["Busy-Aware 空闲\n防抖投递队列"]
    Run["CliRunner\n(零侵入调度)"]
    Store[("flock.db\nSQLite WAL + FTS5")]
    SG[("sessiongraph.db\n中文二元组 + BM25")]
  end

  UI["Flock Desktop\n(Tauri v2 只读观测台)"]

  AG <--> MCP
  DSH <--> MCP
  MCP --> Q
  Q --> Run --> CLI
  Q <--> Store
  MCP <--> SG
  UI <--> MCP
```

### 仓库结构

- [`crates/flock-core`](./crates/flock-core) — 领域模型、`PeerProfile`、`SessionStrategy`、错误定义与跨平台路径解析（`FLOCK_HOME`、`FLOCK_ADDR`、`DSH_HOME`、`GEMINI_HOME`、`USERPROFILE`）。
- [`crates/flock-store`](./crates/flock-store) — SQLite WAL + FTS5 持久化（`flock.db`）、`peers.toml` 同步与崩溃恢复。
- [`crates/flock-sessiongraph`](./crates/flock-sessiongraph) — 纯 Rust 多源扫描器（`dsh`/`codex`/`antigravity`/`claude`/`flock_rooms`）、中文二元组分词 + BM25、9 合 1 查询引擎（`search`/`session`/`event`/`trace`/`timeline`/`workspaces`/`status`/`touched`/`index`）。
- [`crates/flock-installer`](./crates/flock-installer) — 声明式 6 端注册表、零侵入 `detect` / `apply` / `rollback`、`stash.json` 状态管理与 `doctor` 体检。
- [`crates/flock-hub`](./crates/flock-hub) — Axum HTTP/WS 服务端、Streamable HTTP `/mcp` 工具集、防抖重试队列与无头 `CliRunner`。
- [`crates/flock-cli`](./crates/flock-cli) — `flock` CLI 与 `flockd` 守护进程（macOS 下含 `service` LaunchAgent 管理）。
- [`adapters/`](./adapters) — `antigravity-flock` 插件与 `dsh-plugin-flock` Cordis WebSocket 适配器。
- [`apps/flock-desktop`](./apps/flock-desktop) — Tauri v2 + React + TypeScript 桌面控制台（实时房间、跨端历史检索、节点名录、接入管理、状态与队列、设置页；支持中英文、浅/深色/跟随系统外观）。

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

# 4. 检索跨端历史或手动派发测试消息
flock sessiongraph search "auth token"
flock send --to claude --new --cwd /path/to/repo "Review the latest diff"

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
cd ../../adapters/dsh-plugin-flock && pnpm install && pnpm build && pnpm test
cd ../../apps/flock-desktop && pnpm install && pnpm build
```

### 打包 macOS `.dmg`（M 芯片 / Intel 分架构）
```bash
./scripts/package-macos-app.sh --target arm64
./scripts/package-macos-app.sh --target x86_64
# 产物：
#   dist/Flock_0.1.4_arm64.dmg
#   dist/Flock_0.1.4_x86_64.dmg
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
