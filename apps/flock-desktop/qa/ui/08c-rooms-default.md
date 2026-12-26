# 08c.rooms 默认开启复验

**PASS，可以由主控派发下一就绪域。** 2026-12-26，`refactor/desktop-ui`，`f043b93de3a382757fc0a73b5887d24496345951` 加当前共享内容。所有构建均在本地完成。Windows、Node 26.14.0、pnpm 10.30.3、Vite 6.4.6、Playwright 1.66.1 和 Chrome 159.0.8154.113。仅使用合成 HTTP、WS 和原生 IPC。

## 结论

在进程和 Vite 生产环境中均未设置任何 `VITE_FLOCK_UI_*` 变量时，构建出的主包为 `index-BQRTdOg6.js`，shell 和 rooms 为真，另外四项为假。浏览器显示唯一新壳和 RoomsPage。主包 SHA-256 为 `E8A9A9D73A0702C800CEE59DF8DDBED0AFF43F9210F5E3D1662322ED2DC45DC9`，和本轮显式开启、[前次接线复验](./08c-rooms.md)的显式开启产物一致。

| SHELL | ROOMS | Chrome 实测 | 完整构建主包 | 严格结果和本机证据 |
|---|---|---|---|---|
| 未设置 | 未设置 | 新壳 + RoomsPage | index-BQRTdOg6.js | [30/30](./output/08c-rdefault-default/strict.json) |
| 未设置 | 0 | 新壳 + RoomsView | index-DtIPHHOa.js | [19/19](./output/08c-rdefault-rollback/strict.json) |
| 0 | 未设置 | 旧壳 + RoomsView | index-DQ_ZPGse.js | [19/19](./output/08c-rdefault-shelloff/strict.json) |
| 未设置 | invalid | 新壳 + RoomsView | index-DtIPHHOa.js | [19/19](./output/08c-rdefault-invalid/strict.json) |
| 未设置 | 1 | 新壳 + RoomsPage | index-BQRTdOg6.js | [30/30](./output/08c-rdefault-enabled/strict.json) |

五次完整构建退出 0。五组共 117 次执行，逐项确认预期和实际均为通过，每项只跑一次，零跳过。每组包括 15 项壳层回归、02 两项入口与交付互锁、08 两项跨房回放与过期清理。两组新入口各追加 R2 九项和 R3 两项，覆盖搜索边界、阅读锚点、并行回复、重连、独立重试、房间详情与工作记录。回退组仅收集适用用例。SHELL=0 时产物的 rooms 布尔值仍为真，路由受壳开关约束，页面实测为旧房间。五组均确认 connections、sessiongraph、operations、goals 为假。

## 测试设施与独立验证

对照上轮 54 份文件哈希，08 开工前仅 `src/app/features.ts`、`tests/ui/02/runtime.test.ts`、`tests/ui/02/rooms.test.tsx`、`e2e/02/rooms.spec.ts` 有变动。08 更新 `e2e/08/rooms.spec.ts` 的缺省预期、`playwright.config.ts` 的收集条件和 `qa/ui/README.md`，另写本报告。未改应用、默认开关或 02、03 作者测试。

1. 更新 08 默认断言后，在调整收集配置前，先用完全未设置变量的默认构建和测试进程运行 02、08。[原始 19/19 报告](./output/08c-rdefault-default/raw.json) 明确记录 `workspace (aside data-rail=true)` 和 `RoomsPage`。这 19 项不再累计。
2. R2/R3 原用例在发现测试时检查字面值 `"1"`。新 Playwright 配置只在收集新房间用例的测试进程内将缺省 ROOMS 解析为 `1`，不参与构建。回退时排除两套专属测试。对原默认产物再跑完整 30 项。所有配置都通过 DOM 标记验证实际入口。
3. [结果及哈希汇总](./output/08c-rdefault-checks/summary.json) 按文件列出真实执行数。各组独立目录保留 `environment.log`、`features.log`、`dist/`、`js.sha256`、`build.log`、`strict-environment.log`、`strict.log`、`strict.json`、`status.log` 和十页截图。环境日志记录命令启动前的进程和 Vite 值。复核 [55 份输入](./output/08c-rdefault-checks/inputs.json) 和最终配置的哈希均一致。输出仅在本机保留。

## 实跑命令

在 `apps/flock-desktop` 串行执行，以下省略日志重定向。复跑需另用新的目录前缀。原始 19 项使用同一筛选表达式，测试目录只传 `e2e/08 e2e/02`，输出名为 `raw`。

```powershell
foreach ($key in (Get-ChildItem Env: | Where-Object Name -like 'VITE_FLOCK_UI_*').Name) {
  [Environment]::SetEnvironmentVariable($key, $null, 'Process')
}
pnpm exec tsc --noEmit -p qa/ui/tsconfig.json
$entries = @('src/app/controller.ts','src/app/rooms.ts','src/app/routes.tsx','src/app/Queue.tsx','src/runtime/decode.ts','src/features/rooms/index.ts','src/components/RoomsView.tsx') + (Get-ChildItem -Recurse -File -Path tests/ui/02,tests/ui/03,e2e/02,e2e/03 -Include *.ts,*.tsx).FullName
pnpm exec tsc --noEmit --strict --target ES2022 --lib "ES2024,DOM,DOM.Iterable" --module ESNext --moduleResolution bundler --jsx react-jsx --skipLibCheck --isolatedModules --noUnusedLocals --noUnusedParameters --noFallthroughCasesInSwitch --allowImportingTsExtensions --moduleDetection force --useDefineForClassFields --types "node,vite/client" @entries
pnpm test:ui tests/ui/02 --maxWorkers=1 --minWorkers=1 --no-cache --reporter=verbose
foreach ($case in 'default','rollback','shelloff','invalid','enabled') {
  $name="08c-rdefault-$case"
  $root="qa/ui/output/$name"
  if (Test-Path -LiteralPath $root) { throw "Choose a fresh output directory for $case" }
  $env:VITE_FLOCK_UI_SHELL=@{shelloff='0'}[$case]
  $env:VITE_FLOCK_UI_ROOMS=@{rollback='0'; invalid='invalid'; enabled='1'}[$case]
  $env:FLOCK_UI_TEST_BUILD=$null
  $env:FLOCK_UI_STRICT=$null
  pnpm build --outDir "$root/dist"
  if ($LASTEXITCODE) { throw "build failed for $case" }
  $env:FLOCK_UI_TEST_BUILD=$name
  $env:FLOCK_UI_STRICT='1'
  $env:PLAYWRIGHT_JSON_OUTPUT_FILE="$root/strict.json"
  pnpm test:e2e e2e/08 e2e/02 e2e/03/R2 e2e/03/R3 -g '08a|02a|08c shell|disconnected socket|500 list response|empty room result|02c rooms|R2 rooms|R3 work records|08c rooms' --workers=2 '--reporter=list,json' --output="$root/strict"
  if ($LASTEXITCODE) { throw "strict failed for $case" }
}
$env:VITE_FLOCK_UI_SHELL=$null
$env:VITE_FLOCK_UI_ROOMS=$null
$env:FLOCK_UI_TEST_BUILD=$null
$env:FLOCK_UI_STRICT=$null
$env:PLAYWRIGHT_JSON_OUTPUT_FILE=$null
```

[02 定向 Vitest](./output/08c-rdefault-checks/vitest.log) 四文件 36/36，含七组开关。QA 和 02/03 独立严格类型检查、`git diff --check -- .` 均退出 0。Vite 主包 1,033.42 kB，仍有超过 500 kB 的警告。未验其他域新页、全矩阵、原生平台或真实升级。
