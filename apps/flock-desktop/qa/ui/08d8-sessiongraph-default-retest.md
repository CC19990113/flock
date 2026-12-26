# 08d8 · SessionGraph 默认开启退修复验

**PASS。08d7 的顶栏阻断项已消除，主控可将 SessionGraph 标为默认通过并进入 operations。** 本次未切换任何开关。goals 和 operations 仍关闭。

2026-12-26，本地 `refactor/desktop-ui`，基线 `f043b93de3a382757fc0a73b5887d24496345951` 加共享未提交内容。对照 [08d7 原报告](./08d7-sessiongraph-default-retest.md) 和保留的 [失败证据](./output/08d7-sg-default/progress.log)，[输入差异](./output/08d8-sg-checks/delta-08d7.json) 仅有 02c 修改的 `src/app/TitleBar.tsx` 和新增的 `tests/ui/02/titlebar.test.tsx`。本次 08 仅新增本报告与忽略的 `qa/ui/output/08d8-sg-*` 证据、脚本。没有改动生产代码、测试断言、默认开关或导出接口。

## 原失败项

原 [08 用例](../../e2e/08/sessiongraph.spec.ts) 第 88 行起，测试文件 SHA-256 仍为 `1ED172581B28AB095A558AF68CACCBABD475439464C625EFECDA26333F8EFFD4`。六组未知总量均由上次的失败转为通过，已知进度与迟到轮询也全部通过。见 [默认组浏览器 JSON](./output/08d8-sg-default/progress.json) 和 [打开向导前的截图](./output/08d8-sg-default/progress/08-sessiongraph-08-session-9975b-e-page-wizard-and-title-bar-e2e/discovery.png)。

- **未知总量 6/6**。逐组比较 08d7 的发现阶段合成输入，内容相同。六组顶栏均从 `Syncing 0%` 变为 `SessionGraph sync in progress — click to view live progress`，不含数字百分比。点击前无向导，点击后恰好一个对话框。所有页面的进度条及两个新向导的进度条均为 `data-state="indeterminate"`，无 `aria-valuenow`。四个旧向导显示 `—`。新旧入口标记互斥。
- **已知进度 6/6**。新页、顶栏和新向导从解析阶段 50% 同步更新到写入阶段 96%。回退组比对顶栏和旧向导。释放此前挂起的 50% 轮询、等待响应和绘制后，仍为 96%。各组 WS 只开一次，连接峰值和同步轮询峰值均为 1。
- [TitleBar.tsx](../../src/app/TitleBar.tsx) 第 28–30、75–78 行给文本及按钮可访问名称复用同一标签，`null` 时使用现有本地化提示。作者 [顶栏测试](../../tests/ui/02/titlebar.test.tsx) 两项均通过。上述实时进度交互以英文运行，另有中文十页基线。

## 六组独立生产构建与 Chrome 结果

各组均执行完整 `pnpm build --outDir …/dist`，各转换 1888 个模块，退出 0。六次保留 Vite 大于 500 kB 的已有提示。下表省略开关前缀 `VITE_FLOCK_UI_`，未列项均未设置。布尔顺序为 shell、rooms、goals、connections、sessiongraph、operations，1 表示开启。

| 构建变量 | 主包六项 | 实际入口 | 既有回归 + 进度复验 | 合计与证据 |
|---|---|---|---|---|
| 全未设 | 110110 | 新壳、RoomsPage、RosterPage、FederationPage、SessionGraphPage、SyncWizard | 61 + 2 | [63/63](./output/08d8-sg-default/) |
| SESSIONGRAPH=1 | 110110 | 同默认 | 61 + 2 | [63/63](./output/08d8-sg-enabled/) |
| SESSIONGRAPH=0 | 110100 | 新壳、新房间、新连接、SessionGraphView、SessionGraphWizard | 58 + 2 | [60/60](./output/08d8-sg-zero/) |
| SESSIONGRAPH=invalid | 110100 | 同域关闭 | 58 + 2 | [60/60](./output/08d8-sg-invalid/) |
| SHELL=0 | 010110 | 旧壳、旧房间、旧连接、旧页、旧向导 | 24 + 2 | [26/26](./output/08d8-sg-shell-zero/) |
| SHELL=invalid | 010110 | 同壳关闭 | 24 + 2 | [26/26](./output/08d8-sg-shell-invalid/) |

[默认构建环境](./output/08d8-sg-default/build-env.json) 的进程和 Vite 生产环境均为 `{}`。[默认主包](./output/08d8-sg-default/artifact.json) 的前四个已验域按预期开启。壳回退组的 sessiongraph 原始布尔值仍为真，Chrome 实测页面与向导均受壳约束。六个主包的开关矩阵与 08d7 一致，主包哈希均随修复更新。每对产物的全部 8 个文件名、内容哈希一致，同对的中文 SessionGraph 基线截图哈希一致。

