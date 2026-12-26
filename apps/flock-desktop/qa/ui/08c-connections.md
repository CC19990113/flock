# 08c.connections 集成验收

**FAIL。退 F2 修复联邦配置弹窗，connections 保持默认关闭。** 2026-12-26，`refactor/desktop-ui`，`f043b93de3a382757fc0a73b5887d24496345951` 加本地共享未提交内容。本轮验证 02c.connections 与 F1.connections 的交回版本。08 只新增 [浏览器用例](../../e2e/08/connections.spec.ts)、本报告和忽略目录内的证据，未改应用、作者测试或默认值。

## 阻断项与复现

两组新连接页各有 3 次失败，来自同一条交互路径。操作全程使用合成数据，未发出配置写入。

1. 900×620 英文，联邦 → Advanced，修改 Node Display Name 为 Draft。收到 `federation_updated` 后标题更新、输入保稿。点击 Computers，弹窗出现后选 Stay here。焦点记录末段为 `Stay here → Computers → Close`。对话框再次打开，背景标签变为不可访问。[作者用例轨迹](./output/08c-connections-enabled/strict/05-F2-federation-backgroun-49a9e-on-can-stay-save-or-discard-e2e/trace.zip)定位在 `e2e/05/F2/federation.spec.ts:150:21` 第二次点击。下方是原始报错。
   ```text
   TimeoutError: locator.click: Timeout 5000ms exceeded.
   Call log:
     - waiting for getByRole('tab', { name: 'Computers' })
   ```
2. 08 拆开各个动作，在操作后直接断言弹窗消失。[鼠标 Stay here](./output/08c-connections-enabled/extended/08-connections-08c-connect-bdd19-rk-guard-once-via-Stay-here-e2e/trace.zip)和[键盘 Home → Escape](./output/08c-connections-enabled/extended/08-connections-08c-connect-0b764-twork-guard-once-via-Escape-e2e/trace.zip)均在 `e2e/08/connections.spec.ts:204` 失败。键盘焦点为 `Advanced → Computers → Close → Computers → Close`。两组完整轨迹见各自 `extended.json` 内的 `guard-focus` 附件和[汇总](./output/08c-connections-checks/summary-final.json)。
   ```text
   Error: expect(locator).toHaveCount(expected) failed
   Locator:  getByRole('dialog', { name: 'Unsaved local changes' })
   Expected: 0
   Received: 1
   Timeout:  4000ms
   ```
3. **归属 F2**。优先排查 `src/features/federation/pair/view/Network.tsx:57,86–89,147–148`。关闭时清空 leaving，同时条件移除 returnFocusRef。结合 `src/components/ui/focus.ts:19` 的回退焦点、`src/components/ui/Controls.tsx:87–106` 的标签激活及 `useFederation.ts:106–109` 的切换保护，焦点回到未选中的 Computers 很可能再次触发离开确认。此处为源码推断。若涉及共用控件，由主控协调 01。修复后应回焦当前 Advanced，Draft 保留，零写入，下一次切换可重新选择，放弃和保存仍须通过。由 08 在新目录重建重验，通过后才可派 02 切默认值。

## 构建和浏览器结果

Windows，PowerShell 7.6.9，Node 26.14.0，pnpm 10.30.3，Vite 6.4.6，Playwright 1.66.1，Chrome 159.0.8154.113。HTTP、WS 与原生 IPC 均由独立上下文拦截，默认视口 900×620。七组分别执行 `pnpm build`，全部退出 0。表中开关省略 `VITE_FLOCK_UI_`，缺省表示进程和 Vite 生产环境都未设置该值。

| SHELL | CONNECTIONS | 实测壳 / 房间 / 连接 | 主包 | 作者与回归 | 08 补验 |
|---|---|---|---|---:|---:|
| 缺省 | 缺省 | 新 / 新 / 旧 | index-BTDTFWd2.js | [32/32](./output/08c-connections-default/strict.json) | [2/2](./output/08c-connections-default/extended.json) |
| 缺省 | 1 | 新 / 新 / 新 | index-BjhQ7dRG.js | [36/37](./output/08c-connections-enabled/strict.json) | [6/8](./output/08c-connections-enabled/extended.json) |
| 缺省 | 0 | 新 / 新 / 旧 | index-BTDTFWd2.js | [32/32](./output/08c-connections-rollback/strict.json) | [2/2](./output/08c-connections-rollback/extended.json) |
| 缺省 | invalid | 新 / 新 / 旧 | index-BTDTFWd2.js | [32/32](./output/08c-connections-invalid/strict.json) | [2/2](./output/08c-connections-invalid/extended.json) |
| 0 | 1 | 旧 / 旧 / 旧 | index-CsewvRzp.js | [26/26](./output/08c-connections-shelloff/strict.json) | [2/2](./output/08c-connections-shelloff/extended.json) |
| invalid | 1 | 旧 / 旧 / 旧 | index-CsewvRzp.js | [26/26](./output/08c-connections-shellbad/strict.json) | [2/2](./output/08c-connections-shellbad/extended.json) |
| 1 | 1 | 新 / 新 / 新 | index-BjhQ7dRG.js | [36/37](./output/08c-connections-explicit/strict.json) | [6/8](./output/08c-connections-explicit/extended.json) |

