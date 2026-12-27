# 08c.rooms 单域复验

**PASS，主控可派发 02c 开启 rooms 默认值。** 2026-12-26，`refactor/desktop-ui`，`f043b93de3a382757fc0a73b5887d24496345951` 加共享未提交内容。受测源码的 rooms 仍默认关闭。08 未改生产代码和开关。实际打开默认值后须用未设置变量的新构建再验。

## 结果与证据

在 Windows、Node 26.14.0、pnpm 10.30.3、Vite 6.4.6、Playwright 1.66.1 和 Chrome 159.0.8154.113 上串行运行。每次都独立检查进程环境、Vite 生产环境与构建产物中的六个布尔值。每组先执行带项目类型检查的完整构建，浏览器从对应目录读取产物。HTTP、WS、原生 IPC 均为隔离模拟。表中变量名省略 `VITE_FLOCK_UI_`。

| SHELL | ROOMS | 实际渲染 | pnpm build 主包 | 严格套件 | 08 补验 | 本机证据 |
|---|---|---|---|---:|---:|---|
| 未设置 | 未设置 | 新壳 + RoomsView | index-DtIPHHOa.js | 17/17 | 2/2 | [default](./output/08c-rooms-default/) |
| 未设置 | 1 | 新壳 + RoomsPage | index-BQRTdOg6.js | 28/28 | 2/2 | [enabled](./output/08c-rooms-enabled/) |
| 1 | 0 | 新壳 + RoomsView | index-DtIPHHOa.js | 17/17 | 2/2 | [rollback](./output/08c-rooms-rollback/) |
| 0 | 1 | 旧壳 + RoomsView | index-DQ_ZPGse.js | 17/17 | 2/2 | [shelloff](./output/08c-rooms-shelloff/) |

四次构建退出 0。共 87 次浏览器执行，逐条确认预期通过、实际通过、只跑一次，无跳过。未启用新页的三组不收集 R2/R3 新页专属用例。默认组和显式回退组的主包 SHA-256 一致。goals、connections、sessiongraph、operations 四组中始终为 false。Vite 均提示主包 1,033.42 kB 超过 500 kB。

- [汇总和主包哈希](./output/08c-rooms-checks/summary.json) 列出按文件统计的用例数、实际入口标记和开关。[54 份输入哈希](./output/08c-rooms-checks/inputs.json) 经前后比对一致，新增的 08 用例另记于 `replay.sha256`。
- 每组保留 `dist/`、`build.log`、`environment.log`、`features.log`、`js.sha256`、`status.log`、`strict.json`、`extended.json`、执行日志和十页截图。先行的单项 `replay` 被两项 `extended` 覆盖，未重复计数。所有 `output/` 证据仅存本机。

## 验收覆盖

- **02c.rooms**。新旧入口互斥。每个作用域共用 `bindRoomStore` 和交付锁。02 两项在每组通过，包含漏收完成后用历史去重并保留并行回复，以及房间重挂载、队列与房间跨入口对同一 ID 互锁、另一 ID 并行、双击只写一次。02 定向单测另校验订阅重新挂载、每事件单次分发和作用域退役。
- **R2**。新页九项全部通过。覆盖第 100、101、500、501 条搜索定位和有限上下文、扩展读失败与重试、切房后迟到结果、上翻锚点与高度变化、同会话跨房及重连、并行重试和错误恢复、模拟原端跳转、取消删除零写入和焦点恢复。
- **R3**。新页两项全部通过。历史工作记录按需加载、失败重试、键盘查看完整长输出、实时步骤首次点击收起且完成后保留选择。
- **08**。每组 15 项壳层回归含页面卸载期间的 32 段增量单次归并、单 WS、通知深链、滚动恢复、错误与空数据、重连和十个入口。新增 `e2e/08/rooms.spec.ts` 两项在四组均通过。跨房复用同一 peer、session 和请求 ID，检查缺房增量、歧义完成、重复完成和迟到片段不会串房或清掉并行回复，未出现发送编辑器或写请求。固定时钟前进 25 小时，历史读取失败时两条流均保留，成功重试后删除闲置 25 小时的流，保留 2 小时前仍有更新的流。

## 实跑命令

以下从 `apps/flock-desktop` 执行，按组汇总，省略日志重定向。复跑时改用全新的目录前缀。08 补验在首轮四组跑完后使用同一批产物独立运行。

