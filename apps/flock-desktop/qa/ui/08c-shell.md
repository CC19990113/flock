# 08c.shell 复核记录

基线为 `refactor/desktop-ui` 的 `f043b93` 加共享工作树的未提交内容。Windows，Node 26.14.0，pnpm 10.30.3，Playwright 1.66.1，Chrome 通道，900×620 起测，使用隔离的合成 HTTP、WS 与 IPC。

**FAIL，保留旧壳默认。** 02c 暂不能默认打开 shell。两个构建均未设置领域开关。最后一次构建为显式关闭 shell 的回退产物。G4、G5 经 `node qa/ui/check-gates.mjs` 复查仍为 BLOCKED。

| 构建开关 | pnpm build | 严格壳层冒烟 | 本机证据目录 |
|---|---|---|---|
| `VITE_FLOCK_UI_SHELL=1` | 通过，`index-BBJ_6nfQ.js` | 12 通过，3 失败 | `qa/ui/output/08c-shell-enabled` |
| `VITE_FLOCK_UI_SHELL=0` | 通过，`index-BYqRZ-ny.js` | 13 通过，2 失败 | `qa/ui/output/08c-shell-rollback` |

两次构建主包均为 938.21 kB，Vite 提示超过 500 kB。更早的一次开启构建被在途 `src/features/roster/view/RosterPage.tsx` 的 TS6133、TS6196、TS1345、TS2322、TS2339 阻断。上述两次完整构建已恢复，表中未计入临时 Vite 单独构建。

## 复现及归属

1. **02c.shell，两个入口**。接入页提供八个合成客户端，向下滚动 180px，切到房间再回接入。实际 `scrollTop` 为 0，预期 180。复现用例为 `e2e/08/shell.spec.ts` 的 `restores the harnesses scroll position`。排查 `src/app/ViewHost.tsx` 中 keyed 子树切换与清理函数读取滚动位置的时序。
2. **02c.shell，新壳**。先读取成功，令房间列表返回缺少 title 的行，打开队列刷新。旧消息和过期提示均保留。按 Esc 回焦，直接点过期横幅的 Retry，5 秒超时。轨迹显示队列提示框 `Click to inspect pending and failed deliveries` 拦截指针，旧壳同场景恢复成功。复现用例为 `retains data on malformed lists`。先交 02 检查 `src/app/Queue.tsx` 与 `StatusBanners.tsx` 的相对位置，如需变更公共 Tooltip 由 01 处理。
3. **T1.V 联动，两个入口**。中文十页遍历到设置时 `locator('main') resolved to 2 elements`。当时 `src/components/SettingsView.tsx` 直接返回 `SettingsPage`，`src/features/settings/SettingsPage.tsx` 渲染内层 main，与 `ViewHost` 的 `main#desktop-content` 嵌套。operations 未开启。由 T1 核对旧入口隔离、地标与滚动容器。保留 `e2e/08/baseline.spec.ts` 原有唯一 main 要求。

每个失败子目录保留 `trace.zip`、`error-context.md` 与失败截图。通过 `pnpm exec playwright show-trace <trace.zip 路径>` 查看。重跑时需使用新输出目录，以保留原证据。

## 已通过范围与复跑

`pnpm test:ui tests/ui/02 tests/ui/08 --maxWorkers=1 --minWorkers=1 --no-cache` 通过 36 项，其中 02 为 26 项，08 为 10 项。浏览器实测包括入口互斥、十个导航顺序和徽标、48px 标题栏、56/208px 侧栏与 1040px 边界、手动折叠恢复、Ctrl/Meta+B、输入框和弹层保护、Esc 回焦、Web 解锁、断线重连、单 WS、离页 32 段流一次归并、目标通知选中第二目标并进入第二房间、配对通知跳联邦、空列表和 500 读失败保留数据。未接入的领域专属场景、旧 Goals 的任务级定位、原生平台和全量矩阵不计入本轮。

在桌面目录执行以下命令，先测新壳再回退，每次必须使用当次构建的 dist。