- 共 242/248，其中严格组 220/222、补验 22/26。逐条核对预期成功、实际状态和执行次数，无跳过、重试或 flaky。早期 `guard` 组由增加键盘场景后的 `extended` 完整覆盖，保留原记录，未重复累计。
- 各组核对环境与主包六个开关。rooms 保持默认开启，壳关闭时实测回退。goals、sessiongraph、operations 全程关闭。相同主包名的组逐一比对 SHA-256 一致。每组目录含 `dist`、环境、开关、主包哈希、构建和执行日志、JSON、截图及失败轨迹。前后对照[初始 256 份输入](./output/08c-connections-checks/inputs.json)和[最终 257 份输入](./output/08c-connections-checks/inputs-extended.json)，仅增加本轮 08 用例。全部 output 证据仅在本机保留。

## 通过范围和证据

- **02c.connections 接线与事件**。七组都运行 `e2e/02/connections.spec.ts`，每组 1/1。一个订阅连接，单次配对推送只触发一次状态读取和一个通知。状态中包含重复和过期项，徽标仍为 1。通知跳至正确队列，联邦页与成员页各只挂载一个入口。两组新页都用键盘从 Hub 定位非首位成员 `lab:second`，核对远端标签、选中行、详情 ID 和跳回的 Hub。五组回退验证经典页和成员选中。每组另有 02 房间 2 项和 08 基线、历史复现、壳层、房间与故障回放 18 项，包括旧 05b 弹窗 Esc 回焦、离页增量单次归并和单 WS。
- **F1.connections 通过本次覆盖**。两组新页各 4/4，五组旧页各 2/2。通过第二位远端成员 `west:beta` 注入 `peer_updated`，已编辑的名称保稿，未改字段跟随远端更新。挂起第一项权限请求后切换另一项，确认只发出一次 PUT，第一项成功后第二项带上已确认值。第二项返回 500 只回滚该字段，草稿保留，峰值并发 1。显式保存期间权限、保存、删除、切标签及新页 Hub 操作均互锁。删除确认 Esc 取消零删除且回焦。新页在 780×620 验证单栏详情、返回选中、重新进入、未添加别名及能力标签的离开保护、留在当前、Esc 回焦和放弃零写。跳 Hub 保存时拒绝关闭，首次 500 保稿，第二次请求体一致，成功才跳转。迟到目标由作者的 Vitest 覆盖，浏览器验证的是已到达的第二位成员。
- **F2**。两组新页的作者测试各 5/6，五组旧页各 5/5。双向各 8 条、中英长名、错误、过期、Hub 链接、键盘开关 Hub 与凭据弹窗、坏读保留与重试、批准前复核及防重通过。08 独立验证放弃零写，保存只写一次 `{"display_name":"Draft"}`。留在当前的失败见上。
- **F3、F4**。两组新页各通过 F3 3/3、F4 7/7，验证签发后注册失败、跨页保留重试且不泄漏明文、复用原签发、吊销和 HTTPS 地址一致性。存储包含错误、空、过期、断线恢复、冲突与版本变更禁写、复读、写互锁和独立策略。默认、显式关闭和非法连接值另各过 F4 旧页 6/6。关闭壳和非法壳两组产物的 connections 布尔值仍为真，但实际为旧页，未收集只看该布尔值判定布局的 F3、F4 和 F2 新页专属用例。
- [默认 Vitest](./output/08c-connections-checks/default-vitest-fixed.log) 16 文件 150/150，02 为 43，F1/F2/F3/F4 为 16/19/35/26，08 为 11。[显式开启后的 02](./output/08c-connections-checks/enabled-vitest.log) 43/43。02/05 严格类型、08 QA 类型及 `git diff --check -- .` 退出 0。默认首次把三个目录误传为一个参数，Vitest 报 `No test files found, exiting with code 1`，未执行用例。已用三个独立参数重跑。保留首次日志。Vite 七次均提示主包 1,061.63 kB 超过 500 kB。Git 提示既有 SettingsView.tsx 换行转换。


## 实跑命令

桌面目录内串行执行。按类别列出，省略日志重定向与哈希采集。实跑前缀为 `08c-connections`，下方复跑命令改用新前缀。首次 `guard` 使用相同补验命令和早期用例。严格组排除本轮无关的 07c，按实际入口选取适用场景。

