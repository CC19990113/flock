# Flock Bridge for Windows

A local, dependency-free Node.js bridge for Flock, OMP, Pi, Hermes detection and ngrok setup. It lives in `adapters/windows-agent-bridge/`. No package installation, daemon restart or account login is needed for local checks.

On the verified Windows 11 host with Node v24.19.0 and Flock 0.3.6, Flock answered at `127.0.0.1:47200`. The [verification report](docs/verification-report.md) distinguishes protocol checks from live tasks.

- **OMP** completed ACP v1 initialization. Isolated JSON and RPC both returned `NO_MODEL`.
- **Pi** had no standalone executable (`INTERFACE_UNVERIFIED`).
- **Hermes** was not installed and was not downloaded (`NOT_INSTALLED`). The module provides only read-only detection and the adapter interface.
- **ngrok** passed native v3 config validation. Its Windows service was running, but the API on port 4040 returned `ECONNREFUSED`. Public HTTPS and CloudPull enrollment remain unverified.

## Start here

Use Windows PowerShell with a trusted Node.js 24 installation on `PATH`. Start at the repository root. All subsequent commands in this guide run from the adapter directory.

```powershell
Set-Location -LiteralPath '.\adapters\windows-agent-bridge'
.\scripts\flock-bridge.cmd status
.\scripts\flock-bridge.cmd health
.\scripts\flock-bridge.cmd doctor --json
.\scripts\flock-bridge.cmd smoke
.\scripts\test.ps1
```

Double-click [flock-bridge.cmd](scripts/flock-bridge.cmd) to open the interactive ngrok guide. It asks for a **public HTTPS origin only** and requests confirmation before writing each review file. Enter acknowledges a private step. Q pauses. The guide cannot install a service, start a tunnel, change Flock or log in. For preview only, run `.\scripts\flock-bridge.cmd ngrok-wizard --interactive --dry-run`. The [PowerShell wrapper](scripts/flock-bridge.ps1) accepts the same options. If local script policy prevents a wrapper from running, use `node.exe .\src\cli\index.mjs help`.

| Command | Effect |
| --- | --- |
| `status [module]` | Read-only inventory and local checks. Exit 0 means the report was produced. |
| `health [module]` | Checks Flock by default. Verifies a single loopback listener, its owner and the GET response. |
| `doctor [module]` | Checks enabled modules and writes a sanitized snapshot to `state/runtime.json`. |
| `smoke [module]` | Real version, transport and task checks in disposable directories. Never attaches to an existing session. |
| `enable <module>` / `disable <module>` | Toggle local bridge participation. Installed apps, services and Flock stay unchanged. |
| `ngrok-wizard` | Step-by-step setup and service review. Scripted runs default to a dry run. |
| `verify-https --url …` | Explicitly compare one approved public HTTPS health response with local Flock. |
| `cloud-bundle --url …` | Preview a restricted CloudPull onboarding plan. `--write` creates a new review file. |
| `rollback-plan` | Show recovery guidance without executing it. |

Use `--json` for structured output, except during interactive prompts. Exit **1** means invalid input or an execution error. Exit **2** means incomplete checks, a paused guided step, or no enabled target. An all-module doctor or smoke run is expected to return 2 on the observed machine. Check each module's status.

## Configuration and module switches

[The template](config/flock-bridge.template.json) enables discovery of `flock`, `omp`, `pi`, `hermes` and `ngrok`. The first toggle creates `config/flock-bridge.local.json`. Edit only this local copy for OMP JSON/RPC selection, 3–120 second agent timeouts or a public ngrok origin. The [JSON Schema](config/flock-bridge.schema.json) describes the accepted file. The [runtime validator](src/config/schema.mjs) rejects unknown settings, alternate Flock addresses and permission changes. Never add private values to either file.

```powershell
.\scripts\flock-bridge.cmd disable pi
.\scripts\flock-bridge.cmd status pi
.\scripts\flock-bridge.cmd enable pi
.\scripts\flock-bridge.cmd smoke omp --json
```

The required settings are `loopback_only=true`, `skip_permissions=false`, `workspace_projection=false`, `remote_verify=false` and `bulk_adopt_mcp_skills=false`. A module switch grants no operating system or Flock permissions. Hermes has detection only, even when enabled.

## Connect local agents to Flock

