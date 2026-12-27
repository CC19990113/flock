# 08d7 · SessionGraph 默认开启复验

**FAIL，退 02c 修复顶栏未知进度。主控暂不标默认通过，暂不进入 operations。** 2026-12-26 在 `refactor/desktop-ui` 的 `f043b93de3a382757fc0a73b5887d24496345951` 加共享未提交内容上独立复验。当前源码仍将 SessionGraph 默认开启。08 没有改生产代码或开关。

六组完整构建都通过。Chrome 既有回归 **286/286**，新增的可测量进度与迟到轮询断言 **6/6**，未知总量断言 **0/6**。合计 **292/298**，同一缺陷在六个独立产物组各出现一次。逐项审计确认每条预期通过、仅执行一次，无跳过、flaky 或重试。审计命令因六次产品断言失败退出 1。

## 阻断项与归属

v1 第 4 节 06a 要求顶栏与向导共享进度，未提供总量时显示不定进度。v2 S2 同样要求分母缺失时显示不定进度。上轮 08c 比较了 50% 的顶栏与向导，原 S2 还覆盖了未知总量下的向导。本次新增跨组件比较，在同一快照上复现了遗漏的顶栏分支。

1. 在默认空环境构建上打开合成桌面。令 `GET /api/v1/sessiongraph/setup` 返回已初始化、同步中，`sync-status` 维持同一快照。使用与 S2 同类的发现阶段输入 `phase="discovering", total_sessions=0, processed_sessions=0`。
2. 进入会话检索，读取顶栏并截图，再点击同步按钮打开唯一向导。页面和新向导的 `data-state` 均为 `indeterminate`，都没有 `aria-valuenow`。旧向导显示 `—`。六组顶栏均显示 `Syncing 0%`。见 [默认组截图](./output/08d7-sg-default/progress/08-sessiongraph-08-session-9975b-e-page-wizard-and-title-bar-e2e/discovery.png)、[向导截图](./output/08d7-sg-default/progress/08-sessiongraph-08-session-9975b-e-page-wizard-and-title-bar-e2e/test-failed-1.png)、[trace.zip](./output/08d7-sg-default/progress/08-sessiongraph-08-session-9975b-e-page-wizard-and-title-bar-e2e/trace.zip) 和 [原始日志](./output/08d7-sg-default/progress.log)。
3. [新增用例](../../e2e/08/sessiongraph.spec.ts) 第 88 行起，失败于第 107 行。六组的 `progress.json` 均保留 `discovery` 附件和入口注释。原始错误如下。

```text
Error: Unknown total must not imply a measured percentage

expect(received).not.toMatch(expected)

Expected pattern: not /\d+\s*%/
Received string:      "Syncing 0%"
```

**归属 02c。** [TitleBar.tsx](../../src/app/TitleBar.tsx) 第 25 行调用共享 `selectProgress`，第 75 行用 `sync.value ?? 0` 给含百分号的文案赋值。[进度模型](../../src/features/sessiongraph/sync/model/index.ts) 第 48–49、64 行对该阶段返回 `null`。[IndexPanel](../../src/features/sessiongraph/query/view/IndexPanel.tsx) 第 92、118 行和 [向导](../../src/features/sessiongraph/sync/view/useSyncWizard.ts) 第 61 行保留不定状态。顶栏为新旧壳共用，两种回退都无法消除此显示差异。

请 02c 在值未知时保留同步中及打开向导的入口，避免显示数字百分比，已知进度保持原有行为。由 08 在新目录重建并重测六组，未知总量、已知进度及原回归全绿后再交主控裁定。08 未代改作者实现、共享文案或作者测试。

## 构建、入口和回归矩阵

下表省略 `VITE_FLOCK_UI_`。未列的开关均未设置。布尔值顺序为 `shell / rooms / goals / connections / sessiongraph / operations`，1 为真，0 为假。每行的 Chrome 列为通过数/执行数。

