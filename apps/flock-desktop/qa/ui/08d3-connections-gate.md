# 08d 三任 · connections 接线前复核

**F1.V PASS，F2.V PASS，F3.V PASS，F4.V PASS。主控可派 02c.connections。**

2026-12-26，Windows，PowerShell 7.6.9，Node 26.14.0，pnpm 10.30.3，TypeScript 5.9.3，Vitest 3.2.7。基线为 `refactor/desktop-ui` 的 `f043b93de3a382757fc0a73b5887d24496345951` 加本地共享未提交内容。路径相对 `apps/flock-desktop/`。

按 v2 第 4 节第 3、4 项，以下结论只解锁接线。以本轮实跑、严格类型和具名导出核验更新[队列复验](./08d-queue-retest.md)中 F1、F2 的 READY，复核[原回执](./08c-shell.md)中 F3、F4 的 PASS。[默认壳](./08d2-shell-default.md)与[默认 rooms](./08c-rooms-default.md)沿用前次验收。当前 `src/app/features.ts` 仅 shell、rooms 缺省开启，`src/app/routes.tsx:35–36` 仍选 LegacyRoster、LegacyFederation。08 未改应用、开关或作者测试。

## 实现结果

| 包 | 定向 Vitest | 严格类型 | 核对的公开入口与参数 |
|---|---:|---:|---|
| F1.V PASS | [6/6](./output/08d3-connections-gate/F1-vitest.log) | 退出 0 | `src/features/roster/index.ts` 的 `RosterPage(RosterPageProps)` 兼容原成员页 props，另有 `onOpenHub?: (hubId: string) => void`，`reducePeerDraft(state, action)` 返回 PeerDraftState |
| F2.V PASS | [19/19](./output/08d3-connections-gate/F2-vitest.log) | 退出 0 | `src/features/federation/index.ts` 的 `FederationPage(FederationPageProps)` 接受原联邦页 props，`selectPairQueue(requests, { pending_pair_requests, hubs }, nowMs)` 返回只读 PairQueueItem 数组 |
| F3.V PASS | [35/35](./output/08d3-connections-gate/F3-vitest.log) | 退出 0 | `src/features/federation/cloud/view/index.ts` 的 `CloudSetup` 接受原联邦页 props 和可选 `onBusyChange(busy)` |
| F4.V PASS | [26/26](./output/08d3-connections-gate/F4-vitest.log) | 退出 0 | `src/features/federation/storage/view/index.ts` 的 `WorkspaceStorage({ online, status, onRefresh })` |

四包 7 个文件 86/86，另跑 [08 现有契约测试](./output/08d3-connections-gate/08-vitest.log) 4/4，均无跳过。QA 类型检查与[公开导出检查](./output/08d3-connections-gate/public-contracts.ts)均退出 0。后者直接按具名入口校验两个新旧页面的参数兼容性、Hub 回调、两个模型签名和云、存储组件类型。对比所列 [66 份输入](./output/08d3-connections-gate/inputs.json)的 SHA-256，前后一致。[退出码汇总](./output/08d3-connections-gate/status.log)及日志仅保存在本机忽略目录。

- F1 六项是模型测试，涵盖权限按成员串行、失败回滚、旧响应隔离、刷新保稿、显式保存和放弃时保留在途权限。08 另从公开入口静态渲染中英混合长名。源码 `src/features/roster/view/RosterPage.tsx:490–562,613,631,651,884–905` 确认新增、切标签和切成员使用 `requestLeave`，对话框提供保存、放弃和留在当前。三项按钮交互仍待浏览器验证。
- F2 的 13 项队列测试和 6 项视图及数据测试涵盖双向各 8 条、同 ID 区分、过期与错误、Hub 关联、坏数据、原入口与新页分离及服务端渲染无写入。新页从 F3、F4 公开入口装配云和工作区，Hub 与凭据编辑均使用公共 Dialog。F3、F4 复跑包括一次签发两次注册尝试、URL 校验、投影冲突、离线保护和确认时重读。