```powershell
$env:FLOCK_UI_STRICT='1'
foreach ($flag in '1','0') {
  $env:VITE_FLOCK_UI_SHELL=$flag
  pnpm build
  if ($LASTEXITCODE) { throw "build failed for shell=$flag" }
  pnpm test:e2e e2e/08 -g "08a|02a|08c shell|disconnected socket|500 list response|empty room result" --workers=2 --output="qa/ui/output/08c-shell-retest-$flag"
  Write-Output "shell=$flag playwright=$LASTEXITCODE"
}
$env:VITE_FLOCK_UI_SHELL=$null
$env:FLOCK_UI_STRICT=$null
```

## 同批 READY 复核

按下表顺序串行执行。各包对公开入口、测试和表中兼容文件执行严格类型检查，核对具名导出和调用参数。十一包共 270 项 Vitest 通过。V 的 PASS 只解锁实现依赖，领域开关仍需单独完成 02c 接线和 08c 浏览器验收。T1 已影响旧入口，按可复现失败退回。

| 阶段 | 测试目录后缀 | Vitest | 类型及导出 | 公开入口，相对 src/features | 关键接口 |
|---|---|---|---|---|---|
| R1.V PASS | 03/R1 | 31/31 | 通过 | rooms/stream/view/index.ts | createRoomStore(now?)、useRoomSnapshot(store, roomId)、useRoomItems(store, roomId, messages)、selectRoomItems(roomId, messages, snapshot) |
| A1.V PASS | 07/A1 | 33/33 | 通过 | assets/mutation/view/index.ts | createMutationGuard、MutationDialog({guard, requests, children, onResult, …})、SkipPermissionsWarning |
| R3.V PASS | 03/R3 | 29/29 | 通过 | rooms/record/view/index.ts | WorkRecord({roomId, recordKey, messageId?, streaming, steps?, onHeightChange?}) |
| A2.V PASS | 07/A2 | 52/52 | 通过 | assets/catalog/view/index.ts | AssetList({snapshot, …})、AssetFilterBar、AssetDetail、selectAssetRows、矩阵与预览体，兼容 components/AssetMatrixShared.tsx |
| O1.V PASS | 07/O1 | 10/10 | 通过 | onboarding/index.ts | Onboarding({open, onDismiss(step), onSkip, onComplete, resumeStep?, …}) |
| F4.V PASS | 05/F4 | 26/26 | 通过 | federation/storage/view/index.ts | WorkspaceStorage({online, status, onRefresh})、ProjectionStoragePanel，兼容 components/WorkspaceStorageCard.tsx |
| F1.V PASS | 05/F1 | 5/5 | 通过 | roster/index.ts | RosterPage({peers, onSavePeer, onDeletePeer, onOpenHub?, …})、reducePeerDraft，兼容 components/RosterView.tsx |
| F3.V PASS | 05/F3 | 35/35 | 通过 | federation/cloud/view/index.ts | CloudSetup(旧联邦 props 加 onBusyChange?)，cloudKits.ts 的 cloudTarget 与 cloudTokenRequest |
| S2.V PASS | 06/S2 | 38/38 | 通过 | sessiongraph/sync/view/index.ts | SyncWizard(旧 sync props)、selectProgress(snapshot, view)，兼容 components/SessionGraphWizard.tsx、components/SessionGraphRingParticles.tsx |
| T1.V FAIL | 07/T1 | 5/5 | 通过 | settings/index.ts | SettingsPage(SettingsPageProps)、更新和电源错误参数，components/SettingsView.tsx 的旧入口隔离及浏览器断言失败 |
| L1.V PASS | 07/L1 | 6/6 | 通过 | logs/index.ts | LogsPage(LogsPageProps)、VirtualLogList(VirtualLogListProps)、LogsDataSource、CommandLogQuery，兼容 components/LogsView.tsx |

