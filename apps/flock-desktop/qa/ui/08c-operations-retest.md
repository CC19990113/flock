# 08c.operations 退修复验 · 08d 九任

**PASS。02c.operations、L1.V、T1.V 六项退修通过，operations 接线门已通过。主控可派 02c.operations 开默认值，再交 08 复验。**

2026-12-26 至 27 日，Windows 共享工作树 `.tmp/ui-refactor`，`refactor/desktop-ui`，`f043b93de3a382757fc0a73b5887d24496345951` 加共享未提交内容。按 v1 与 v2 的 08c 接线门执行，承接 [上一轮 FAIL](./08c-operations.md)、[八包前置门](./08d9-operations-gate.md) 和 [SessionGraph 默认验收](./08d8-sessiongraph-default-retest.md)。[开关](../../src/app/features.ts) 未动，shell、rooms、connections、sessiongraph 默认开启，operations 与 goals 默认关闭。

## 六项退修与独立验证

[原六项单 worker 复跑](./output/08op9-enabled/repeat.json) **6/6**，无跳过、意外失败、flaky 或重试。原 [日志场景](../../e2e/08/operations-logs.spec.ts)、[主题比较](../../e2e/08/operations.spec.ts) 与 [六帧监听](../../e2e/08/operations-ws.spec.ts) 沿用上轮文件及断言。

| 归属与复现 | 本轮 Chrome 结果 |
|---|---|
| 02c.operations 突发丢帧 | [新入口](./output/08op9-enabled/focus.json)和[默认旧入口](./output/08op9-default/focus.json)各 2/2。慢发、突发均在同一 socket 观察到 51–56，DOM 完整显示 56–51，每例 GET、WS 打开数和峰值均 1。 |
| L1.V 清空后重挂载 | 12 条 → WS 清空 → 空列表 → 房间 → 返回日志。第二次 GET 的 #51 可见，继续推送 #52 后共 2 条，单 WS。 |
| L1.V 组合筛选 | 从 4 条样本依次选择 CLI、失败。最后一次 GET 为 `?limit=200&source=cli&ok=false`，两按钮同时选中，仅有 `log-row-log-1`。 |
| L1.V 600 条锚点 | 3 次 GET 加载 600 条，End 选 #1，头插 #601。列表高度 45606 → 45682，scrollTop 45185 → 45261，补偿 76 px。#1 相对列表 y 保持 345 px，偏移 0。 |
| L1.V 键盘往返 | 独立从 600 条末行切至守护进程，出现 INFO ready 后返回。两次方向键都正确移焦，#1 仍在视口且被选中。往返前后 scrollTop 均 45185、相对 y 均 345 px，命令列表总计 3 次 GET。 |
| T1.V 主题预览 | 两个明暗候选和三个风格各两种明暗共 8/8，逐项比较点击前预览继承的画布、正文、强调色与应用后的根值，24 个值全部相同。 |

[新入口补充](./output/08op9-enabled/delivery.json)、[旧入口补充](./output/08op9-default/delivery.json)各 3/3。使用 [新增 08 测试](../../e2e/08/operations-delivery.spec.ts) 只读观察浏览器的 WS，从合成服务连续发送 64–183。收到的 120 帧按序完整。新入口用 Home 与方向键逐条读取虚拟列表的选中行，旧入口读全部实际行，均为 183–64，无缺失、重复或额外 GET。首读挂起时发送 `51,52,clear,53,clear,54,55,54,56`，释放含 12 条的旧响应后，两入口仅剩 `56,55,54`。旧入口另测离页排队 #51，首读 500 后再推 #52，手动重试成功后推 #53，显示 `53,52,51,2,1`，总计 2 次 GET。每例 WS 打开、存活、峰值均 1。

[新设置 5/5](./output/08op9-enabled/settings.json)、[旧设置 3/3](./output/08op9-default/settings.json)。中文 Instrument 跟随系统浅 → 深 → 浅时，预览两半分别对应实际背景和三个令牌，偏好保持不变。模拟更新展示版本、包名、大小，不安装。取消重置回焦，新入口另验取消偏好不变、确认恢复 system / graphite 并回焦。模拟更新与电源错误原文在重挂载后仍可见，无虚报最新或安装调用。

## 构建与范围

[输入范围](./output/08op9/scope.json) 按 08op8 最终 318 项逐文件比较。构建前 321 项，11 项修改、3 项新增均在报备范围。02c 涉及 `src/api.ts`、`src/app/{controller.ts,routes.tsx}`、新增 `src/runtime/commandLogs.ts` 和 `tests/ui/02/commandLogs.test.tsx`。L1 涉及 `src/features/logs/model/index.ts`、`src/features/logs/view/{LogsPage.tsx,VirtualLogList.tsx,logs.module.css}` 及新增 `tests/ui/07/L1/logs.interactions.test.tsx`。T1 涉及 `src/features/settings/{SettingsPage.tsx,settings.module.css}`、`tests/ui/07/T1/settings.test.tsx`、`e2e/07/T1/settings.spec.ts`。比较范围是清单列出的构建和测试输入。

