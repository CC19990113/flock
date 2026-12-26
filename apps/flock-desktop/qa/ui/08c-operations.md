# 08c.operations 集成验收 · 08d 八任

**FAIL，operations 保持默认关闭。** 02c.operations 的六组入口选择正确。开启组存在日志与设置预览的产品缺陷，详见下方复现。修复由原包作者完成，08 不修改生产或默认开关。

2026-12-26，工作树 `.tmp/ui-refactor`，`refactor/desktop-ui`，`f043b93de3a382757fc0a73b5887d24496345951` 加共享未提交内容。依据 v1 §§2–5 和 v2 §§2–4，只验本次 08c.operations，不是 08d 完整交付验收。沿用 [shell](./08d2-shell-default.md)、[rooms](./08c-rooms-default.md)、[connections](./08d5-connections-default-retest.md)、[sessiongraph](./08d8-sessiongraph-default-retest.md) 的默认 PASS 和 [八包前置门](./08d9-operations-gate.md)。未同步、切分支、推送、提交、创建 PR、代理或 fork。

## 六组生产产物与回退

[环境](./output/08op8/versions.json) 为 Windows、PowerShell 7.6.9、Node 26.14.0、pnpm 10.30.3、Vite 6.4.6、Vitest 3.2.7、Playwright 1.66.1、Chrome 159.0.8154.113。每组分别清除 VITE_FLOCK_UI_*，核对进程与 Vite production 的 loadEnv，完整 `pnpm build --outDir …/dist` 全部退出 0，1903 modules，均有大于 500 kB 的既有警告。每组保留 build-env.json、build.log、artifact.json、dist.sha256、dist/、各轮命令环境、日志、浏览器 JSON、截图及失败 trace。均在受控 HTTP、WS、IPC、剪贴板合成环境，无真实 Hub、用户数据或安装。

位序按 [features.ts](../../src/app/features.ts) 的 shell、rooms、goals、connections、sessiongraph、operations。未列变量一律未设。表中既有回归为 strict，专项为 gate；未纳入成绩的诊断另列。截图基线为中文 900×620，领域场景以英文为主，部分主动改窗。

| SHELL | OPERATIONS | 六位 | 主包与实际入口 | 既有回归 | 专项 |
| --- | --- | --- | --- | --- | --- |
| 缺省 | 缺省 | 110110 | A 新壳，旧运维 | [79/79](./output/08op8-default/strict.json) | [6/6](./output/08op8-default/gate.json) |
| 1 | 1 | 110111 | B 新壳，新运维 | [102/102](./output/08op8-enabled/strict.json) | [13/19](./output/08op8-enabled/gate.json) |
| 缺省 | 0 | 110110 | A 新壳，旧运维 | [79/79](./output/08op8-zero/strict.json) | [6/6](./output/08op8-zero/gate.json) |
| 缺省 | invalid | 110110 | A 新壳，旧运维 | [79/79](./output/08op8-invalid/strict.json) | [6/6](./output/08op8-invalid/gate.json) |
| 0 | 1 | 010111 | C 旧壳，旧运维 | [42/42](./output/08op8-shell-zero/strict.json) | [6/6](./output/08op8-shell-zero/gate.json) |
| invalid | 1 | 010111 | C 旧壳，旧运维 | [42/42](./output/08op8-shell-invalid/strict.json) | [6/6](./output/08op8-shell-invalid/gate.json) |

- A 为 `index-DeIsY5iM.js`，SHA-256 `9F13FE5604E29CA6C0DE139E11C52CB8B6957D5250C85DEA320EDC9B8EC9C620`。
- B 为 `index-CHY8Q0oU.js`，SHA-256 `C43B2A751EA3DFE3AC49A0413D875DE9EE70DE4026F05190A8541960661D9A16`。
- C 为 `index-BTiNEss9.js`，SHA-256 `21DE31282543D4A955FC6FB126F5F0516B830A692493858D511F96C116EF951A`。

