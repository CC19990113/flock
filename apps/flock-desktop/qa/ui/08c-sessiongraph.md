# 08c.sessiongraph 集成验收

**PASS。** 2026-12-26 在本地 `refactor/desktop-ui` 工作树完成 sessiongraph 集成门禁。基线为 `f043b93de3a382757fc0a73b5887d24496345951` 加当前共享未提交内容。本轮只写入本报告和 `qa/ui/output/08c-sg-*` 证据目录，未修改生产模块、默认开关或作者测试。

## 结论

02c.sessiongraph 的新旧入口互斥、默认回退、显式启用、顶栏共享进度、向导行为、S1/S2 领域回归和 shell、rooms、connections 回归均通过。sessiongraph 仍保持默认关闭，未执行默认值切换。

主控可以将 08c.sessiongraph 判定为 **PASS**，随后派 02c 开启 sessiongraph 默认值，再进入 operations。

## 六组构建和入口结果

六组均执行完整 `pnpm build --outDir .../dist`，每组均退出 0，Vite 均转换 1888 个模块。主包仍有超过 500 kB 的既有警告。

| 产物 | 构建开关 | 实际入口 | 主包 | 主包 SHA-256 | Chrome 结果 |
|---|---|---|---|---|---|
| `08c-sg-default` | 全部 `VITE_FLOCK_UI_*` 未设置 | 新壳、RoomsPage、新 connections、旧 SessionGraph、旧向导 | `index-B-Hfi_es.js` | `55F6968B218A145CB0C84D982D69E378C3382A6F143A022A4CD2DE6301152FE1` | 30 通过，3 预期跳过 |
| `08c-sg-enabled` | `SESSIONGRAPH=1` | 新壳、RoomsPage、新 connections、新 SessionGraphPage、新 SyncWizard | `index-CAZ8q06I.js` | `7F1EFAF0D8B77433B7F6AC77126C5C51582EB5EBB177EC89E3662CF90AA44233` | 33 通过 |
| `08c-sg-zero` | `SESSIONGRAPH=0` | 新壳、RoomsPage、新 connections、旧 SessionGraph、旧向导 | `index-B-Hfi_es.js` | 与默认一致 | 30 通过，3 预期跳过 |
| `08c-sg-invalid` | `SESSIONGRAPH=invalid` | 新壳、RoomsPage、新 connections、旧 SessionGraph、旧向导 | `index-B-Hfi_es.js` | 与默认一致 | 30 通过，3 预期跳过 |
| `08c-sg-shell-zero` | `SHELL=0, SESSIONGRAPH=1` | 旧壳、旧 Rooms、旧 connections、旧 SessionGraph、旧向导 | `index-_pqh9toV.js` | `EEBCD359D96C4DBD4E3351CB764904FDC567D55DBC9C64BF83B6C7AB3E6951D4` | 24 通过，3 预期跳过 |
| `08c-sg-shell-invalid` | `SHELL=invalid, SESSIONGRAPH=1` | 旧壳、旧 Rooms、旧 connections、旧 SessionGraph、旧向导 | `index-_pqh9toV.js` | 与 `SHELL=0` 一致 | 24 通过，3 预期跳过 |

默认、`SESSIONGRAPH=0` 和 `SESSIONGRAPH=invalid` 的 SessionGraph 基线截图 SHA-256 都是 `5AF66FE651DF7F5C2528C4544472A45E5CCD62A6E34573E67CB701B63E8B906E`。两个 shell 回退组的截图 SHA-256 都是 `45AAD71104EC91CD6DED223C0D49534295EAEC3A29D216F9F119B7296656E9CE`。

`goals` 和 `operations` 均未设置且保持关闭。`tests/ui/02/sessiongraph.test.tsx` 的七组路由断言覆盖缺省、启用、关闭、非法值和 shell 回退组合。`src/app/features.ts` 仍让 `sessiongraph`、`goals` 和 `operations` 只接受显式 `1`。

## 领域和集成验证

### Vitest、类型和差异

执行

```text
pnpm test:ui tests/ui/02 tests/ui/06/S1 tests/ui/06/S2 tests/ui/08 --maxWorkers=1 --minWorkers=1 --no-cache --reporter=verbose
```

结果为 13 个测试文件、136/136 通过，退出码 0。覆盖 02 路由与单入口、运行时、连接和房间回归，S1 查询模型与视图，S2 进度模型与向导，08 回放和契约。

六次完整构建都包含应用严格 TypeScript 检查并通过。另执行

```text
pnpm exec tsc --noEmit -p qa/ui/tsconfig.json
git diff --check -- .
```

QA 类型检查退出 0，差异检查通过。仅有共享工作树原存的 `SettingsView.tsx` CRLF 转换提示。

