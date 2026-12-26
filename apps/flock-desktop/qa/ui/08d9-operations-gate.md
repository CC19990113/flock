# 08d9 · operations 接线前门禁复验

**PASS。H1.V、M1.V、K1.V 均通过，A1.V、A2.V、L1.V、T1.V、O1.V 的既有通过状态在当前共享树复验后仍有效。主控可派 `02c.operations`。** 本轮没有接线、切换默认开关或启动未接线的 operations 新页浏览器验收。

2026-12-26，本地 `refactor/desktop-ui`，基线 `f043b93de3a382757fc0a73b5887d24496345951` 加共享未提交内容。复验范围仅在 `qa/ui` 测试设施和既有测试范围内完成，没有改生产源、路由、默认开关、作者测试或导出实现。operations 仍由 `VITE_FLOCK_UI_OPERATIONS=1` 控制，当前 `src/app/routes.tsx` 仍使用 H1、M1、K1 的旧入口，属于预期的接线前状态。

## 八个前置回执

| 回执 | 当前状态 | 当前定向 Vitest | 复核结论 |
|---|---|---:|---|
| A1.V | PASS | 33/33 | 共享 `createMutationGuard` 仍保持冻结请求、改参失效、批量部分失败、取消零写、重复确认互锁和免审批显式确认 |
| A2.V | PASS | 52/52 | 共享 `selectAssetRows` 与 `AssetList` 仍保持三页相同的筛选、状态分类、稳定行键和外部来源语义 |
| H1.V | PASS | 16/16 | `HarnessesPage` 公开入口可用，单项、批量应用、回滚、免审批确认和异常快照保护均通过 |
| M1.V | PASS | 23/23 | `McpPage` 公开入口可用，专用编辑器、接管 guard、来源与目标改动失效及共享目录筛选均通过 |
| K1.V | PASS | 21/21 | `SkillsPage` 公开入口可用，编辑、导入、回滚、删除确认、接管 guard 和共享目录筛选均通过 |
| L1.V | PASS | 6/6 | 日志 600 条窗口、推送替换、清空代次、组合筛选、稳定选择和公开页面入口均通过 |
| T1.V | PASS | 6/6 | 设置更新模拟、错误原文、电源错误、重置确认和真实令牌预览均通过 |
| O1.V | PASS | 10/10 | dismiss、skip、complete 分态、重挂载续接、作用域重置和五个导航快捷入口均通过 |

## H1.V、M1.V、K1.V 复核细节

- H1 使用 `src/features/harnesses/index.ts` 的 `HarnessesPage`，操作实现通过 `src/features/assets/mutation/view` 的 `createMutationGuard` 统一处理预览和确认。`tests/ui/07/H1` 16 项全部通过，未发现导出、类型或测试回退。
- M1 使用 `src/features/mcp/index.ts` 的 `McpPage`，目录来自共享 `AssetList`，接管操作使用 `createMcpGuard`，筛选读取共享 `selectAssetRows`。`tests/ui/07/M1` 23 项全部通过，未发现来源、目标、编辑器或筛选语义回退。
- K1 使用 `src/features/skills/index.ts` 的 `SkillsPage`，目录来自共享 `AssetList`，编辑、导入、删除、回滚和接管请求均由当前 guard 保护。`tests/ui/07/K1` 21 项全部通过，未发现回滚范围、空快照或共享筛选回退。

## 类型、导出和共享门禁

- `pnpm exec tsc --noEmit -p qa/ui/tsconfig.json` 退出 0。
- 临时 `qa/ui/.strict-operations-tsconfig.json` 覆盖 `src/features/assets`、H1、M1、K1、L1、T1、O1 源码，07 下全部测试和 E2E 源文件。`pnpm exec tsc --noEmit -p qa/ui/.strict-operations-tsconfig.json` 退出 0，命令结束后临时配置已删除。
- `tests/ui/08/contract-gates.test.tsx` 4/4 通过，双语字典、公开入口、主题变量和通用读屏控件门禁均通过。
- `git diff --check -- .` 退出 0。Git 仅报告已有 `SettingsView.tsx` 的 CRLF 转 LF 提示，没有新增空白错误。

## 未执行项和边界

- 本轮没有运行 `e2e/07/H1`、`e2e/07/M1`、`e2e/07/K1` 的新入口浏览器场景。它们要求 `VITE_FLOCK_UI_OPERATIONS=1` 的 02c 接线，当前开关仍关闭。未把未接线视为失败，也没有把跳过计入通过。
- 本轮没有改 `src/app/features.ts`、`src/app/routes.tsx` 或任何默认值。`02c.operations` 接回后应由 08 再验旧入口、operations 新入口、统一 guard、统一目录筛选、回退开关和页面浏览器行为。
- 首次把 PowerShell 文件数组直接传给原生 `tsc` 时，参数被合并为一个路径并产生 `TS6053`。这属于命令组装错误，随后用临时 tsconfig 重跑成功，当前没有代码类型失败。

## 实跑命令

```powershell
pnpm test:ui tests/ui/07/H1 --maxWorkers=1 --minWorkers=1 --no-cache --reporter=verbose
pnpm test:ui tests/ui/07/M1 --maxWorkers=1 --minWorkers=1 --no-cache --reporter=verbose
pnpm test:ui tests/ui/07/K1 --maxWorkers=1 --minWorkers=1 --no-cache --reporter=verbose
pnpm test:ui tests/ui/07/A1 --maxWorkers=1 --minWorkers=1 --no-cache --reporter=verbose
pnpm test:ui tests/ui/07/A2 --maxWorkers=1 --minWorkers=1 --no-cache --reporter=verbose
pnpm test:ui tests/ui/07/L1 --maxWorkers=1 --minWorkers=1 --no-cache --reporter=verbose
pnpm test:ui tests/ui/07/T1 --maxWorkers=1 --minWorkers=1 --no-cache --reporter=verbose
pnpm test:ui tests/ui/07/O1 --maxWorkers=1 --minWorkers=1 --no-cache --reporter=verbose
pnpm test:ui tests/ui/08/contract-gates.test.tsx --maxWorkers=1 --minWorkers=1 --no-cache --reporter=verbose
```