同组字母对应的完整 dist 文件名及哈希一致。壳关闭时 operations 的构建布尔值仍为真，实际页面受 `features.shell && features.operations` 约束。浏览器直接读取各自静态产物。收集 02/03/05/06/07 及 08 的旧用例时，测试进程按有效入口解析字面值，详见每组 strict-env.json、gate-env.json。旧壳给测试进程 OPERATIONS=0、CONNECTIONS=0、SESSIONGRAPH=0，新壳给 CONNECTIONS=1、SESSIONGRAPH=1，Playwright 配置只在新壳补缺省 ROOMS=1。这些变量未参与生产构建。六组实测唯一 main、当前页、旧目标内容、三份目录或旧工具栏、日志 listbox 或旧行、设置标题或旧容器、单一引导弹窗，离页卸载，WS 打开、存活、峰值均为 1。

## 裁决与复现

六组 [主验收汇总](./output/08op8/primary.json) **466/472**。其中既有套件 423/423，独立专项 43/49。unexpected 6，skipped、flaky、retry 均 0。六条均预期成功且各执行一次，在同一开启产物 [独立单 worker 重跑](./output/08op8-enabled/repeat.json) 再次失败 6/6。复跑不计入主分母。完整 [分组统计](./output/08op8/summary.json)、[逐项结果与失败附件路径](./output/08op8/results.json)、[浏览器观测值](./output/08op8/observations.json)、[trace 内请求及实际响应首尾 ID](./output/08op8/trace-requests.json)。以下五条日志测试见 [operations-logs.spec.ts](../../e2e/08/operations-logs.spec.ts)，设置见 [operations.spec.ts](../../e2e/08/operations.spec.ts)。每个链接目录有 trace.zip、test-failed-1.png、error-context.md。

1. **02c.operations 共享热事件丢失，优先修复**。日志测试第 182 行。空列表连续推送 51–56 后只出现 56。[开启组失败](./output/08op8-enabled/gate/08-operations-logs-08c-ope-b2971-delivered-in-one-live-burst-e2e/)。另用 [独立 WS 观察用例](../../e2e/08/operations-ws.spec.ts) 在同一个浏览器 socket 附加只读监听器，[开启](./output/08op8-enabled/focus.json) 与 [默认回退](./output/08op8-default/focus.json) 各 1/2。两组均收到完整的 `51,52,53,54,55,56`，每次等页面显示后再发下一条能看到全部六条，连续发送只显示 `[56]`。每例仅 1 次 GET、1 次 WS 打开，峰值 1。排除重复连接和 mock 漏发。[connection.ts](../../src/runtime/connection.ts) 第 68–75 行逐帧分派，[controller.ts](../../src/app/controller.ts) 第 601–610 行只写最新 `liveCommandLog`，两条 [路由](../../src/app/routes.tsx) 第 263–283 行均只传单值。优先核查批量渲染间多次赋值被合并。修复要覆盖新旧入口，保留单 WS、按 ID 去重和清空顺序。
2. **L1 清空后重挂载丢新数据**。第 200 行。加载 12 条，发送 `command_logs_cleared`，确认空，切房间再回日志。第二次 GET 为 200，正文只有新条目 `log-51`，DOM 查找 `#log-row-log-51` 报 `element(s) not found`，Refresh 仍 disabled。[失败证据](./output/08op8-enabled/gate/08-operations-logs-08c-ope-69db6-ry-and-accepts-later-pushes-e2e/)。[LogsPage.tsx](../../src/features/logs/view/LogsPage.tsx) 第 265、307–316、343–350 行，重挂载清空序号引用从 0 开始，先启动首读，后把已有非零序号当新清空，递增代次并将 latestRequestRef 置空。与本地确认清空拦截迟页的通过场景分开处理。本例在 51 处终止，后续 52 未执行。
3. **L1 来源和结果无法取交集**。第 53 行。四条样本含 CLI/MCP 各成功、失败一条。依次点 CLI、失败，预期只剩 CLI 失败 #1。实际第二次请求仅 `?limit=200&ok=false`，CLI 的 aria-pressed 变成 false，显示 MCP #3 和 CLI #1。[失败证据](./output/08op8-enabled/gate/08-operations-logs-08c-ope-f7a18-outcome-in-the-same-results-e2e/)。模型支持组合，视图第 209–220、246、538–546 行用单个 filterKind 覆盖前一维度。
4. **L1 推送移动阅读锚点**。第 14 行。按 200 条一页加载 600 条，End 选 #1 后直接推 #601。选中 ID 仍为 `log-row-log-1`，详情稳定，但相对列表顶部的 y 从 351 变为 427 px，scrollTop 固定 45179，内容增高 76 px，当前阅读行被移出可视区。[失败证据](./output/08op8-enabled/gate/08-operations-logs-08c-ope-9f8b6-rives-above-600-loaded-rows-e2e/)。[VirtualLogList.tsx](../../src/features/logs/view/VirtualLogList.tsx) 按固定行高和 scrollTop 分窗，头插时需恢复原阅读锚点。
5. **L1 标签往返重置选择**。第 36 行。相同分页与选择，单独用方向键切到守护进程再返回，不改筛选、不推送。命令页再次 GET 200 条，`Expected: "log-row-log-1"`，`Received: "log-row-log-600"`。[失败证据](./output/08op8-enabled/gate/08-operations-logs-08c-ope-a8230-ter-a-daemon-tab-round-trip-e2e/)。视图的 subTab 触发 replace，[model/index.ts](../../src/features/logs/model/index.ts) 第 152–180 行替换后仅有第一页，原选择不在其中。按保留选中项要求记 FAIL。键盘切换和焦点本身正常。
6. **T1 预览没有使用候选主题的作用域**。设置测试第 157 行。读取候选缩略图继承的画布、正文、强调色令牌，与点击后根节点实际三色比较。8 次有 6 次不一致，两个相符项为当前已选项。例 Graphite 浅色下 Instrument 预览为 `#f4f4f6 / #111827 / #18181b`，实际应用后为 `#eef0f3 / #111827 / #04684b`。[失败证据](./output/08op8-enabled/gate/08-operations-08c-operatio-85b19-t-of-the-represented-choice-e2e/)。[SettingsPage.tsx](../../src/features/settings/SettingsPage.tsx) 第 52、73–83、316–365 行只传 data-layout，CSS 引用了真实变量，但缩略图继承当前根配色，未给候选应用 [themes.css](../../src/styles/themes.css) 的主题作用域。按 v1 §3 预览复用主题作用域和 T1 真实预览要求判定。

