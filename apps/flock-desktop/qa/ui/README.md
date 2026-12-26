# 08a 桌面 UI 基线与回归

## 运行

在 `apps/flock-desktop` 使用 Node 22.18+、pnpm 10。Windows 有标准路径的 Chrome 时默认使用它，其他环境默认使用 Playwright Chromium（需预装，可用 `pnpm exec playwright install chromium`）。可通过 `FLOCK_UI_CHANNEL` 选用已安装的浏览器通道。浏览器测试默认读取本工作树 `dist`，修改应用或构建开关后须先重新构建。08 串行管理安装和构建，测试期间不要替换 `dist`。

隔离复验可用 `pnpm build --outDir qa/ui/output/<名称>/dist`，再在 Playwright 进程设置 `FLOCK_UI_TEST_BUILD=<名称>` 读取该目录。名称只允许英文字母、数字、下划线和连字符。测试输出另用 `--output=qa/ui/output/<名称>/e2e`，避免 Playwright 清空构建目录。启动构建和测试前应保持相同的 `VITE_FLOCK_UI_*` 环境。

`VITE_FLOCK_UI_SHELL` 和 `VITE_FLOCK_UI_ROOMS` 均未设置时，浏览器须显示新壳和 RoomsPage。R2/R3 的专属用例仍要求显式的房间开关值，因此 Playwright 收集时只在测试进程内把新壳下缺省的 ROOMS 解析成 `1`。回退任一入口时不收集这两套新页用例，02 和 08 仍会验证实际渲染的入口。Vite 构建不读取该测试配置。

```powershell
pnpm install --frozen-lockfile
pnpm build
pnpm exec tsc --noEmit -p qa/ui/tsconfig.json
pnpm test:ui
pnpm test:e2e
pnpm test:matrix
node qa/ui/summarize.mjs
```

- `test:ui` 仅收集 `tests/ui/**/*.{spec,test}.{ts,tsx,js,mjs}`，默认 Node 环境。定向示例为 `pnpm test:ui tests/ui/08`。G4 就绪后另行执行 `node --test tests/goalDag.test.mjs`，保留全部 14 项。
- `test:e2e` 运行普通 Playwright 用例。已登记缺陷的预期失败在 Playwright 汇总中计入 passed。仅在最后一条产品断言前调用 `test.fail`，前置失败依然报错。修复后若出现 unexpected pass，应移除对应标记并保留正向断言。**正式验收启用严格模式**，在 PowerShell 中设置 `$env:FLOCK_UI_STRICT='1'` 后执行 `pnpm test:e2e`。用 `$env:FLOCK_UI_STRICT=$null` 恢复默认。
- `test:matrix` 始终严格执行。每个语言、风格、明暗、尺寸组合在独立上下文遍历十页，共 24 组 240 场景。定向示例为 `pnpm test:matrix -g zh-CN-graphite-light-900`。发现问题会在整组扫描结束后报错，单页异常导致的缺组会被汇总器拒绝。每次重跑覆盖同一项目上次输出，可用 `--output=qa/ui/output/其他目录` 分开保留，再执行 `node qa/ui/summarize.mjs qa/ui/output/其他目录`。
- `qa/ui/output/{e2e,matrix}` 为忽略的可再生成目录。失败轨迹可用 `pnpm exec playwright show-trace <trace.zip 路径>` 查看。十页截图每次写入 e2e 输出。归档基线只作人工对照，不自动覆盖或用来豁免失败。

## 共享接口与范围

- `tests/ui/shared/data.ts` 导出合成成员、房间、消息、目标、联邦与接入样本，以及 `command(seq)`、`commandPage(params,total)`。分页按 seq 倒序且游标排他，支持文本搜索。其他筛选、写入需显式传入用例自己的响应。`scenarios.ts` 导出 `tabs`、`Tab`、`scenarios`。Vitest 的 fetch 和 WebSocket 默认拒绝外联，用 `vi.stubGlobal` 覆盖。
- 从 `e2e/shared/desktop.ts` 导入 `test`、`expect`，用 `async ({ desktop, page }) => ...`。每例新建隔离上下文，原生与 Web 入口都通过 `http://flock.test` 拦截本地静态资源。禁止服务工作线程，HTTP 不透传，WebSocket 不连接上游。未知请求、未登记 IPC 和页面未处理异常均令用例失败。仅用合成数据，禁止传入个人配置、凭据或会话。脚本不修改构建开关。
- `desktop.open({ preferences, onboarding, web })` 默认模拟桌面、跳过引导，可选 `web: "locked" | "unlocked"`。打开前按需设置 `desktop.http.set("GET /api/v1/rooms", url => ({ status: 200, json: [] }))`、`desktop.native.set(command, args => result)`。HTTP 回调还接收第二参数原始合成请求体，均可异步。`desktop.send(event)` 注入类型化 WS 推送，`await desktop.emit(event,payload)` 注入原生事件。通过 `requests`、`commands`、`sockets` 观察方法路径、命令名和当前连接。仅模拟应用所用 IPC 子集。
- `e2e/shared/navigation.ts` 的 `visit(page,tab)` 与 `audit.ts` 的 `primary` 集中放置旧入口定位逻辑。矩阵以 md、comfortable 偏好启动，旧版不识别 density 时使用旧版默认值。检查文档横溢、可见文案及属性中的裸占位符、每页一个代表性操作的可见性、启用状态与横向点击命中，以及 axe serious/critical。没有对所有按钮发起实际操作。组件字号、密度、系统外观切换、缩放、长列表性能及原生联验留给后续包。

