# 08c.operations 默认开启复验 · 08d 九任

**PASS。operations 默认开启通过。shell、rooms、connections、sessiongraph、operations 五域默认通过，goals 仍关闭。**

2026-12-27，工作树 `.tmp/ui-refactor`，`refactor/desktop-ui`，`f043b93de3a382757fc0a73b5887d24496345951` 加共享未提交内容。承接 [08op9 退修复验](./08c-operations-retest.md)。[对照 08op9 最终输入](./output/08op10/delta-08op9.json) 只有 `src/app/features.ts` 和 `tests/ui/02/{operations.test.tsx,runtime.test.ts,commandLogs.test.tsx}` 变化。将 [features.ts 第 8 行](../../src/app/features.ts#L8) 的缺省表达式在内存中还原后，文件 SHA-256 与上轮完全相同。壳联动 `features.shell && features.operations` 保留。

## 生产构建与 Chrome 入口

[默认组构建环境](./output/08op10-default/build-env.json) 的 UI 进程变量和 Vite production loadEnv 结果均为 `{}`，测试构建选择器为 null。[主包](./output/08op10-default/artifact.json) 内六位 **110111**，位序为 shell、rooms、goals、connections、sessiongraph、operations。[空串组](./output/08op10-empty/build-env.json) 在两处都保有值为 `""` 的 OPERATIONS 键。七组独立构建均退出 0，各转换 1904 个模块，保留原有大于 500 kB 警告。每组均先清除所有 VITE_FLOCK_UI_*，仅设表中列出的值。

[产物对照](./output/08op10/build-compare.json) 复算 08op9 六组和本轮七组共 104 个文件。每组 dist 的 8 个文件名和 SHA-256 全部与对应上轮产物相同，A 对应 08op9-enabled，B 对应 08op9-zero，C 对应 08op9-shell-zero。

| 产物 | 主包 | SHA-256 |
|---|---|---|
| A | `index-Co0HDee_.js` | `5447AF0C157BA8CC6870578F19C13FDEC55BAE78CDF6F79D8F639832895349FA` |
| B | `index-DVxSl35o.js` | `420E400B4F13EE7A942CDF0CBE43E184D09EBBFB4DAEAB0E52E3DC7480784242` |
| C | `index-CQjlwGgz.js` | `8F5EBF8F0D498E55D18F4FF40BB288DB26C5874855FDF130B6C29B3393A3788D` |

[默认专项 19/19](./output/08op10-default/gate.json) 与 [默认补充 3/3](./output/08op10-default/delivery.json) 已通过。Chrome 进入 Harness、MCP、Skills 三个新目录、日志 listbox、设置更新标题和新 Onboarding，旧标记互斥，Goals 为旧页。预览 8/8 与点击后根节点画布、正文、强调色相同。引导关闭、跳过、完成对应 dismissed/3、skipped/0、complete/0，旧键分别缺失、1、1。连续推送 64–183，浏览器按序收到全部 120 帧，键盘遍历虚拟窗口逐条读出 183–64，1 次 GET、1 次 WS、连接峰值 1。首读挂起时两次清空及重复 ID 交错，迟响应后仅保留 56、55、54。

## 实际入口与场景

| SHELL | OPERATIONS | 开关 / 产物 | 浏览器实际入口 | 严格回归 | 专项 | WS / 补充 |
|---|---|---|---|---:|---:|---:|
| 缺省 | 缺省 | 110111 / A | [新壳新运维](./output/08op10-default/) | [103/103](./output/08op10-default/strict.json) | [19/19](./output/08op10-default/gate.json) | [2/2](./output/08op10-default/focus.json) / [3/3](./output/08op10-default/delivery.json) |
| 缺省 | 1 | 110111 / A | [新壳新运维](./output/08op10-enabled/) | [103/103](./output/08op10-enabled/strict.json) | [19/19](./output/08op10-enabled/gate.json) | [2/2](./output/08op10-enabled/focus.json) / [3/3](./output/08op10-enabled/delivery.json) |
| 缺省 | 0 | 110110 / B | [新壳旧运维](./output/08op10-zero/) | [80/80](./output/08op10-zero/strict.json) | [6/6](./output/08op10-zero/gate.json) | [2/2](./output/08op10-zero/focus.json) / [3/3](./output/08op10-zero/delivery.json) |
| 缺省 | invalid | 110110 / B | [新壳旧运维](./output/08op10-invalid/) | [80/80](./output/08op10-invalid/strict.json) | [6/6](./output/08op10-invalid/gate.json) | [2/2](./output/08op10-invalid/focus.json) / [3/3](./output/08op10-invalid/delivery.json) |
| 缺省 | `""` | 110110 / B | [新壳旧运维](./output/08op10-empty/) | [80/80](./output/08op10-empty/strict.json) | [6/6](./output/08op10-empty/gate.json) | [2/2](./output/08op10-empty/focus.json) / [3/3](./output/08op10-empty/delivery.json) |
| 0 | 1 | 010111 / C | [旧壳旧运维](./output/08op10-shell-zero/) | [43/43](./output/08op10-shell-zero/strict.json) | [6/6](./output/08op10-shell-zero/gate.json) | [2/2](./output/08op10-shell-zero/focus.json) / [3/3](./output/08op10-shell-zero/delivery.json) |
| invalid | 1 | 010111 / C | [旧壳旧运维](./output/08op10-shell-invalid/) | [43/43](./output/08op10-shell-invalid/strict.json) | [6/6](./output/08op10-shell-invalid/gate.json) | [2/2](./output/08op10-shell-invalid/focus.json) / [3/3](./output/08op10-shell-invalid/delivery.json) |

**主验收 600/600**，严格回归 532/532、入口专项 68/68。独立 WS 监听 14/14，长突发、清空与首读或键盘位置 21/21。[28 份结果共 635 次执行](./output/08op10/totals.json)，unexpected、skipped、flaky 和 retry 均为 0。每条预期成功并执行一次。[逐组统计](./output/08op10/summary.json)、[逐条结果和附件](./output/08op10/results.json)、[观测值](./output/08op10/observations.json)、[用例对照](./output/08op10/coverage.json) 均保留。按文件、标题及预期值比对 08op9，默认与显式开启对应上轮 enabled，空串对应上轮 zero，其他组对应同名产物，28 组收集均一致。

- A 组均进入新壳、RoomsPage、RosterPage、FederationPage、SessionGraphPage、SyncWizard、新运维五页及新引导，Goals 仍为旧页。每组覆盖十入口、快捷键、队列、跨房隔离及阅读位置、七条配对、权限草稿、异节点与迟响应、同步进度和停绘。A 组各执行 A2 5 项、H1 8 项、M1 7 项、K1 8 项、O1 7 项、T1 3 项。三风格目录、确认防重、取消零写、失败保稿、更新与电源诊断、重置回焦、系统明暗切换及偏好不变均通过。
- B 组保留前四个已启用域，运维三页为旧工具栏，日志和设置为旧页，旧 OnboardingWizard 可重播。C 组即使显式 OPERATIONS=1 也只挂载旧壳、旧页及旧引导。各组均确认单一 main、单一引导、旧目标内容、歧义 peer 或来源不误写和锁定对象保护。
- 七组均为单 WS，峰值 1。六帧慢发和连续发送都收到 51–56，列表显示 56–51。120 帧均完整有序。五个旧入口还验证首读 500 后手动重试，含排队热事件和历史，最终 53、52、51、2、1，总计两次 GET。两组新入口推入 #601 后 #1 的相对 y 均为 345 px，scrollTop 补偿 76 px，键盘切守护进程再返回保留 #1。CLI × 失败仅剩 #1。

## 命令与测试范围

[环境](./output/08op10/versions.json) 为 Windows、PowerShell 7.6.9、Node 26.14.0、pnpm 10.30.3、Vite 6.4.6、Vitest 3.2.7、Playwright 1.66.1、Chrome 159.0.8154.113。工作目录 `apps/flock-desktop`。完整实跑脚本见 [build](./output/08op10/build.ps1)、[run](./output/08op10/run.ps1)、[strict](./output/08op10/strict.ps1)、[single](./output/08op10/single.ps1)、[check](./output/08op10/check.ps1) 与 [finish](./output/08op10/finish.ps1)。重跑请用空的新前缀，保留原始证据。

```powershell
pnpm build --outDir "$folder/dist"
$env:FLOCK_UI_TEST_BUILD=$name
$env:FLOCK_UI_CHANNEL='chrome'
$env:FLOCK_UI_STRICT='1'
$env:PLAYWRIGHT_JSON_OUTPUT_FILE="$folder/$phase.json"
pnpm test:e2e @targets --workers=2 --retries=0 '--reporter=list,json' "--output=$folder/strict"
pnpm test:e2e e2e/08/operations-logs.spec.ts e2e/08/operations.spec.ts --workers=1 --retries=0 '--reporter=list,json' "--output=$folder/gate"
pnpm test:e2e e2e/08/operations-ws.spec.ts --workers=1 --retries=0 '--reporter=list,json' "--output=$folder/focus"
pnpm test:e2e e2e/08/operations-delivery.spec.ts --workers=1 --retries=0 '--reporter=list,json' "--output=$folder/delivery"
pnpm exec tsc --noEmit -p qa/ui/tsconfig.json
pnpm exec tsc --noEmit -p qa/ui/output/08op10/checks.json --lib 'ES2024,DOM,DOM.Iterable'
git diff --check -- .
pnpm test:ui --maxWorkers=1 --minWorkers=1 --no-cache --reporter=verbose
node qa/ui/check-gates.mjs
node qa/ui/output/08op10/verify.mjs
node qa/ui/output/08op10/audit.mjs
```

`$name` 是 qa/ui/output 下一级目录名，`$folder` 是组目录，`$phase` 对应各轮。每组均用各自的静态 dist 及合成 HTTP、WS、IPC。**空环境指生产构建。** 已有 E2E 部分用例要求字面值 1，构建结束后仅为测试收集设置有效入口。默认组 [strict-env](./output/08op10-default/strict-env.json) 的 CONNECTIONS、SESSIONGRAPH、OPERATIONS 均为 1，Playwright 仅在新壳补缺省 ROOMS=1。两种旧壳组把前三项解析为 0，实际产物的 operations 位仍为 1。没有修改开关代码、Playwright 配置或测试断言。

回退组 gate 对 operations.spec.ts 使用 `--grep '08c operations (selects|never|rejects|blocks)'`。strict 按旧入口适用性排除新页专属用例，具体见 [空串组](./output/08op10-empty/strict-env.json) 与 [旧壳组](./output/08op10-shell-zero/strict-env.json)。旧 LogsView 已登记的方向键和 500 条截断两例仍按上一轮规则排除，未计为修复，两个新页组实跑这两例。

## 最终核验和下一步

- [全量 Vitest](./output/08op10/vitest.log) 51 文件 **534/534**，耗时 133.32 秒。[分包](./output/08op10/vitest-totals.json) 含 02 的 69 项、07 的 178 项、08 的 11 项。应用类型随七次构建通过。[检查退出码](./output/08op10/checks.log) 中 QA、ES2024 额外严格类型、Git 差异、Vitest 均为 0。[差异日志](./output/08op10/diff.log) 仅有旧 SettingsView.tsx 的 CRLF 转 LF 提示。
- [构建前](./output/08op10/inputs-start.json)、[构建后](./output/08op10/inputs-built.json)与[最终输入](./output/08op10/inputs-end.json) 的 322 项逐路径哈希一致。[最终构建核验](./output/08op10/build-audit.log)、[统计审计](./output/08op10/audit.log) 通过。[工作树状态增量](./output/08op10/status-delta.json) 仅本报告。另写忽略目录 `qa/ui/output/08op10`、`08op10-*` 的脚本和证据。无生产、测试源、开关、导出或依赖变更，08op9 原证据保留。未同步、提交、推送、建 PR、派代理或 fork。
- **主控可标记 operations 默认通过。** 这次验证覆盖前五个已启用域和旧 Goals。未跑 08d 全矩阵、长期积压、原生 WebView 或真实升级。[G4、G5 本地检查](./output/08op10/gates.log) 均为 **BLOCKED**，本地缺目标 DAG 和原测、原生升级验证文件，参考提交均非当前 HEAD 祖先。goals 继续关闭，清理与全量验收按 v2 后续依赖安排。