Flock 0.3.6 offers no built-in `apply` target for these three agents. [The optional MCP template](config/flock-mcp.template.json) describes a single stdio server matching Flock's gateway protocol. Replace both `<ADAPTER_ROOT>` placeholders in a private copy with the absolute Windows path to `adapters/windows-agent-bridge`. Escape each backslash as `\\` in JSON. Ensure Flock resolves `node` from a trusted `PATH`. The default server exposes only health and the template allows no peers. Review it in the local Flock console, assign at most one approved caller, and keep task access off unless separately reviewed. See [the integration contract](docs/architecture.md) for task opt-in, the adapter API and verification limits. This project does not auto-register peers, adopt skills or import a provider profile.

## ngrok and Cloud Peer quick start

1. Sign up or sign in privately at the [ngrok dashboard](https://dashboard.ngrok.com/login). Keep browser data out of the terminal and repository.
2. Open [Domains](https://dashboard.ngrok.com/domains). Confirm the assigned **static dev domain**. New free accounts generally receive a fixed name automatically. Use the exact HTTPS origin without a trailing slash. [Domain behavior](https://ngrok.com/docs/gateway/domains)
3. Store the ngrok Authtoken privately outside the repository, using the official `ngrok config add-authtoken` workflow in a separate, non-recorded session or an approved Windows-protected mechanism. The bridge has no private-input field.
4. Review the endpoint pointing at `http://127.0.0.1:47200`. The following public URL is a syntax example only. Replace it with your own before any deployment or network verification.
5. Check the existing service first. **Do not start a second ngrok process while a service is running.** MSIX and standalone paths may differ. Only for a new, approved standalone service, review `ngrok service install --config` and `ngrok service start` with the right private config and Windows identity.
6. Keep Flock on loopback. Use the exact external HTTPS origin in its local federation settings, preserve Host, and compare local and tunnel health using `verify-https`. If the tunnel returns 403, check the configured external URL before retesting.
7. Preview the CloudPull plan. Request a new identity privately with only `cloud:inbox` and `cloud:reply`, one approved caller and one opted-in test room. The review file cannot itself enroll a peer.
8. For port conflicts, auth errors, MSIX paths, firewall checks, service recovery and manual steps, follow the [complete guide](docs/ngrok-guide.md).

```powershell
$publicOrigin = 'https://your-assigned-name.ngrok-free.app'
.\scripts\flock-bridge.cmd ngrok-wizard --url $publicOrigin --dry-run
.\scripts\flock-bridge.cmd cloud-bundle --url $publicOrigin --dry-run
```

After replacing the example with the assigned origin, `ngrok-wizard --write --url $publicOrigin` can create `state/plans/ngrok-endpoint.yml` and `state/plans/cloud-peer.review.json`. Existing files are never overwritten. Public checks require an explicit `verify-https` or `--check-https`. No command changes the live daemon.

## Project map

| Location | Responsibility |
| --- | --- |
| `src/core/` | Registry, lifecycle, process isolation, protocols, health, MCP and Flock helpers |
| `src/adapters/{omp,pi,hermes}/` | Independent agent detection and supported transports |
| `src/ngrok/` | Endpoint policy, native validation, service plan, HTTPS checks, wizard and CloudPull template |
| `src/config/` and `config/` | Strict schema, switches and review templates |
| `src/state/` and `state/` | Sanitized runtime data, [development checkpoint](state/dev-checkpoint.json), plans and disposable workspace |
| `src/cli/`, `scripts/` and `tests/` | CLI, Windows entry points, verification and automated tests |

## Verify and roll back

Use `.\scripts\test.ps1` for the local suite. With all five modules enabled, `node.exe scripts/verify.mjs` runs the suite, CLI, local MCP and real smoke probes. Add `--record` only to refresh the project-owned report and checkpoint. It returns exit 2 if doctor, health or smoke reports a blocked check. See [inventory](docs/inventory.md), [verification report](docs/verification-report.md) and [architecture](docs/architecture.md).

Use `.\scripts\flock-bridge.cmd rollback-plan` first. Disable a module or move the local configuration aside to return to template defaults. To retire the bridge, disconnect only a manually added bridge server and remove only project-owned artifacts after review. Preserve existing ngrok services, Tern processes, Flock configuration and unrelated files. Follow [limitations and rollback](docs/known-limitations-and-rollback.md).