### S1 查询浏览器

仅在 `08c-sg-enabled` 运行新入口用例 `e2e/06/S1/query.spec.ts`，2/2 通过。真实 Chrome 覆盖同 ID 跨节点结果、降级和部分节点错误、向量信号缺失、键盘展开、查询中关闭、迟到节点响应丢弃、节点绑定预览、返回时恢复选择、避免重复原始事件读取、窄窗回源和焦点恢复。

查询模型和视图的 Vitest 覆盖分页去重、同序号跨节点隔离、空文本时间线、非推进游标、刷新失败保留旧结果、工作区和来源切换失效、预览事件关闭失效、身份不匹配拒绝以及模糊旧锚点要求重新查询。

### S2 向导浏览器

在 `08c-sg-enabled` 运行 `e2e/06/S2/sync.spec.ts`，2/2 通过。覆盖新向导进度一致、重复启动互锁、失败保留来源草稿、终态错误、未知总量不定进度、单 WS、轮询峰值 1、隐藏和减动停止持续绘制、完成后停止持续绘制。

在默认、`SESSIONGRAPH=0`、`SESSIONGRAPH=invalid`、两个 shell 回退组中，旧向导的活动同步用例均通过。每组的 3 条跳过分别是两个 S1 新页用例和一个新 SyncWizard 用例，因为对应产物按设计走旧入口。没有失败或重试。

### 顶栏共享进度

临时 08 范围浏览器断言分别加载 `08c-sg-enabled` 和 `08c-sg-zero`。两组都确认顶栏 `.sync-pill` 显示 `50%`，对话框使用相同 50% 快照。新向导检查 `role=progressbar` 和 `data-sync-wizard=syncing`。旧向导检查 `role=img`、`50%` 文本和 `.sg-orbit-stage`。两组各 1/1 通过，临时用例已删除。

### 壳层和既有域回归

统一 Chrome 命令在六组分别运行 `e2e/02`、`e2e/08`、`e2e/06/S1` 和 `e2e/06/S2`，单 worker、零重试、严格模式。每组都通过连接通知单次消费、rooms 每 ID 交付锁、十页基线、单 WS、断线、500、空响应、shell 焦点和滚动回退、连接权限互锁、连接草稿保护及 rooms 跨房回放。

07c 的两条已知日志缺陷复现使用 `--grep-invert '07c '` 排除，原因和原始证据沿用 `08d-queue-retest.md`。本轮没有把它们计为 sessiongraph 结果，也没有启用重试。

## 证据路径和实际命令

构建、环境、主包哈希、Chrome JSON、运行日志、截图和轨迹均在

```text
C:\Users\cc\Desktop\flock\.tmp\ui-refactor\apps\flock-desktop\qa\ui\output\08c-sg-default
C:\Users\cc\Desktop\flock\.tmp\ui-refactor\apps\flock-desktop\qa\ui\output\08c-sg-enabled
C:\Users\cc\Desktop\flock\.tmp\ui-refactor\apps\flock-desktop\qa\ui\output\08c-sg-zero
C:\Users\cc\Desktop\flock\.tmp\ui-refactor\apps\flock-desktop\qa\ui\output\08c-sg-invalid
C:\Users\cc\Desktop\flock\.tmp\ui-refactor\apps\flock-desktop\qa\ui\output\08c-sg-shell-zero
C:\Users\cc\Desktop\flock\.tmp\ui-refactor\apps\flock-desktop\qa\ui\output\08c-sg-shell-invalid
```

六组浏览器命令的共同主体为

```text
pnpm test:e2e e2e/02 e2e/08 e2e/06/S1 e2e/06/S2 --grep-invert "07c " --workers=1 --reporter=list,json --output=<独立证据目录>/e2e
```

## 异常和修正记录

第一次浏览器命令在测试收集前被 `FLOCK_UI_TEST_BUILD` 的单层目录校验拒绝，原始错误为

```text
Error: FLOCK_UI_TEST_BUILD must name a single folder under qa/ui/output
```

当次没有开始测试。随后改为六个单层证据目录并完成全部验证。

临时顶栏断言第一次把旧向导误要求为 `role=progressbar`，第二次又把旧向导的两个 `50%` 视觉文本误要求为唯一一项。两次都属于临时断言过窄，未计为产品失败。改用旧向导实际的 SVG `role=img`、可见百分比和轨道后，启用组与旧向导组均 1/1 通过。

本轮没有修改 `src/app/routes.tsx`、`src/app/OverlayHost.tsx`、`src/app/TitleBar.tsx`、`src/app/controller.ts`、`src/app/features.ts` 或其他生产文件，也没有切换 sessiongraph 默认值。