| 构建环境 | 六开关 | Chrome 实际入口 | 既有回归 | 08 新增 | 本机证据 |
|---|---|---|---:|---:|---|
| 全未设 | 110110 | 新壳、新房间、新连接、新页、新向导 | 61/61 | 1/2 | [default](./output/08d7-sg-default/) |
| SESSIONGRAPH=1 | 110110 | 同默认 | 61/61 | 1/2 | [enabled](./output/08d7-sg-enabled/) |
| SESSIONGRAPH=0 | 110100 | 新壳、新房间、新连接、旧页、旧向导 | 58/58 | 1/2 | [zero](./output/08d7-sg-zero/) |
| SESSIONGRAPH=invalid | 110100 | 同域关闭 | 58/58 | 1/2 | [invalid](./output/08d7-sg-invalid/) |
| SHELL=0 | 010110 | 旧壳、旧房间、旧连接、旧页、旧向导 | 24/24 | 1/2 | [shell-zero](./output/08d7-sg-shell-zero/) |
| SHELL=invalid | 010110 | 同壳关闭 | 24/24 | 1/2 | [shell-invalid](./output/08d7-sg-shell-invalid/) |

六组均运行完整 `tsc --noEmit && vite build`，各转换 1888 个模块，退出 0，保留 Vite 主包大于 500 kB 的既有警告。三对产物各自的全部 8 个文件名和 SHA-256 一致，SessionGraph 基线截图也在组内哈希一致。六份主包均独立比对了 02c 相应产物和前次 08c 对应路径的主包，缺省组与前次 08c 的显式开启组一致。

| 构建对 | 主包 | SHA-256 |
|---|---|---|
| default / enabled | `index-CAZ8q06I.js` | `7F1EFAF0D8B77433B7F6AC77126C5C51582EB5EBB177EC89E3662CF90AA44233` |
| zero / invalid | `index-B-Hfi_es.js` | `55F6968B218A145CB0C84D982D69E378C3382A6F143A022A4CD2DE6301152FE1` |
| shell-zero / shell-invalid | `index-_pqh9toV.js` | `EEBCD359D96C4DBD4E3351CB764904FDC567D55DBC9C64BF83B6C7AB3E6951D4` |

- [默认构建环境](./output/08d7-sg-default/build-env.json) 的进程与 Vite 生产值均为 `{}`。[主包](./output/08d7-sg-default/artifact.json) 中 shell、rooms、connections、sessiongraph 为真，goals、operations 为假。壳回退时域原始值仍为真，实际入口受 `routes.tsx:32,40` 和 `OverlayHost.tsx:12` 约束。两个旧壳组都实测旧页面和旧向导。
- 新页和新向导由 `[data-query-layout]`、`[data-sync-wizard]` 独立确认，旧页和旧向导由 `.sg-mode-toggle`、`.sg-orbit-stage` 确认。新入口的页面、向导与顶栏在解析阶段同为 50%，推送写入阶段后同为 96%。释放先前挂起的 50% 轮询并等待响应、绘制后仍为 96%。回退组对照的是顶栏和旧向导，未要求旧页面显示已知数值。六组均单 WS、同步轮询峰值 1。
- S1 两组各 2/2，包含同 ID 跨节点、降级与远端错误、键盘信号、读取中关闭、迟到隔离、回焦、返回选择和避免重复原始事件读取。S2 新组各 2/2，回退各 1/1。验证新向导启动互锁、失败保稿、不定进度与终态错误。六组公共场景均验证 710 ms 慢读下轮询峰值 1、隐藏与减动暂停、恢复、完成后 Canvas 和 SVG 循环停止。
- 六组均含 02 和 08 的壳、房间、连接回归，覆盖十页、通知单次消费、恢复滚动、错误和空响应、断线、离页及跨房回放、按交付 ID 互锁、权限串行和草稿。四组新壳另各跑 R2 九项、R3 两项、F2 七项、F3 三项、F4 七项。
- [全量 Vitest](./output/08d7-sg-checks/vitest.log) 47 文件 504/504，含 02 的 50 项、S1 的 37 项、S2 的 38 项、08 的 11 项。QA、02/06 及相关 E2E 严格类型检查、`git diff --check -- .` 均退出 0，Git 保留既有 `SettingsView.tsx` 换行转换提示。
- [环境](./output/08d7-sg-checks/versions.json) 为 Windows、PowerShell 7.6.9、Node 26.14.0、pnpm 10.30.3、Vite 6.4.6、Vitest 3.2.7、Playwright 1.66.1、Chrome 159.0.8154.113。初始视口 900×620，合成 HTTP、WS 和 IPC。未验证真实 Hub、Tauri WebView、原生升级或全量 240 场景。
- 前后对照 [311 份初始输入](./output/08d7-sg-checks/inputs-start.json) 和 [312 份最终输入](./output/08d7-sg-checks/inputs-end.json)，唯一新增为 `e2e/08/sessiongraph.spec.ts`。其他写入仅本报告及忽略目录 `qa/ui/output/08d7-sg-*`。无新生产导出或接口。