## 通过项和覆盖边界

- **02c 入口与前四域**。五页和引导按同一开关切换，未启用 Goals 新页。六组均跑 02 与 08 的壳、房间、连接、SessionGraph 公共回归，包括十入口、对话框快捷键、队列、跨房、交付锁、断线坏读、权限串行与草稿、同步状态、迟到轮询、离屏停绘。新壳四组再跑 R2/R3、F2/F3/F4、S1 和新向导。两组旧壳只收集有效入口。没有发现前四域新增回归。
- **A1、A2、H1、M1、K1**。在本次范围通过。新入口 A2 5/5、H1 8/8、M1 7/7、K1 8/8。三套风格统一搜索、状态、列表卡片和选择，命中同一组 ID，窄窗键盘返回。H1 单项及批量应用/回滚、免审批风险、取消零写、双击单次、逐对象部分失败、迟预览和同伴变动失效；M1 来源目标变化、迟预览、空目标、JSON 和表单失败保稿、删除确认；K1 编辑导入、导入路径及覆盖选项、来源变化、回滚和双击互锁。新旧共用 guard 见 [H1](../../src/features/harnesses/useHarnessOperations.tsx)、[M1](../../src/features/mcp/model/operations.ts)、[K1](../../src/features/skills/model/changes.ts)，三页消费 AssetList，旧页也调用 selectAssetRows。六组专项均过两个同类本地 peer 不提供免审批、MCP/Skills 同来源多路径不可预览、锁定对象禁接管、Esc 单层回焦和零写。旧入口只执行适用的作者场景及独立防误写测试，未将新目录专属用例计入回退。
- **L1 局部通过**。旧 07c 两条意图在新页通过，分窗加载 200/400/600，末行选择、单推 #601 后滚到顶仍保留 #1 详情，无重复。方向键、Home/End、守护进程、复制命令与输出的模拟剪贴板字串、取消清空零写、确认 DELETE 一次、迟到第二页不回填、离页旧请求无污染、单次离页推送、同 ID 更新去重通过。独立 [最后复核 2/2](./output/08op8-enabled/repro.json)。上述结果不抵消锚点、组合筛选、回切、清空重挂载和突发丢帧。
- **T1 局部通过**。官方 2/2 在六组均通过。模拟更新显示文件、大小和安装按钮。新入口 IPC 抛出 `QA check failure 712`、POST sleep 返回 HTTP 500 `QA sleep failure 713`，两条错误均进入 main 内 alert，卸载再进入仍有原文，未误报最新，未发安装命令。取消及确认重置都回焦，取消偏好不变，确认恢复 system / graphite。仅预览不通过。
- **O1 通过**。开启组官方 7/7。Esc、关闭按钮、遮罩和快捷入口、五步导航、紧凑中文 xl、回焦、重载续接均过。独立检查 `flock.desktop.onboardingState.v1` 的 dismissed/3、skipped/0、complete/0，分别对应 `flock.desktop.onboardingCompleted.v1` 缺失、`1`、`1`。旧键单独存在或与旧的 dismissed 冲突均抑制自动打开。重播从首步开始。注意 [controller.ts](../../src/app/controller.ts) 第 35–53 行先读旧键，旧键为 1 时运行时按已处理的 complete 初始化。skipped 和 complete 的不同记录仍保存在新键，重载未覆盖。按 v1 旧键沿用已处理语义与分开记账判定通过，不声称内存状态可区分历史 skip。旧壳引导只核回退和手动重播。