[环境](./output/08op9/versions.json) 为 PowerShell 7.6.9、Node 26.14.0、pnpm 10.30.3、Vite 6.4.6、Vitest 3.2.7、Playwright 1.66.1、Chrome 159.0.8154.113。六组串行生产构建均退出 0，各转换 1904 个模块，保留大于 500 kB 的既有警告。逐组清除 VITE_FLOCK_UI_*，核对进程、Vite production loadEnv 与主包内布尔值。仅列 SHELL 和 OPERATIONS，其他变量未设置。位序为 shell、rooms、goals、connections、sessiongraph、operations。

[构建对照与完整哈希](./output/08op9/build-compare.json) 复算上轮和本轮六组各 8 文件，每份清单均匹配。相同字母的完整 dist 文件名和哈希一致。三类主包均随退修更新，开关位与上轮相同。

| 组别 | 主包 | SHA-256 |
|---|---|---|
| A 默认、关闭、非法值 | `index-DVxSl35o.js` | `420E400B4F13EE7A942CDF0CBE43E184D09EBBFB4DAEAB0E52E3DC7480784242` |
| B 开启 | `index-Co0HDee_.js` | `5447AF0C157BA8CC6870578F19C13FDEC55BAE78CDF6F79D8F639832895349FA` |
| C 旧壳两组 | `index-CQjlwGgz.js` | `8F5EBF8F0D498E55D18F4FF40BB288DB26C5874855FDF130B6C29B3393A3788D` |

## 六组 Chrome 审计

**主验收 478/478**。分为严格回归 429/429、operations 专项 49/49。另列六组 WS 观察 12/12、补充长突发与清空等 18/18、原六项与设置提前复验 14/14。27 份 Playwright JSON 共 522 次执行，含独立重复验证。全部预期成功且每轮各执行一次，unexpected、skipped、flaky、retry 均为 0。详见 [分类总数](./output/08op9/totals.json)、[逐组逐文件统计](./output/08op9/summary.json)、[逐项状态和附件](./output/08op9/results.json)、[原始观测值](./output/08op9/observations.json)、[对比上轮标题和预期](./output/08op9/coverage.json)。上轮主验收 472 条全部保留，增量是各组新增 1 条 T1 系统明暗测试。六组均验证了 120 帧和清空交错，新入口额外验证守护进程往返，五个回退组额外验证旧页 500 后手动重试。

| SHELL | OPERATIONS | 六位 / 产物 | 浏览器入口 | 严格回归 | 专项 | WS / 补充 |
|---|---|---|---|---:|---:|---:|
| 缺省 | 缺省 | 110110 / A | [新壳旧页](./output/08op9-default/) | [80/80](./output/08op9-default/strict.json) | [6/6](./output/08op9-default/gate.json) | [2/2](./output/08op9-default/focus.json) / [3/3](./output/08op9-default/delivery.json) |
| 1 | 1 | 110111 / B | [新壳新页](./output/08op9-enabled/) | [103/103](./output/08op9-enabled/strict.json) | [19/19](./output/08op9-enabled/gate.json) | [2/2](./output/08op9-enabled/focus.json) / [3/3](./output/08op9-enabled/delivery.json) |
| 缺省 | 0 | 110110 / A | [新壳旧页](./output/08op9-zero/) | [80/80](./output/08op9-zero/strict.json) | [6/6](./output/08op9-zero/gate.json) | [2/2](./output/08op9-zero/focus.json) / [3/3](./output/08op9-zero/delivery.json) |
| 缺省 | invalid | 110110 / A | [新壳旧页](./output/08op9-invalid/) | [80/80](./output/08op9-invalid/strict.json) | [6/6](./output/08op9-invalid/gate.json) | [2/2](./output/08op9-invalid/focus.json) / [3/3](./output/08op9-invalid/delivery.json) |
| 0 | 1 | 010111 / C | [旧壳旧页](./output/08op9-shell-zero/) | [43/43](./output/08op9-shell-zero/strict.json) | [6/6](./output/08op9-shell-zero/gate.json) | [2/2](./output/08op9-shell-zero/focus.json) / [3/3](./output/08op9-shell-zero/delivery.json) |
| invalid | 1 | 010111 / C | [旧壳旧页](./output/08op9-shell-invalid/) | [43/43](./output/08op9-shell-invalid/strict.json) | [6/6](./output/08op9-shell-invalid/gate.json) | [2/2](./output/08op9-shell-invalid/focus.json) / [3/3](./output/08op9-shell-invalid/delivery.json) |