## 交给 02c 和后续 08c 的检查项

1. **Hub 返回成员时的定位有缺口。** `src/features/federation/pair/view/Hubs.tsx:148` 发出 `{ tab: "roster", peerId: peer.id }`。当前 RosterPage 未读 `route.peerId`，也没有选中成员入参，初始显示本地标签并选首项（第 56–63、260–261、345–350 行）。02c 接入时应保留目标 ID，主控可交 F1 补齐路由消费。用非首位的远程成员验证 Hub 返回后标签、选中项与详情均正确。反向由 02c 将 `onOpenHub(hubId)` 转为联邦路由，F2 已读取 `route.hubId`。
2. **脏草稿与回退写入要实测。** F1 的 Hub 按钮（第 758 行）直接调用回调，未经过上述三选项。旧 `src/components/RosterView.tsx:533–598,1382` 仍单独提交权限，禁用条件仅覆盖正在切换的键。08c 应测带草稿跳 Hub、旧入口连续切换不同权限及失败回滚，确认写入互锁与保稿。以上为静态发现，未作浏览器通过或失败判定。
3. 本轮未启动构建或浏览器。02c 交回后再验新旧入口、通知与热事件单次消费、双向跳转、配对、云、存储、键盘回焦及关闭回退。F1 当前没有专属 E2E，需在 08c 补验。**connections 维持默认关闭，待 08c.connections PASS 后再由 02 切默认值。**

## 实跑命令

在桌面目录串行执行，使用合成数据和隔离的 HTTP、WS 防护。以下省略日志重定向。各包严格检查包含已存在的测试和 E2E 源文件，E2E 只做类型检查。

```powershell
foreach ($key in (Get-ChildItem Env: | Where-Object Name -like 'VITE_FLOCK_UI_*').Name) {
  [Environment]::SetEnvironmentVariable($key, $null, 'Process')
}
foreach ($id in 'F1','F2','F3','F4','08') {
  $target = if ($id -eq '08') {'tests/ui/08/contract-gates.test.tsx'} else {"tests/ui/05/$id"}
  pnpm test:ui $target --maxWorkers=1 --minWorkers=1 --no-cache --reporter=verbose
}
$entries = @{
  F1 = @('src/features/roster/index.ts','src/components/RosterView.tsx')
  F2 = @('src/features/federation/index.ts','src/components/FederationView.tsx')
  F3 = @('src/features/federation/cloud/view/index.ts','src/cloudKits.ts')
  F4 = @('src/features/federation/storage/view/index.ts','src/components/WorkspaceStorageCard.tsx')
}
$flags = @('--noEmit','--strict','--target','ES2022','--lib','ES2022,DOM,DOM.Iterable','--module','ESNext','--moduleResolution','bundler','--jsx','react-jsx','--skipLibCheck','--isolatedModules','--noUnusedLocals','--noUnusedParameters','--noFallthroughCasesInSwitch','--allowImportingTsExtensions','--moduleDetection','force','--useDefineForClassFields','--types','node,vite/client')
foreach ($id in 'F1','F2','F3','F4') {
  $dirs = @("tests/ui/05/$id","e2e/05/$id") | Where-Object { Test-Path -LiteralPath $_ }
  $files = $entries[$id] + (Get-ChildItem -LiteralPath $dirs -Recurse -File | Where-Object Extension -In '.ts','.tsx' | ForEach-Object { Resolve-Path -Relative $_.FullName })
  pnpm exec tsc @flags @files
}
pnpm exec tsc --noEmit -p qa/ui/tsconfig.json
pnpm exec tsc @flags qa/ui/output/08d3-connections-gate/public-contracts.ts
git diff --check -- .
```

`git diff --check -- .` 退出 0，已有 SettingsView.tsx 换行转换提示。
