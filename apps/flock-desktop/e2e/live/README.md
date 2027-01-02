# Live Desktop memory and project tests

Run from `apps/flock-desktop` with installed workspace dependencies, Node.js with
`node:sqlite` enabled, and Chrome on Windows or a Playwright Chromium installation.
The commands below use PowerShell. Keep `CARGO_TARGET_DIR` set for the test run.

```powershell
$env:CARGO_TARGET_DIR = 'E:\flock-cargo-target\post-01-live-e2e'
$env:CARGO_BUILD_JOBS = '2'
$env:CARGO_PROFILE_DEV_DEBUG = '0'
$env:CARGO_PROFILE_TEST_DEBUG = '0'
$env:CARGO_INCREMENTAL = '0'
pnpm exec vite build
cargo build --manifest-path ../../Cargo.toml --locked --features flock-cli/bundled-adapters -p flock-cli --bin flock -p flock-worktree-cli --bin flock-worktree -p flock-memory-module --bin flock-memory
$env:FLOCK_MEMORY_TEST_BIN = Join-Path $env:CARGO_TARGET_DIR 'debug/flock-memory.exe'
pnpm run test:e2e:live
```

Build the default Desktop bundle before the daemon. The Hub prefers its embedded
assets, so rebuild the binary after changing the bundle. The fixture checks the
served HTML against `dist/index.html`.

The live history tests use the bundled transcript adapter and enable the built Memory sidecar only in the temporary Hub.

The project tests enable the locally built Worktree module only in temporary
Hubs. They check a disposable Git repository, uncommitted changes, branch
conflicts, incorrect paths, missing modules, navigation and room and goal drafts.
On Windows the test
looks for Git in `C:/Program Files/Git/cmd`. Set `FLOCK_TEST_GIT_DIR` to the
directory containing Git if it is installed elsewhere. Run just this flow with
`pnpm run test:e2e:live projects-live`.

Each test starts its own foreground `flock daemon` on ephemeral IPv4 loopback.
The fixture checks the child PID via `/healthz` before using its temporary admin
token. Chromium signs in through the Hub's one-time Web session exchange.
The first-sync test observes the empty workbench and the transition to v7 on
the same page. Other tests index the synthetic Claude transcript before login.
Teardown waits for the daemon to exit before removing its data and profile.
The default Playwright project excludes this directory.

To exercise isolation across concurrent daemons, run
`pnpm run test:e2e:live --fully-parallel --workers=2 --repeat-each=3`.

To check just the live TypeScript files, run

```powershell
pnpm exec tsc --noEmit --strict --noUnusedLocals --noUnusedParameters --target ES2022 --module ESNext --moduleResolution bundler --types node playwright.live.config.ts e2e/live/hub.ts e2e/live/transcript.ts e2e/live/memory-live.spec.ts e2e/live/projects-live.spec.ts
```