- 仅 B 实际挂载五个新页与 Onboarding，A、C 均为旧页和旧引导。C 的 operations 位为真，壳关闭后实际进入旧页。每组只有一个 main、一个引导、单一 WS，Goals 仍为旧页。壳层、房间、连接、SessionGraph 公共回归全部通过。
- A1、A2、H1、M1、K1 保持通过。开启组目录 5/5、接入 8/8、MCP 7/7、技能 8/8。包含三风格筛选、确认和互锁、迟预览、变更失效、取消零写、编辑失败保稿、批量部分失败与回滚。六组均验证歧义 peer 不提供免审批、歧义来源不可预览、锁定对象不可接管、Esc 回焦。
- 新日志补验清空取消零写、确认一次、迟页不回填、离页迟响应隔离、同 ID 内容更新且不重复、复制和键盘操作。旧入口核实同 ID 去重，未将旧页重复 ID 的内容替换列为通过项。
- O1 7/7，另测新键为 dismissed/3、skipped/0、complete/0 时，旧键分别缺失、1、1。单独旧键或与旧 dismissed 冲突时均不自动打开，重播从首步开始。

## 实跑命令与退修边界

从 `apps/flock-desktop` 串行执行。完整参数与环境见 [build.ps1](./output/08op9/build.ps1)、[key.ps1](./output/08op9/key.ps1)、[regression.ps1](./output/08op9/regression.ps1)、[strict.ps1](./output/08op9/strict.ps1)、[single.ps1](./output/08op9/single.ps1)、[check.ps1](./output/08op9/check.ps1) 和每组的 `*-env.json`。重跑须改用空的独立前缀，保持本轮和 08op8 的现有目录不动。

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
pnpm exec tsc --noEmit -p qa/ui/output/08op9/checks.json --lib 'ES2024,DOM,DOM.Iterable'
git diff --check -- .
pnpm test:ui --maxWorkers=1 --minWorkers=1 --no-cache --reporter=verbose
node qa/ui/check-gates.mjs
node qa/ui/output/08op9/verify.mjs
node qa/ui/output/08op9/audit.mjs
```

每组 `$name` 指 qa/ui/output 下的一级目录名，`$folder` 指该目录，`$phase` 按轮次设置。strict 通过 [开启组参数](./output/08op9-enabled/strict-env.json)、[默认组参数](./output/08op9-default/strict-env.json)、[旧壳参数](./output/08op9-shell-zero/strict-env.json) 收集适用套件。回退组 gate 仅对 operations.spec.ts 使用 `--grep '08c operations (selects|never|rejects|blocks)'`。旧壳测试进程将 CONNECTIONS、SESSIONGRAPH、OPERATIONS 设为 0，新壳将前两项设为 1，Playwright 配置只在新壳补缺省 ROOMS=1。仅测试发现读取这些值，各组浏览器直接加载独立的生产静态产物。

沿用上轮收集规则，五个回退组不收集新页专属场景和旧 LogsView 已登记的两条 07c 复现（方向键、500 条截断）。[上轮旧页证据](./output/08op8-default/legacy.json) 保留，本轮没有把这两条旧页问题计为修复。开启组实际执行了这两条。新旧入口均用合成 HTTP、WS、IPC，未接真实 Hub，未执行真实写入或升级。120 帧覆盖有限突发，未测长期离页积压的内存上限。

## 最终复核与下一步

- [全量 Vitest](./output/08op9/vitest.log) 51 文件 **529/529**，耗时 160.21 秒。[逐项差异](./output/08op9/vitest-delta.json) 确认上轮 514 项均保留，新增 02 队列 4、L1 交互 8、T1 主题 3。[分包结果](./output/08op9/vitest-totals.json) 中 02 为 64，08 为 11，07 为 178（A1 33、A2 52、H1 16、M1 23、K1 21、L1 14、T1 9、O1 10）。02 的路由测试独立核对两条入口的逐帧顺序、清空、作用域退役与离页恢复。
- [退出码](./output/08op9/checks.log) 记录 QA 类型、额外 ES2024 严格类型、差异检查和全量 Vitest 均为 0。应用类型检查随六次构建通过。[Git 提示](./output/08op9/diff.log) 仅已有 SettingsView.tsx 的 CRLF 转 LF。另核对两个新增文件无尾空格或冲突标记。
- [构建前](./output/08op9/inputs-start.json)和[构建后](./output/08op9/inputs-built.json)的 321 项完全一致。[最终 322 项](./output/08op9/inputs-end.json)仅新增 [08 测试文件](../../e2e/08/operations-delivery.spec.ts)，无新增公共导出。另新增本报告和忽略的 `qa/ui/output/08op9`、`08op9-*` 证据。[工作树状态差异](./output/08op9/status-delta.json)、[构建核验](./output/08op9/build-audit.log)、[统计审计](./output/08op9/audit.log) 及 [最终核验命令](./output/08op9/finish.ps1) 均保留。未改生产、默认值、其他作者测试或旧证据，未同步、提交、推送、建 PR、派代理或 fork。
- [G4、G5](./output/08op9/gates.log) 本地均 **BLOCKED**。G4 缺目标 DAG 和原测，G5 缺原生升级验证文件，两个参考提交均非当前 HEAD 祖先。未验目标新页、08d 全矩阵、性能门、原生 WebView 和真实升级。
- **下一包 02c.operations** 由主控派发，仅开启 operations 默认值，goals 保持关闭。默认值变更后由 08 用新前缀重建，复验无环境变量的默认入口、新旧显式切换、非法值和旧壳回退。