```powershell
$ErrorActionPreference='Stop'
$prefix='08c-connections-retest'
$checks="qa/ui/output/$prefix-checks"
function Set-ConnectionsBuildFlags([string]$group) {
  foreach ($key in (Get-ChildItem Env: | Where-Object Name -like 'VITE_FLOCK_UI_*').Name) {
    [Environment]::SetEnvironmentVariable($key, $null, 'Process')
  }
  $env:VITE_FLOCK_UI_CONNECTIONS=@{enabled='1'; rollback='0'; invalid='invalid'; shelloff='1'; shellbad='1'; explicit='1'}[$group]
  $env:VITE_FLOCK_UI_SHELL=@{shelloff='0'; shellbad='invalid'; explicit='1'}[$group]
  $env:FLOCK_UI_TEST_BUILD=$null
  $env:FLOCK_UI_STRICT=$null
  $env:PLAYWRIGHT_JSON_OUTPUT_FILE=$null
}
$groups=@('default','enabled','rollback','invalid','shelloff','shellbad','explicit')
foreach ($group in $groups) {
  Set-ConnectionsBuildFlags $group
  $root="qa/ui/output/$prefix-$group"
  if(Test-Path -LiteralPath $root){throw "Existing evidence $root"}
  pnpm build --outDir "$root/dist"
  if ($LASTEXITCODE) {throw "Build failed $group"}
}
Set-ConnectionsBuildFlags default
pnpm test:ui tests/ui/02 tests/ui/05 tests/ui/08 --maxWorkers=1 --minWorkers=1 --no-cache --reporter=verbose
Set-ConnectionsBuildFlags enabled
pnpm test:ui tests/ui/02 --maxWorkers=1 --minWorkers=1 --no-cache --reporter=verbose
Set-ConnectionsBuildFlags default
$entries=@('src/app/controller.ts','src/app/routes.tsx','src/app/features.ts','src/features/roster/index.ts','src/features/federation/index.ts','src/components/RosterView.tsx','src/components/FederationView.tsx','src/cloudKits.ts','src/components/WorkspaceStorageCard.tsx') + (Get-ChildItem -Recurse -File -Path tests/ui/02,tests/ui/05,e2e/02,e2e/05 -Include *.ts,*.tsx).FullName
pnpm exec tsc --noEmit --strict --target ES2022 --lib "ES2024,DOM,DOM.Iterable" --module ESNext --moduleResolution bundler --jsx react-jsx --skipLibCheck --isolatedModules --noUnusedLocals --noUnusedParameters --noFallthroughCasesInSwitch --allowImportingTsExtensions --moduleDetection force --useDefineForClassFields --types "node,vite/client" @entries
pnpm exec tsc --noEmit -p qa/ui/tsconfig.json
foreach ($group in $groups) {
  Set-ConnectionsBuildFlags $group
  $name="$prefix-$group"
  $root="qa/ui/output/$name"
  $env:FLOCK_UI_TEST_BUILD=$name
  $env:FLOCK_UI_STRICT='1'
  $env:PLAYWRIGHT_JSON_OUTPUT_FILE="$root/strict.json"
  $suites=@('e2e/08/baseline.spec.ts','e2e/08/shell.spec.ts','e2e/08/repro.spec.ts','e2e/08/runtime-replay.spec.ts','e2e/08/rooms.spec.ts','e2e/02','e2e/05/F2')
  $exclude='07c '
  if($group -in 'enabled','explicit'){$suites+=@('e2e/05/F3','e2e/05/F4')}
  elseif($group -in 'shelloff','shellbad'){$exclude+='|background refresh preserves edited fields'}
  else {$suites+='e2e/05/F4'; $exclude+='|workspace policy survives'}
  pnpm test:e2e @suites --grep-invert $exclude --workers=2 '--reporter=list,json' --output="$root/strict"
}
$phase='extended'
foreach($group in $groups) {
  Set-ConnectionsBuildFlags $group
  $name="$prefix-$group"
  $root="qa/ui/output/$name"
  if(!(Test-Path "$root/dist/index.html") -or (Test-Path "$root/$phase.json")){throw "Build missing or evidence exists $name"}
  $env:FLOCK_UI_TEST_BUILD=$name
  $env:FLOCK_UI_STRICT='1'
  $env:PLAYWRIGHT_JSON_OUTPUT_FILE="$root/$phase.json"
  pnpm test:e2e e2e/08/connections.spec.ts --workers=1 '--reporter=list,json' --output="$root/$phase"
}
Set-ConnectionsBuildFlags default
git diff --check -- .
```

未做默认开启验证、全量 240 场景矩阵、原生联验或真实更新。
