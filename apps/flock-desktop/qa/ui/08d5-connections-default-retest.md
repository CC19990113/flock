# 08d5 默认 connections 复验

**PASS。** 2026-12-26 在最终当前树 `refactor/desktop-ui` 上完成默认 connections 门复验。基线为 `f043b93` 加当前共享未提交内容。未修改生产代码、默认开关或作者实现，只新增本报告和忽略的独立证据目录。

## 默认空环境构建

构建前通过 PowerShell `Remove-Item Env:VITE_FLOCK_UI_*` 清除全部六个变量，并检查进程环境中不存在任何 `VITE_FLOCK_UI_*`。完整 `pnpm build --outDir ...` 退出 0，Vite 转换 1887 个模块。

| 配置 | 实际主包 | 主包 SHA-256 | 实际入口 |
| --- | --- | --- | --- |
| 全部 VITE 变量未设置 | `index-B21JOJ-G.js` | `419A3909C660B28E45D22A98A231FFA5D4DA4B60A05A6A988C50215C697BC75F` | 新壳、RoomsPage、RosterPage、FederationPage |
| `CONNECTIONS=0` | `index-GiYIgPaj.js` | `249698F33BFECF67B443C436D272FBF4B1566DF27D15D3869228DBADA949B97C` | 新壳、RoomsPage、旧连接页 |
| `CONNECTIONS=invalid` | `index-GiYIgPaj.js` | 同上 | 新壳、RoomsPage、旧连接页 |
| `SHELL=0` | `index-CgbxeN9_.js` | `0595A0AD1D6AB216D744CCE52A97312EC8B6417C2CE62081EE42CFF3DC6B64A9` | 旧壳、旧 Rooms、旧连接页 |
| `SHELL=invalid` | `index-CgbxeN9_.js` | 同上 | 旧壳、旧 Rooms、旧连接页 |

默认构建的全量 Vitest 为 46 个文件、497 个测试，全部通过。QA TypeScript、应用构建 TypeScript、F2/08 源码和测试严格 TypeScript 均退出 0。默认运行时测试确认 goals、sessiongraph、operations 关闭，connections 缺省为 true。

## Chrome 默认入口和连接门

默认空环境产物使用 Chrome 900×620、英文、隔离合成 HTTP、WS 和 IPC。测试进程只设置 `VITE_FLOCK_UI_CONNECTIONS=1` 用于收集仍以字面量开关控制的 F2 与 08 连接用例，构建产物保持来自完全空的环境。

| 套件 | 结果 | 证据 |
| --- | ---: | --- |
| 默认入口矩阵，含 02、08，排除上一轮已知 07c 用例 | 29/29 | `default-e2e-corrected.json` |
| 官方 F2 | 7/7 | `f2-default.json` |
| 08 extended connections | 8/8 | `extended-default.json` |

三份结果均为 `skipped=0`、`unexpected=0`、`flaky=0`，Playwright 配置 `retries=0`。默认入口 JSON 的 shell 注释为 `workspace (aside data-rail=true)`，Rooms 回归注释为 `RoomsPage`。02 connections 用例确认 RosterPage 和 FederationPage 各只挂载一个新入口，配对通知只消费一次。

08 extended 的四条关键足迹和写入如下，两组 guard-focus 附件完全一致。

| 场景 | 焦点足迹 | 写入 |
| --- | --- | --- |
| Stay here | `Computers → Close → Close → Stay here → Advanced` | 0 |
| Discard changes | `Computers → Close → Close → Discard changes → Computers` | 0 |
| Save and continue | `Computers → Close → Close → Save and continue → Computers` | `{"display_name":"Draft"}` 一次 |
| Home → Escape | `Advanced → Computers → Close → Advanced` | 0 |

F2 还通过直接保存取消、对话框 count0、回焦保存按钮、Draft 保留和下一次切换只写一次预期 Draft 的官方断言。

## 回退 Chrome 复验

`CONNECTIONS=0`、`CONNECTIONS=invalid`、`SHELL=0` 和 `SHELL=invalid` 各自使用独立构建和独立浏览器输出。每组 `e2e/02`、08 基线、shell 和 connections 共 **16/16**，无跳过、失败、flaky 或重试。

- 两个 connections 回退组真实显示旧连接页，shell 仍为新壳，Rooms 回归通过。
- 两个 shell 回退组真实显示旧壳、旧 Rooms 和旧连接页，shell 注释为 `legacy (no aside data-rail)`。
- `CONNECTIONS=0` 与 `invalid` 产物哈希一致，`SHELL=0` 与 `invalid` 产物哈希一致。

## 实际命令

```powershell
pnpm build --outDir qa/ui/output/08d5-connections-default-retest-default-empty/dist
pnpm test:ui --maxWorkers=1 --minWorkers=1 --no-cache --reporter=verbose
pnpm exec tsc --noEmit -p qa/ui/tsconfig.json
pnpm test:e2e e2e/02 e2e/08 --grep-invert '07c ' --workers=1 '--reporter=list,json' --output qa/ui/output/08d5-connections-default-retest-default-empty/default-e2e-corrected
pnpm test:e2e e2e/05/F2/federation.spec.ts --workers=1 '--reporter=list,json' --output qa/ui/output/08d5-connections-default-retest-default-empty/f2-default
pnpm test:e2e e2e/08/connections.spec.ts --workers=1 '--reporter=list,json' --output qa/ui/output/08d5-connections-default-retest-default-empty/extended-default
pnpm test:e2e e2e/02 e2e/08/baseline.spec.ts e2e/08/shell.spec.ts e2e/08/connections.spec.ts --workers=1 '--reporter=list,json' --output <each fallback output>/fallback-e2e
```

五个完整构建的日志、环境文件、主包摘要和浏览器 JSON 均在 `qa/ui/output/08d5-connections-default-retest-*`。

## 保留的失败证据和边界

曾用真正空测试进程直接运行 `e2e/02 e2e/08`。该次为 21/25，两个连接用例因 08 测试文件仍用字面量 `VITE_FLOCK_UI_CONNECTIONS === "1"` 选择旧页定位器而失败，两个 07c 用例复现上一轮已知日志缺陷。该诊断结果保留在 `default-e2e.json` 和 `default-e2e.log`，没有计入最终连接门。修正为仅给测试进程注入收集变量后，默认产物的连接门和 29 项默认验收矩阵全部通过。

`git diff --check -- .` 通过，仍有既存 `SettingsView.tsx` 的 CRLF 转换提示。结论覆盖隔离 Chrome 与合成后端，不代表真实 Tauri WebView 或真实 Hub。connections 默认已具备进入下一域 sessiongraph 的验收条件。
