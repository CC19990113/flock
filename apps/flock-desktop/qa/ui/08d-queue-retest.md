# 08d queued rechecks

The rechecks used the local `refactor/desktop-ui` worktree at the current shared state. No production source, default switch, commit, sync, push or PR was changed by 08d.

## Superseding follow-up

The latest T1 official test and 02c shell recheck supersede the earlier interim results in this file.

- T1 official `e2e/07/T1/settings.spec.ts` passed 2/2 with `VITE_FLOCK_UI_SHELL=1` and 2/2 with `VITE_FLOCK_UI_SHELL=0`
- 02c shell strict E2E passed 15/15 with `VITE_FLOCK_UI_SHELL=1` and 15/15 with `VITE_FLOCK_UI_SHELL=0`
- The scroll restoration reproduction and malformed-list Retry reproduction passed under both flags
- Both runs used full `pnpm build`

Latest evidence is in `C:\Users\cc\Desktop\flock\.tmp\ui-refactor\apps\flock-desktop\qa\ui\output\08d-T1-official-enabled-v2`, `C:\Users\cc\Desktop\flock\.tmp\ui-refactor\apps\flock-desktop\qa\ui\output\08d-T1-official-rollback-v2`, `C:\Users\cc\Desktop\flock\.tmp\ui-refactor\apps\flock-desktop\qa\ui\output\08d-02c-shell-enabled-v2` and `C:\Users\cc\Desktop\flock\.tmp\ui-refactor\apps\flock-desktop\qa\ui\output\08d-02c-shell-rollback-v2`.

## Environment

- Windows
- Node v26.14.0
- pnpm 10.30.3
- Playwright 1.66.1
- Vite 6.4.6
- Chromium Chrome channel
- Viewport 900 by 620 unless a test changed it
- Synthetic HTTP, WebSocket and native IPC fixtures only

## 02c.shell

**FAIL. Keep the shell default disabled.**

The final Vite builds succeeded for both flags.

| Build flag | Vite build | Strict E2E | Result |
|---|---:|---:|---|
| `VITE_FLOCK_UI_SHELL=1` | 0 | 14 passed, 1 failed | FAIL |
| `VITE_FLOCK_UI_SHELL=0` | 0 | 15 passed | PASS |

Command used for the final strict run

```powershell
$env:FLOCK_UI_STRICT='1'
$env:VITE_FLOCK_UI_SHELL='1' # then '0'
pnpm exec vite build
pnpm test:e2e e2e/08 -g "08a|02a|08c shell|disconnected socket|500 list response|empty room result" --workers=2 --output="qa/ui/output/08d-02c-shell-enabled-final"
```

`restores the harnesses scroll position` passed under both flags. The enabled-shell failure is `retains data on malformed lists and clears the stale warning after a valid retry`. The stale banner stays visible, saved data stays visible, and the Retry button resolves, but a queue Tooltip intercepts the pointer and Playwright times out at `e2e/08/shell.spec.ts:162`.

Evidence is in `C:\Users\cc\Desktop\flock\.tmp\ui-refactor\apps\flock-desktop\qa\ui\output\08d-02c-shell-enabled-final` and `C:\Users\cc\Desktop\flock\.tmp\ui-refactor\apps\flock-desktop\qa\ui\output\08d-02c-shell-rollback-final`.

The latest full `pnpm build` attempt for both flags was blocked by the unrelated in-flight diagnostic `src/features/sessiongraph/query/view/IndexPanel.tsx(103,66): TS2339 Property 'loading' does not exist`. Earlier full builds passed for both flags after a transient Rooms-domain block cleared. The E2E result above used the successful Vite builds. Vite also reported a main chunk over 500 kB.

## T1.V

The supplied `e2e/07/T1/settings.spec.ts` ran under both flags with one pass and one failure each. The reset confirmation and cancel focus test passed. The update test stopped at line 28 because `getByText("Flock-Desktop-synthetic.msi", { exact: true })` cannot match the rendered text `Flock-Desktop-synthetic.msi (2.00 MiB)` as a standalone node. The accessibility trace shows the asset and the install button are present.

An 08-only temporary recheck used a non-fragmenting text locator and directly asserted the requested behavior. It passed 1/1 under both flags. It verified one `main`, the asset, the install button, the `check_app_update` command and no `download_and_install_update` command. The temporary source file was deleted after the run.

Evidence is in `C:\Users\cc\Desktop\flock\.tmp\ui-refactor\apps\flock-desktop\qa\ui\output\08d-T1-enabled-final`, `C:\Users\cc\Desktop\flock\.tmp\ui-refactor\apps\flock-desktop\qa\ui\output\08d-T1-rollback-final`, `C:\Users\cc\Desktop\flock\.tmp\ui-refactor\apps\flock-desktop\qa\ui\output\08d-T1-asset-recheck-enabled` and `C:\Users\cc\Desktop\flock\.tmp\ui-refactor\apps\flock-desktop\qa\ui\output\08d-T1-asset-recheck-rollback`.

Functional T1 behavior passes. The supplied test still needs its asset locator corrected before the package can be called fully green.

## F1.V

The package remains READY for browser integration.

- `pnpm test:ui tests/ui/05/F1 --maxWorkers=1 --minWorkers=1 --no-cache` passed 6/6
- Strict isolated type check passed with exit 0
- The tests cover the three-way discard flow, failed-save draft retention, refresh merge, stale response handling and immediate permission queue retention
- `src/app/routes.tsx` still routes roster to `LegacyRoster`, so the new `RosterPage` has no browser entry yet

## S1.V

The package remains READY for browser integration.

- `pnpm test:ui tests/ui/06/S1 --maxWorkers=1 --minWorkers=1 --no-cache` passed 37/37
- Strict isolated type check passed with exit 0
- The candidate Vite build passed
- `e2e/06/S1/query.spec.ts` failed 0/2 because the routed page has no `Node` combobox. `src/app/routes.tsx` still routes sessiongraph to `LegacySessiongraph`

Evidence is in `C:\Users\cc\Desktop\flock\.tmp\ui-refactor\apps\flock-desktop\qa\ui\output\08d-S1-enabled`.

## K1.V, F2.V, H1.V, M1.V and R2.V

| Package | Vitest | Isolated strict type check | Browser status |
|---|---:|---:|---|
| K1.V | 21/21 | 0 | READY, operations integration pending |
| F2.V | 19/19 | 0 | READY, connections integration pending |
| H1.V | 16/16 | 0 | READY, operations integration pending |
| M1.V | 23/23 | 0 | READY, operations integration pending |
| R2.V | 29/29 | 0 | READY, rooms integration pending |

Commands used

```powershell
pnpm test:ui tests/ui/07/K1 --maxWorkers=1 --minWorkers=1 --no-cache
pnpm test:ui tests/ui/05/F2 --maxWorkers=1 --minWorkers=1 --no-cache
pnpm test:ui tests/ui/07/H1 --maxWorkers=1 --minWorkers=1 --no-cache
pnpm test:ui tests/ui/07/M1 --maxWorkers=1 --minWorkers=1 --no-cache
pnpm test:ui tests/ui/03/R2 --maxWorkers=1 --minWorkers=1 --no-cache
```

All five isolated strict type checks exited 0. The new pages are not yet selected by the shell route registry. R2 also surfaced the existing 02c follow-up that `controller.ts` still uses a global `delivery` lock and should switch to delivery-ID locking before rooms integration.