R1.V 和 R3.V 共同解锁 R2.V。A1.V 和 A2.V 共同解锁 H1.V、M1.V、K1.V。F3.V 和 F4.V 共同解锁 F2.V。S2.V 解锁 S1.V。O1.V 后续交 02c.operations 处理跨重启存储。F4 的前端复读校验不能保证后端在读写之间不发生变化。

每行执行 `pnpm test:ui tests/ui/<目录后缀> --maxWorkers=1 --minWorkers=1 --no-cache`。下列类型命令的 `$files` 为该行 `tests/ui` 和已有 `e2e` 子目录下所有 ts、tsx 文件，另传对应入口及兼容文件。O1、F4 首次检查遇到其他包的 `LogsPage.tsx(483,75)` 和 `(538,80)` 的 `TS2339: Property 'title' does not exist`。两包严格类型复查、全应用和 08 设施类型检查随后均退出 0。

```powershell
pnpm exec tsc --noEmit --strict --target ES2022 --module ESNext --moduleResolution bundler --jsx react-jsx --skipLibCheck --isolatedModules --noUnusedLocals --noUnusedParameters --noFallthroughCasesInSwitch --allowImportingTsExtensions --moduleDetection force --useDefineForClassFields --types "node,vite/client" @entryFiles @files
pnpm exec tsc --noEmit -p qa/ui/tsconfig.json
pnpm exec tsc --noEmit
```

回退构建上另以 `VITE_FLOCK_UI_SHELL=0`、`FLOCK_UI_STRICT=1` 执行 `pnpm test:e2e e2e/07/A2 e2e/07/O1 e2e/05/F4 --workers=2 --output=qa/ui/output/08c-ready-legacy`，A2 通过 1 项，O1 通过 1 项，F4 通过 6 项。开关未启用的 A2 4 项、O1 6 项、F4 1 项共 11 项跳过，均待验。R3 的 2 项房间浏览器测试未运行。

## T1 最终回执后的重建与补验

按前文同一开关顺序再次 `pnpm build`，两次均通过，JS 文件名与上表相同。分别在各自构建上执行下列严格用例，输出目录后缀按顺序取 on、off。新壳 14/18，旧壳 15/18。这个结果包含前述 15 项，未重复累计。

```powershell
pnpm test:e2e e2e/08 e2e/07/T1 e2e/06/S2 -g "08a|02a|08c shell|disconnected socket|500 list response|empty room result|active sync paints|settings renders|reset preferences" --workers=2 --output="qa/ui/output/08c-ready-$suffix"
```

- 两个入口再次复现 180→0 和设置页两个 main。新壳另复现队列提示框拦截 Retry。T1 最终源码的 `SettingsView.tsx:7` 直接渲染新页，`SettingsPage.tsx:184` 仍有内层 main。交 T1 恢复可回退入口和单一地标，保留确认保护。
- T1 取消重置回焦通过。模拟更新的 `e2e/07/T1/settings.spec.ts:24` 在新壳报 `getByText('0.3.8') resolved to 3 elements`，旧壳为 4 个。由 T1 在其测试中限定最新版本字段，继续验证资产、按钮和未调用安装。未执行真实更新。
- S2 旧向导的绘制、隐藏、减动、结束停止及慢请求峰值 1 在两壳均通过。新向导、F3 云注册、F1 交互、L1 新页的 600 条日志和 T1 错误传入均待领域接线再验。F1 五项为模型测试，08 另以公开入口做合成长名服务端渲染。静态检查中 `RosterPage.tsx:501,524` 直接切换标签或成员，未见未保存草稿的保存、放弃、留在当前三选项。交 F1 在 connections 验收前核对，不计入已通过的浏览器行为。
- 最新 `pnpm test:ui tests/ui/08 --maxWorkers=1 --minWorkers=1 --no-cache` 为 11/11，含新增 F1 公开导出渲染和 T1 中英参数检查。最后 `pnpm exec tsc --noEmit -p qa/ui/tsconfig.json`、`pnpm exec tsc --noEmit` 和 `git diff --check` 均退出 0。