## 旧证据与单列诊断

- 08d8 之后初始 315 项输入对比，变化为 controller.ts、features.ts、OverlayHost.tsx、routes.tsx、runtime/updates.ts、tests/ui/02/operations.test.tsx、前任 e2e/08/operations-logs.spec.ts，详见 [差异](./output/08op8/delta-08d8.json)。[独立重建对比](./output/08op8/build-compare.json) 证明六份旧产物及对应一级别名各 8 个文件与本轮一致，保留为旁证。旧目录未写入。前任 [首轮 JSON](./output/08c-operations-full-20261226/operations-one/e2e-operations-one.json) 0/61 是 Missing desktop build，未进页面。[有效轮](./output/08c-operations-full-20261226/operations-one/e2e-operations-one-corrected.json) 57/61，前两轮均无 skipped、flaky 或 retry。[旧 trace 与截图核对](./output/08op8/previous-traces.json) 包含截图哈希、尺寸、像素抽样、帧数和页面标记。
- 旧基线与旧 07c 错查 .logs-row，改成按实际入口断言列表和完整 ID；前任两条连接失败时截图哈希相同，显示新 Federation 页，却在等旧入口的 `远端 beta · @west:beta`。本轮仅向测试进程注入正确收集值，未改连接用例，全部通过。前任最后一条日志失败已经出现 #601 并选中 #600，trace 中筛选和回切各自发起一次仅含 #600–401 的覆盖请求，不能只归因于定位器。此次拆开后复现了独立的回切丢选择。
- 本轮探索 [enabled probe](./output/08op8-enabled/probe.json) 10/18，unexpected 8。[default probe](./output/08op8-default/probe.json) 5/18，unexpected 1，skipped 12，恰为新页限定的 L1 七项及 T1/O1 五项。08 初测时只给 /peers 配了双 peer，实际控制器从 /status 读取，且 MCP 定位器同时命中内置网关与 atlas。补齐 /status、第二个 peer 的 sessions 和唯一目录键后，H1 两组、M1 开启组两项均过。余五条为产品问题，后续新增突发场景。gate 明确收集适用场景，无跳过。probe 原始用例保存在 output/08op8 的 operations-probe.ts 和 logs-probe.ts。
- [旧页严格复现](./output/08op8-default/legacy.json) 0/2，unexpected 2。ArrowRight 焦点 false，推 #601 后期望 #1 却见 #601。[旧 LogsView](../../src/components/LogsView.tsx) 第 398 行仍截到 500。归 07/L1 旧页已登记问题，五个旧页组的 strict 不含这两条，另对默认同哈希旧运维构建实测，没有伪记通过。上文 focus 是同一热事件问题的独立定位。repeat、focus、legacy、repro 与 probe 均不重复累计到主验收，本轮主验收与全部诊断合看共记录 522 个 Playwright 结果，expected 485、unexpected 25、skipped 12、flaky 0、retry 0。此口径含独立重复和测试装配错误，不是 522 个不同的场景。

## 文件、命令与下一步

