# 08d6 S1.V sessiongraph 门禁复验

**PASS。** 2026-12-26 在本地 `refactor/desktop-ui` 工作树复验 S1.V。基线为 `f043b93de3a382757fc0a73b5887d24496345951` 加当前共享未提交内容。本轮只写入本报告和忽略的构建证据目录，未修改生产模块、默认开关或作者测试。

## 判定

S1.V 满足 v2 对视图阶段的定向测试、严格类型和公开导出要求，可以作为 sessiongraph 接线前置回执。S2.V 同步复验为 PASS，主控可在两项回执齐备后派发 `02c.sessiongraph`。

浏览器新页验收仍待 02c 接线后执行。当前 `src/app/routes.tsx` 的 `sessiongraph` 路由仍选择 `LegacySessiongraph`，`src/app/features.ts` 的 `sessiongraph` 缺省仍为关闭。本轮没有把未接线路由的浏览器用例计为失败，也没有接线或打开默认值。

## 实现与公开契约

- `src/features/sessiongraph/query/view/SessionGraphPage.tsx` 导出 `SessionGraphPage`。
- `src/features/sessiongraph/query/view/IndexPanel.tsx` 定义 `SessionGraphPageProps`，形状为 `LegacyPageProps["sessiongraph"]` 加可选 `progress?: SessionGraphProgressPayload | null`。
- `src/features/sessiongraph/query/view/index.ts` 重导 `SessionGraphPage`、`SessionGraphPageProps`、`IndexPanel`、`useIndexInfo`。
- `src/features/sessiongraph/sync/view/index.ts` 重导 `SyncWizard`、`selectProgress` 和 `SyncProgress`。
- `src/features/sessiongraph/index.ts` 统一重导 `SessionGraphPage`、`SyncWizard`、`selectProgress` 及相关类型。
- S1 视图契约断言新旧页面保持独立，S1 页面使用 S2 的同一 `selectProgress` 和 `SyncWizard`。
- 当前顶栏仍未接入 `selectProgress`，这是 02c 的接线范围，不构成 S1.V 的视图阶段缺项。

## 实际验证

### S1 定向 Vitest

在 `apps/flock-desktop` 执行

```text
pnpm test:ui tests/ui/06/S1 --maxWorkers=1 --minWorkers=1 --no-cache --reporter=verbose
```

结果为 2 个测试文件、37/37 通过，退出码 0。覆盖查询快照、同 ID 跨节点、分页去重、迟到响应失效、降级与远端部分失败、预览关闭和切换失效、公开入口重导、布局边界、进度一致、键盘信号、锚点预览和失败刷新保留。

### S2 定向复验

执行

```text
pnpm test:ui tests/ui/06/S2 --maxWorkers=1 --minWorkers=1 --no-cache --reporter=verbose
```

结果为 2 个测试文件、38/38 通过，退出码 0。S2 继续满足正式 PASS，覆盖 `selectProgress` 阶段和进度语义、未知总量不定进度、终态停止、前后台、减动、失败与持续绘制清理。

### 严格类型与导出

S1 相关的 27 个源文件、测试文件、E2E 类型文件和兼容入口执行严格 TypeScript 检查，退出码 0。检查包含 `src/features/sessiongraph/**`、三个旧 SessionGraph 组件、`src/contracts/legacy.ts`、`tests/ui/06/S1/**` 和 `e2e/06/S1/**`，使用 ES2024 库、严格模式、未使用符号检查和隔离模块检查。

以下检查均退出码 0

```text
pnpm exec tsc --noEmit -p qa/ui/tsconfig.json
pnpm exec tsc --noEmit
git diff --check -- .
```

`git diff --check` 只保留既有 `SettingsView.tsx` 的 CRLF 转换提示，没有空白错误。S1 `view.test.tsx` 直接断言 `SessionGraphPage` 与 `SessionGraphView` 为不同入口，并断言 `SessionGraphPage`、`SyncWizard`、`selectProgress` 的重导关系。

### 当前应用构建

清除全部 `VITE_FLOCK_UI_*` 环境变量后执行

```text
pnpm build --outDir qa/ui/output/08d6-sessiongraph-s1-candidate/dist
```

构建退出码 0，Vite 转换 1887 个模块，耗时 4.46 秒。保留既有主包超过 500 kB 的提示。证据目录为 `qa/ui/output/08d6-sessiongraph-s1-candidate/`。

## 未验项与下一步

1. 由 02c 接入 `SessionGraphPage`，接入 `SyncWizard` 和共享 `selectProgress`，再保持 sessiongraph 默认值关闭完成一次新旧入口和回退验收。
2. 接线后由 08 运行 `e2e/06/S1/query.spec.ts` 和 `e2e/06/S2/sync.spec.ts`，确认节点选择、迟到响应、预览回焦、向导进度和绘制停止。
3. 接线验收通过后，才由 02c 按顺序开启 sessiongraph 默认值。

## 约束与边界

本轮没有修改 `src/app/routes.tsx`、`src/app/features.ts`、任何生产模块、默认开关或作者测试，没有提交、同步、推送或发布。浏览器新页没有在未接线路由上运行。Chrome 合成后端结果仍需在 02c 接线后补齐，不能由本报告替代真实 Tauri WebView 验收。