## 原始基线

`f043b93de3a382757fc0a73b5887d24496345951`，应用 0.3.7-beta.1。安装测试工具后、其他包变动应用前构建。Windows，Node 26.14.0，pnpm 10.30.3，Chrome 159.0.8154.113，Playwright 1.66.1，axe 适配器 4.14.1，Vitest 3.2.7。Vite 6.4.6 产物为 `index-K4u3_9fg.js`、`index-B_cmA3j6.css`，主包 928.71 kB，有超 500 kB 警告。源 TSX 字面量 `style={` 669 处，含动态值。

[原始截图和矩阵](./baseline/f043b93/) 含中文 Graphite 浅色、900×620、DPR 1、UTC、减少动效的十个 PNG。矩阵 [matrix.json](./baseline/f043b93/matrix.json) 记录选择器及场景。240 场景全部执行，128 场景命中问题，24 组均失败。24 个 critical 为房间页下拉按钮无名称。513 个 serious 涵盖房间列表交互嵌套与颜色对比度。节点按场景累计，布局抽查命中 0 项。房间控件由 03b、01b 处理，对比度由 01 与各页面所有者配合处理。

| 归属 | `e2e/08/repro.spec.ts` 复现 | 期望 | f043b93 实测 |
|---|---|---|---|
| 02a | 打开队列，刷新时消息接口返回 500 | 旧消息保留并提示过期 | 旧消息消失。共享树修复后改为普通断言 |
| 05b | 联邦高级页手工添加，聚焦输入框后 Esc | 关闭并回焦触发按钮 | 未关闭，未回焦 |
| 07c | 命令日志标签按右方向键 | 焦点进入守护进程标签 | 焦点未移动 |
| 07c | 三页共 600 条选 #1，推送 #601 | 详情保持 #1 | 详情跳到 #601 |

G4、G5 按工作树实际内容核查。基线均未包含对应提交，亦缺少 DAG 源文件及原测、可信升级脚本及测试。两道门维持 BLOCKED。旧目标页可跑，原生 IPC 模拟不能证明签名、升级或真实 Windows/macOS 行为。

## 批次 0 复核记录

共享树在并发更新，以下按实际产物分别记录。所有构建沿用默认入口，未设置域开关。

| 产物 | 命令 | 结果 |
|---|---|---|
| 原始应用 | `pnpm install --frozen-lockfile`、`pnpm build` | 通过。pnpm 提示已忽略 esbuild 安装脚本，Vite 构建正常 |
| 原始应用 | `pnpm test:matrix`、`node qa/ui/summarize.mjs` | 矩阵退出 1，汇总完整。四条交互复现均在严格模式失败 |
| 共享树 `index-Bakbdc_G.js` | `pnpm test:matrix --output=qa/ui/output/batch0-matrix` | 退出 1。240 场景中 120 有问题，24 组均有失败。24 个 critical、469 个 serious，布局抽查命中 0 项 |
| 共享树 `index-CjIPIg5l.js` | `pnpm build`、`pnpm exec tsc --noEmit -p qa/ui/tsconfig.json`、`pnpm test:ui` | 构建、类型检查通过，主包 937.73 kB 警告，Vitest 5 文件 31 项均通过 |
| 同上 | `pnpm test:e2e`、严格模式 `pnpm test:e2e --output=qa/ui/output/verified-strict` | 默认退出 0，5 通过、3 预期失败。严格退出 1，05b 一项、07c 两项失败。02a 已验证旧消息和过期提示。此构建未再跑完整矩阵 |

本次机器的复现轨迹位于 `qa/ui/output/strict`、`qa/ui/output/verified-strict`。两次全矩阵的每组轨迹、失败截图和选择器分别位于 `qa/ui/output/matrix`、`qa/ui/output/batch0-matrix`。这些临时证据含模拟数据，仅保留在本机。