08 修改 [baseline.spec.ts](../../e2e/08/baseline.spec.ts)、[repro.spec.ts](../../e2e/08/repro.spec.ts)、前任 [operations-logs.spec.ts](../../e2e/08/operations-logs.spec.ts)，新增 [operations.ts](../../e2e/08/operations.ts) 的测试专用 operations、oldestOf600(page)、pushAfterPaging(page, desktop)，新增 operations.spec.ts、operations-ws.spec.ts、本报告及忽略目录 output/08op8 和 output/08op8-*。没有生产导出变更。对照 [构建前](./output/08op8/inputs-start.json)、[构建后](./output/08op8/inputs-built.json) 和 [最终 318 项输入](./output/08op8/inputs-end.json)，仅上述 [六个 08 测试文件](./output/08op8/changed.json) 与开始时不同。

[全量 Vitest](./output/08op8/vitest.log) 49 文件 514/514，[分包](./output/08op8/vitest-totals.json) 含 02 的 60、08 的 11、07 的 167（A1 33、A2 52、H1 16、M1 23、K1 21、L1 6、T1 6、O1 10）。[QA、额外严格类型及 diff](./output/08op8/wire-types.log) 均退出 0，Git 仅已有 SettingsView.tsx 换行提示。额外类型检查首次继承 ES2022，02 用例出现 TS2550 Promise.withResolvers；随后 PowerShell 未引用逗号列表触发 TS6046。给 --lib 参数加引号后按 ES2024 通过，未改配置或被测源码。

从 apps/flock-desktop 串行运行。完整参数见 [build](./output/08op8/build.ps1)、[strict](./output/08op8/strict.ps1)、[single](./output/08op8/single.ps1)、[check](./output/08op8/check.ps1)、[recheck](./output/08op8/recheck.ps1)、[audit](./output/08op8/audit.mjs)。复测使用新输出前缀和当前测试源，勿执行历史复制快照的步骤。示例中的 folder 是 qa/ui/output 下的独立目录，name 仅含其一级名称。

```powershell
pnpm build --outDir "$folder/dist"
$env:FLOCK_UI_TEST_BUILD=$name
$env:FLOCK_UI_STRICT='1'
$env:FLOCK_UI_CHANNEL='chrome'
$env:PLAYWRIGHT_JSON_OUTPUT_FILE="$folder/strict.json"
pnpm test:e2e @targets --workers=2 --retries=0 '--reporter=list,json' "--output=$folder/strict"
$env:PLAYWRIGHT_JSON_OUTPUT_FILE="$folder/gate.json"
pnpm test:e2e e2e/08/operations-logs.spec.ts e2e/08/operations.spec.ts --workers=1 --retries=0 '--reporter=list,json' "--output=$folder/gate"
$env:PLAYWRIGHT_JSON_OUTPUT_FILE="$folder/focus.json"
pnpm test:e2e e2e/08/operations-ws.spec.ts --workers=1 --retries=0 '--reporter=list,json' "--output=$folder/focus"
pnpm test:ui --maxWorkers=1 --minWorkers=1 --no-cache --reporter=verbose
pnpm exec tsc --noEmit -p qa/ui/tsconfig.json
pnpm exec tsc --noEmit -p qa/ui/output/08op8/checks.json --lib 'ES2024,DOM,DOM.Iterable'
git diff --check -- .
node qa/ui/check-gates.mjs
```

strict 各组实际收集含适用的 --grep-invert，见每组 strict-env.json。开启组专项实跑时按 e2e/08/operations 前缀收集，随后新增 WS 观察文件，故复跑上面列出两文件避免重复。回退专项仅收集 operations.spec.ts 的 `--grep '08c operations (selects|never|rejects|blocks)'`，WS 两条另跑。最终 repro 额外复核开启组 07c，确保已修正的键盘场景不继承旧页已知失败标记。

1. 退 **02c.operations** 处理新旧共享 WS 丢帧，退 **L1.V** 处理清空序号、组合筛选、锚点与回切，退 **T1.V** 处理预览。先保持 operations 关闭。
2. 三方回执后由 08 换独立前缀，优先重跑六个失败场景及新旧 WS 对照，随后跑六组全回归，确认写保护和旧入口不退化。通过后才轮到 02c 更改默认并再次复验。
3. [G4、G5 本地核对](./output/08op8/gates.log) 均 BLOCKED。基线缺目标 DAG 与相应原测、原生升级验证文件，两个参考提交均非 HEAD 祖先。未验目标新页、240 场景、axe 全矩阵、原生 WebView 或真实升级，不以此替代最终交付门。
