# 08d 二任复验 · 02c.shell 默认启用

**PASS**。2026-12-26 在本地 `refactor/desktop-ui` 的 `f043b93de3a382757fc0a73b5887d24496345951` 加共享未提交内容上复验。未设置开关时渲染新壳，显式 `0` 可恢复旧壳。五个领域均关闭。此回执只覆盖壳层，后续由主控按 v2 分配单域接线。

## 构建和实测

Windows、PowerShell 7.6.9、Node 26.14.0、pnpm 10.30.3、Vite 6.4.6、Playwright 1.66.1、Chrome 159.0.8154.113。起始视口 900×620，HTTP、WS 和原生 IPC 均为隔离的合成数据。

| VITE_FLOCK_UI_SHELL | 完整构建主包 | Chrome 观测 | 严格套件 | 本机目录，相对 qa/ui/output |
|---|---|---|---|---|
| 未设置 | `index-C8bIwOkp.js` | 新壳，aside data-rail=true | 15/15 | `08d2-shell-default` |
| `0` | `index-COktc6N7.js` | 旧壳，aside 无 data-rail，存在唯一 .app-shell | 15/15 | `08d2-shell-rollback` |
| `1` | `index-C8bIwOkp.js` | 新壳，aside data-rail=true | 15/15 | `08d2-shell-enabled` |
| `invalid` | `index-COktc6N7.js` | 旧壳，aside 无 data-rail，存在唯一 .app-shell | 15/15 | `08d2-shell-invalid` |

- 每组分别检查进程环境和 Vite 的 `loadEnv("production", process.cwd(), "VITE_FLOCK_UI_")`。默认组两者均为 `{}`。核对四份产物的六个布尔值，rooms、goals、connections、sessiongraph、operations 全为 false。默认主包 SHA-256 与显式 `1` 相同，`0` 与 `invalid` 相同。四次 `tsc --noEmit && vite build` 和四次严格套件均退出 0。60 次执行均预期成功且实测成功，每项只跑一次，无跳过。
- 两处历史复现均在四组通过。接入页滚轮下移 180px，记录实际非零位置，切房间再返回时精确恢复。房间数据损坏后保留旧消息和过期提示，Esc 关闭队列后正常点击 Retry，提示消失且消息保留。未强制点击。
- 其余覆盖包括十入口和徽标、中文十页单一 main、侧栏尺寸与快捷键、对话框焦点保护、通知跳转、单 WS、离页增量单次归并、断线、500、空结果、Web 解锁和模拟更新检查。未做五域新入口验收、全矩阵、原生或真实升级。

## 核对与测试设施改动

`src/app/features.ts:3` 保留冻结对象及 `Feature` 类型，`src/App.tsx` 以 `features.shell` 选择外壳，`src/app/routes.tsx` 十项均走 Legacy 适配器。`tests/ui/02/runtime.test.ts` 的四组用例逐项断言六个值。两份作者文件在此共享树均未被 Git 跟踪，无法仅用 Git 独立还原作者这一步的两文件差异。核验了当前正文、产物和浏览器行为，八份关键输入的复验前后哈希均一致。

08 只改测试与 QA。原 `e2e/08/shell.spec.ts` 在变量缺省时跳过新旧壳判断，现要求新壳并在报告记录实际 aside 标记。`e2e/shared/desktop.ts` 支持仅供 Playwright 选择构建目录的 `FLOCK_UI_TEST_BUILD`，不设置时仍读桌面目录的 dist。`qa/ui/README.md` 补充隔离运行说明。本报告为 `qa/ui/08d2-shell-default.md`。

## 命令与证据

在 `apps/flock-desktop` 串行运行。QA 类型检查退出 0。Vitest 六文件 41/41，其中 02 为 30、08 为 11。以下合并列出实跑命令，复跑时请使用新的目录前缀。每轮实跑均另存环境、构建及测试日志。

```powershell
foreach ($key in (Get-ChildItem Env: | Where-Object Name -like 'VITE_FLOCK_UI_*').Name) {
  [Environment]::SetEnvironmentVariable($key, $null, 'Process')
}
pnpm exec tsc --noEmit -p qa/ui/tsconfig.json
pnpm test:ui tests/ui/02 tests/ui/08 --maxWorkers=1 --minWorkers=1 --no-cache --reporter=verbose
foreach ($case in 'default','rollback','enabled','invalid') {
  $name="08d2-shell-$case"
  $root="qa/ui/output/$name"
  if (Test-Path -LiteralPath $root) { throw "Choose a new output folder for $case" }
  $env:FLOCK_UI_TEST_BUILD=$null
  $env:FLOCK_UI_STRICT=$null
  $env:VITE_FLOCK_UI_SHELL=@{rollback='0'; enabled='1'; invalid='invalid'}[$case]
  pnpm build --outDir "$root/dist"
  if ($LASTEXITCODE) { throw "build failed for $case" }
  $env:FLOCK_UI_STRICT='1'
  $env:FLOCK_UI_TEST_BUILD=$name
  $env:PLAYWRIGHT_JSON_OUTPUT_FILE="$root/strict.json"
  pnpm test:e2e e2e/08 -g "08a|02a|08c shell|disconnected socket|500 list response|empty room result" --workers=2 '--reporter=list,json' --output="$root/strict"
  if ($LASTEXITCODE) { throw "strict checks failed for $case" }
}
$env:VITE_FLOCK_UI_SHELL=$null
$env:FLOCK_UI_TEST_BUILD=$null
$env:FLOCK_UI_STRICT=$null
$env:PLAYWRIGHT_JSON_OUTPUT_FILE=$null
```

- [四组汇总](./output/08d2-shell-checks/summary.json)、[输入哈希](./output/08d2-shell-checks/inputs.json)、[定向测试](./output/08d2-shell-checks/vitest.log)。各构建目录保留 `dist/`、`environment.log`、`features.log`、`js.sha256`、`build.log`、`status.log`、`strict-environment.log`、`strict.log`、`strict.json` 和 `strict/` 下的十页截图。以上输出为本地忽略文件。
- 首次默认组启动时 PowerShell 将未加引号的 reporter 参数拆成 `list json`，报 `Cannot find module 'list json'`，退出 1，未执行用例。保留 `e2e.log`，加引号后用同一构建执行 `strict` 组。四组 Vite 均提示主包 998.20 kB 超过 500 kB。`git diff --check -- .` 退出 0，已有 SettingsView.tsx 的换行转换提示。