| 构建对 | 主包 | SHA-256 |
|---|---|---|
| default / enabled | `index-CfyPlwSI.js` | `DAA7EE8B4240F2B40E6307C22BE1AFCD9AECC435D4AB50FBEA5C7ECF37838D99` |
| zero / invalid | `index-D8Xeu5zQ.js` | `19C3EC05B3D4D874DFC835EBB16ACE1248F08870E27080432BBA1A1297DA588C` |
| shell-zero / shell-invalid | `index-UcvAMeQ6.js` | `8317302B933FD67DDC7AB2D4E904FE29EBAAC9AB3824DB04A3FBF7159A8BCC8A` |

## 回归和审计

- [汇总](./output/08d8-sg-checks/summary.json) 与 [逐项明细](./output/08d8-sg-checks/results.json) 确认 **298/298**，失败、跳过、flaky、重试均为 0。与 08d7 逐条对照组别、阶段、文件、标题、预期和执行次数。所有用例均预期成功且仅执行一次。构建前后、浏览器复验和最终 [313 个输入](./output/08d8-sg-checks/inputs-end.json) 的哈希一致。
- 两组新入口各过 S1 两项、S2 两项，覆盖同 ID 跨节点、降级与部分失败、请求中关闭、迟到隔离、返回选择、键盘回焦、同步启动互锁与失败保稿。六组均通过 S2 公共活动同步场景，包含 710 ms 慢响应、隐藏及减动停绘、恢复和完成后 Canvas、SVG 持续循环停止。
- 六组均执行 02 与 08 的壳层、房间和连接回归，包括十入口、通知单次消费、滚动恢复、断线与坏读、交付锁、跨房和离页归并、权限串行与草稿。四组新壳各另跑 R2 九项、R3 两项、F2 七项、F3 三项和 F4 七项。
- [全量 Vitest](./output/08d8-sg-checks/vitest.log) 48 文件 **506/506**，含 02 的 52 项、S1 的 37 项、S2 的 38 项、08 的 11 项。应用类型检查随六次构建通过。[QA 与 02/06 及相关 E2E 严格类型、差异检查](./output/08d8-sg-checks/types-exit.log) 均退出 0，Git 仅提示已有 `SettingsView.tsx` 换行转换。
- [环境](./output/08d8-sg-checks/versions.json) 为 Windows、PowerShell 7.6.9、Node 26.14.0、pnpm 10.30.3、Vite 6.4.6、Vitest 3.2.7、Playwright 1.66.1、Chrome 159.0.8154.113，初始 900×620。使用合成 HTTP、WS 和 IPC。未验真实 Hub、Tauri WebView、原生升级或全量 240 场景。

## 实跑命令与收集范围

从 `apps/flock-desktop` 串行运行。完整参数分别保存在 [构建](./output/08d8-sg-checks/build.ps1)、[进度](./output/08d8-sg-checks/extra.ps1)、[回归](./output/08d8-sg-checks/strict.ps1)、[Vitest](./output/08d8-sg-checks/unit.ps1)、[类型与差异](./output/08d8-sg-checks/type.ps1) 和 [审计](./output/08d8-sg-checks/audit.mjs) 脚本中。复跑使用新前缀。

```powershell
pnpm build --outDir "$folder/dist"
$env:FLOCK_UI_TEST_BUILD=$name
$env:FLOCK_UI_CHANNEL='chrome'
$env:FLOCK_UI_STRICT='1'
$env:PLAYWRIGHT_JSON_OUTPUT_FILE="$folder/progress.json"
pnpm test:e2e e2e/08/sessiongraph.spec.ts --workers=1 --retries=0 '--reporter=list,json' "--output=$folder/progress"
$env:PLAYWRIGHT_JSON_OUTPUT_FILE="$folder/strict.json"
pnpm test:e2e @targets --grep-invert $exclude --workers=1 --retries=0 '--reporter=list,json' "--output=$folder/strict"
pnpm test:ui --maxWorkers=1 --minWorkers=1 --no-cache --reporter=verbose
pnpm exec tsc --noEmit -p qa/ui/tsconfig.json
git diff --check -- .
node qa/ui/output/08d8-sg-checks/audit.mjs
```

构建阶段逐组清除所有 UI 环境变量，仅加入表中指定项。进度复验按构建原值启动，[默认组进度测试](./output/08d8-sg-default/progress-env.json) 启动前无 UI 变量。独立的 [严格回归收集器](./output/08d8-sg-default/strict-env.json) 仅在新壳组给 CONNECTIONS=1，新页组给 SESSIONGRAPH=1，旧页或旧壳给 SESSIONGRAPH=0 或 invalid。Playwright 配置仅在新壳下解析缺省 ROOMS=1。每组都直接加载自己的静态产物，测试变量不参与构建。

回退组不收集 S1 新页和 S2 新向导专属用例，旧壳另不加载新房间和新连接的附加套件。公共 02、08 和 S2 活动同步用例保留。与 08d7 相同，所有组均排除另属 operations 的两条既有 `07c ` 日志复现，未计入成绩。每组目录均保留构建和测试环境、哈希、命令日志、JSON 与截图，原 08d7 目录保持不变。
