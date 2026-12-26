# 08d4 connections 修复后复验

**PASS。** 2026-12-26 在 `refactor/desktop-ui` 上复验 F2 修复。基线为 `f043b93` 加当前共享未提交内容。仅写入本文件和忽略的 `qa/ui/output/08d4-connections-retest-*` 证据目录，未修改应用、默认开关或作者测试。

## 结论

F2 的 `Network.tsx` 修复通过两个受影响的新连接页构建。缺省 shell 加 `CONNECTIONS=1` 与显式 `SHELL=1` 加 `CONNECTIONS=1` 的官方 F2 E2E 均为 7/7，08 extended 连接场景均为 8/8。两组均使用 900×620、英文、隔离的合成 HTTP、WS 和原生 IPC。

| 独立配置 | 构建产物 | 官方 F2 | 08 extended | Playwright 状态 |
| --- | --- | ---: | ---: | --- |
| shell 缺省，`CONNECTIONS=1` | `output/08d4-connections-retest-default-shell-on`，`index-B21JOJ-G.js` | 7/7 | 8/8 | skipped 0，unexpected 0，flaky 0，最大重试 0 |
| `SHELL=1`，`CONNECTIONS=1` | `output/08d4-connections-retest-explicit-shell-on`，`index-B21JOJ-G.js` | 7/7 | 8/8 | skipped 0，unexpected 0，flaky 0，最大重试 0 |

两个 dist 目录的 8 个文件 SHA-256 全部一致。主包 SHA-256 为 `419A3909C660B28E45D22A98A231FFA5D4DA4B60A05A6A988C50215C697BC75F`。两次 Vite 构建均转换 1887 个模块并退出 0，只有既有主包超过 500 kB 的提示。

## 关键交互证据

`extended.json` 的 `guard-focus` 附件在两组中相同。测试断言对话框关闭后 count 为 0，并检查背景可访问、Draft 保留和下一次切换可重新选择。

| 操作 | 焦点足迹 | 写入 |
| --- | --- | --- |
| 鼠标 Stay here | `Computers → Close → Close → Stay here → Advanced` | 0 |
| Discard changes | `Computers → Close → Close → Discard changes → Computers` | 0 |
| Save and continue | `Computers → Close → Close → Save and continue → Computers` | `{"display_name":"Draft"}` 一次 |
| Home → Escape | `Advanced → Computers → Close → Advanced` | 0 |

官方 F2 的直接保存取消用例另外确认对话框 count 为 0、焦点回保存按钮、Draft 仍在输入框、取消零写，随后重新切换并保存只写入预期 Draft 一次。F2 还覆盖双向各 8 条配对、长名、中英文、过期、错误、Hub 与凭据弹窗回焦、坏读保留、批准前复核和单次提交。

## 实际命令

以下命令均在 `apps/flock-desktop` 执行。每组构建与浏览器进程使用同一开关，Playwright 使用单 worker 和 `retries=0`。

```powershell
pnpm exec tsc --noEmit -p qa/ui/tsconfig.json
pnpm test:ui tests/ui/05/F2 --maxWorkers=1 --minWorkers=1 --no-cache --reporter=verbose

$env:VITE_FLOCK_UI_CONNECTIONS='1'
pnpm build --outDir qa/ui/output/08d4-connections-retest-default-shell-on/dist
$env:FLOCK_UI_TEST_BUILD='08d4-connections-retest-default-shell-on'
$env:FLOCK_UI_STRICT='1'
pnpm test:e2e e2e/05/F2/federation.spec.ts --workers=1 '--reporter=list,json' --output qa/ui/output/08d4-connections-retest-default-shell-on/f2
pnpm test:e2e e2e/08/connections.spec.ts --workers=1 '--reporter=list,json' --output qa/ui/output/08d4-connections-retest-default-shell-on/extended

$env:VITE_FLOCK_UI_SHELL='1'
pnpm build --outDir qa/ui/output/08d4-connections-retest-explicit-shell-on/dist
$env:FLOCK_UI_TEST_BUILD='08d4-connections-retest-explicit-shell-on'
pnpm test:e2e e2e/05/F2/federation.spec.ts --workers=1 '--reporter=list,json' --output qa/ui/output/08d4-connections-retest-explicit-shell-on/f2
pnpm test:e2e e2e/08/connections.spec.ts --workers=1 '--reporter=list,json' --output qa/ui/output/08d4-connections-retest-explicit-shell-on/extended
```

另行执行的 F2 源码、测试和 E2E 严格 TypeScript 检查退出 0，QA TypeScript 检查退出 0，`git diff --check -- .` 通过。

## 默认与回退范围

当前 `src/app/features.ts` 仍是 shell、rooms 缺省开启，connections、goals、sessiongraph 和 operations 缺省关闭。`src/app/routes.tsx` 仍只在 `features.shell && features.connections` 成立时选择 Connections 页面。此次复验没有修改这些文件。

沿用上一轮不受影响证据 `08c-connections.md`。connections 缺省、显式关闭和非法值组分别为 32/32 严格与 2/2 extended。shell 关闭和非法值组仍走旧壳与旧页，分别为 26/26 严格与 2/2 extended。`08d2-shell-default.md` 记录 shell 缺省、显式开启、显式关闭和非法值的壳层回归均为 15/15。当前两组新构建的 dist 文件完全一致，进一步确认缺省 shell 与显式 shell 的修复行为相同。

## 复验限制与异常记录

第一次调用 Playwright 时使用了 PowerShell 的 `--output=(路径)` 形式，参数被拆成空值，Playwright 在默认共享输出目录清理时报 `EPERM`。当次没有开始任何测试，未计入结果。随后改用独立的 `--output` 和路径参数完成了上述全部复验。没有跳过测试，也没有对失败测试启用重试。

本结论覆盖隔离的 Chrome 浏览器与合成后端。未声称真实 Tauri WebView、真实联邦 Hub 或真实写入环境已验证。connections 默认值仍保持关闭，只有本复验通过后才具备由 02c 开启默认值的条件。