```powershell
foreach ($key in (Get-ChildItem Env: | Where-Object Name -like 'VITE_FLOCK_UI_*').Name) {
  [Environment]::SetEnvironmentVariable($key, $null, 'Process')
}
pnpm exec tsc --noEmit -p qa/ui/tsconfig.json
$entries = @('src/app/controller.ts','src/app/rooms.ts','src/app/routes.tsx','src/app/Queue.tsx','src/runtime/decode.ts','src/features/rooms/index.ts','src/components/RoomsView.tsx') + (Get-ChildItem -Recurse -File -Path tests/ui/02,tests/ui/03,e2e/02,e2e/03 -Include *.ts,*.tsx).FullName
pnpm exec tsc --noEmit --strict --target ES2022 --lib "ES2024,DOM,DOM.Iterable" --module ESNext --moduleResolution bundler --jsx react-jsx --skipLibCheck --isolatedModules --noUnusedLocals --noUnusedParameters --noFallthroughCasesInSwitch --allowImportingTsExtensions --moduleDetection force --useDefineForClassFields --types "node,vite/client" @entries
pnpm test:ui tests/ui/02 tests/ui/03 tests/ui/08 --maxWorkers=1 --minWorkers=1 --no-cache --reporter=verbose
$env:VITE_FLOCK_UI_ROOMS='1'
pnpm test:ui tests/ui/02 --maxWorkers=1 --minWorkers=1 --no-cache --reporter=verbose

foreach ($case in 'default','enabled','rollback','shelloff') {
  $name="08c-rooms-$case"
  $root="qa/ui/output/$name"
  if (Test-Path -LiteralPath $root) { throw "Choose a fresh output folder for $case" }
  $env:VITE_FLOCK_UI_SHELL=@{rollback='1'; shelloff='0'}[$case]
  $env:VITE_FLOCK_UI_ROOMS=@{enabled='1'; rollback='0'; shelloff='1'}[$case]
  $env:FLOCK_UI_TEST_BUILD=$null
  $env:FLOCK_UI_STRICT=$null
  pnpm build --outDir "$root/dist"
  if ($LASTEXITCODE) { throw "build failed for $case" }
  $env:FLOCK_UI_STRICT='1'
  $env:FLOCK_UI_TEST_BUILD=$name
  $suites=@('e2e/08','e2e/02')
  if ($case -eq 'enabled') { $suites+=@('e2e/03/R2','e2e/03/R3') }
  $env:PLAYWRIGHT_JSON_OUTPUT_FILE="$root/strict.json"
  # 首轮尚未加入 08c rooms 补验。复跑分开筛选以免重复计数。
  pnpm test:e2e @suites -g '08a|02a|08c shell|disconnected socket|500 list response|empty room result|02c rooms|R2 rooms|R3 work records' --workers=2 '--reporter=list,json' --output="$root/strict"
  if ($LASTEXITCODE) { throw "strict failed for $case" }
  $env:PLAYWRIGHT_JSON_OUTPUT_FILE="$root/extended.json"
  pnpm test:e2e @suites -g '08c rooms' --workers=1 '--reporter=list,json' --output="$root/extended"
  if ($LASTEXITCODE) { throw "extended failed for $case" }
}
$env:VITE_FLOCK_UI_SHELL=$null
$env:VITE_FLOCK_UI_ROOMS=$null
$env:FLOCK_UI_TEST_BUILD=$null
$env:FLOCK_UI_STRICT=$null
$env:PLAYWRIGHT_JSON_OUTPUT_FILE=$null
```

[默认 Vitest](./output/08c-rooms-checks/vitest.log) 15 文件 133/133，02 通过 33，R1 通过 31，R2 通过 29，R3 通过 29，08 通过 11。[开启 rooms 后的 02](./output/08c-rooms-checks/enabled-vitest.log) 4 文件 33/33。QA 类型检查和 `git diff --check -- .` 退出 0。

首次 02/03 独立严格检查仅用 ES2022 库，退出 2，`tests/ui/02/api.test.ts:49`、`runtime.test.ts:132,133`、`shell.test.ts:49` 报 `TS2550: Property 'withResolvers' does not exist on type 'PromiseConstructor'.` 保留 ES2022 target，给使用 Node 的测试检查传入上列 ES2024 库，退出 0。项目编译配置未改。此次未验其他域新页、全矩阵、原生平台或真实升级。