## 命令与证据

在 `apps/flock-desktop` 下串行执行。每组使用全新的单层目录 `qa/ui/output/08d7-sg-<组名>`，Playwright 仅读取对应的 `dist`。主记录为 [summary.json](./output/08d7-sg-checks/summary.json)，[results.json](./output/08d7-sg-checks/results.json) 逐条记录预期、实际状态和次数。目录内的 `build-env.json`、`artifact.json`、`dist.sha256`、`strict-env.json`、`progress-env.json`、`exit.log` 和各阶段日志、JSON、截图、失败轨迹均为本机忽略证据。

- [build.ps1](./output/08d7-sg-checks/build.ps1) 每轮清空进程内所有 `VITE_FLOCK_UI_*`、测试目录、通道和严格模式变量，再按表仅注入一个指定变量或保留全空。执行前同时断言进程环境和 Vite `loadEnv("production", process.cwd(), "VITE_FLOCK_UI_")`，构建后直接提取主包的六个布尔值。
- [strict.ps1](./output/08d7-sg-checks/strict.ps1) 只给测试进程提供用例需要的字面量。四组新壳给 `CONNECTIONS=1`，旧壳保留 `SHELL=0/invalid` 并不设连接变量。默认及显式开启给 `SESSIONGRAPH=1`，域回退给 `0/invalid`，旧壳给 `0` 以收集旧向导分支。新壳下 Playwright 配置自行将缺省 `ROOMS` 解析为 `1`。新页组才收集 S1，回退组排除 S2 的 `new SyncWizard`，保留公共动画用例。沿用 [08c 边界](./08c-sessiongraph.md)，不收集两条已知的 `07c ` 日志缺陷复现。
- [extra.ps1](./output/08d7-sg-checks/extra.ps1) 单独运行新增的 08 跨组件断言，启动时按构建环境原值设置，默认组的六个开关全未设置。该用例自行识别壳与域的组合，并断言页面、向导的 DOM 标记互斥。
- [unit.ps1](./output/08d7-sg-checks/unit.ps1)、[type.ps1](./output/08d7-sg-checks/type.ps1) 与 [audit.mjs](./output/08d7-sg-checks/audit.mjs) 分别保留全量 Vitest、类型检查和逐项审计。复跑请另选新前缀，保留原目录。

以下汇总实跑命令主体，各组完整参数见对应的环境文件和脚本。

```powershell
pnpm build --outDir "$folder/dist"
pnpm test:ui --maxWorkers=1 --minWorkers=1 --no-cache --reporter=verbose
$env:FLOCK_UI_TEST_BUILD=$name
$env:FLOCK_UI_CHANNEL='chrome'
$env:FLOCK_UI_STRICT='1'
$env:PLAYWRIGHT_JSON_OUTPUT_FILE="$folder/strict.json"
pnpm test:e2e @targets --grep-invert $exclude --workers=1 --retries=0 '--reporter=list,json' "--output=$folder/strict"
$env:PLAYWRIGHT_JSON_OUTPUT_FILE="$folder/progress.json"
pnpm test:e2e e2e/08/sessiongraph.spec.ts --workers=1 --retries=0 '--reporter=list,json' "--output=$folder/progress"
pnpm exec tsc --noEmit -p qa/ui/tsconfig.json
git diff --check -- .
node qa/ui/output/08d7-sg-checks/audit.mjs
```
