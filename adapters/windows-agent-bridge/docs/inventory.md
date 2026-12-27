# Read-only inventory

Observed on 2026-12-28, starting at 02:18 China Standard Time (2026-12-27 18:18 UTC). The original verification host ran Windows 11, Node `v24.19.0`, Windows PowerShell `5.1.26100.10248` and Flock `0.3.6`. Install paths below are redacted host observations. To repeat the bridge checks, use `adapters/windows-agent-bridge/` in your checkout.

## Scope of observation

I used application lookup, a projection of process names, IDs and executable paths, Windows service state, Appx package metadata, uninstall display names, specific directory and file existence checks, TCP listeners, CLI help and unauthenticated health probes. I did not inspect process arguments, live terminals, message histories, process memory, app identities, authentication files or any private configuration content. The install paths and launch working directories below are distinct. The current directories of pre-existing processes were not captured. Live probes used a fresh child environment and worked under `state\scratch`. No existing agent session was opened, resumed, stopped or supplied as context.

| Observed process | PID(s) | Executable path or observation |
| --- | --- | --- |
| omp.exe | 52996 | `%LOCALAPPDATA%\Tern\omp\bin\omp.exe` |
| omp.exe | 63440, 63412, 54480 | `<drive>:\CData-<user>\Agents\Tern-omp\bin\omp.exe` |
| tern.exe | 28700, 50740, 60104 | `<drive>:\Tern\tern.exe`, installed display version 0.9.23 |
| herdr-core.exe | 32960 | `%LOCALAPPDATA%\Programs\herdr-core\herdr-core.exe` |
| flock.exe | 39992 | `<flock-install>\flock.exe` |
| ngrok.exe | 49316 | Running Windows service `ngrok`, start mode Auto. Windows did not return this process's executable path. |
| pi.exe, Hermes* | none matched | No dedicated process in the name and path snapshot |

`Get-NetTCPConnection -State Listen` returned the following relevant rows. The roles of secondary ports were not inferred. No requests were made to them.

```text
LocalAddress LocalPort OwningProcess
127.0.0.1        47200         39992
127.0.0.1        14315         39992
127.0.0.1         5966         63440
```

No listener was found at 4040, 8642, 11434 or 1234. At 02:53 China Standard Time a second check also found no listener on 8080 or 9931. No running Ollama, llama-server or LM Studio process was matched. `%USERPROFILE%\.lmstudio\bin\lms.exe` is present. Its presence alone does not establish model availability. The [OMP 19.8.15 provider guide](https://github.com/can1357/oh-my-pi/blob/v19.8.15/docs/providers.md) describes automatic loopback discovery of Ollama, llama.cpp and LM Studio.

## OMP and Pi

`Get-Command omp -All` resolved a PowerShell function and two applications. The function was neither read nor invoked. `%LOCALAPPDATA%\Tern\omp` is a junction to `<drive>:\CData-<user>\Agents\Tern-omp`. Both paths report a 390257408-byte executable. CLI results from separate child profiles were

```text
%LOCALAPPDATA%\Tern\omp\bin\omp.exe --version  -> omp/19.8.15
%APPDATA%\npm\omp.exe --version                -> omp/19.0.0
herdr-core.exe --version                       -> hc 0.1.23
```

The Tern binary's help lists `--mode` text/json/rpc/acp/rpc-ui, `-p`, `--cwd`, `--session-dir`, `--session-id`, `--resume` (ID prefix or path), `--no-session`, `--untrusted-project`, `--no-tools`, `--offline`, `--no-extensions`, `--no-skills`, `--no-context-files`, `--no-rules`, `--no-title`, `--no-ui`, `--no-lsp`, `--no-pty` and `--approval-mode always-ask`. `omp acp --help` identifies an ACP server over stdio. The npm binary's top-level help lists text/json/rpc/rpc-ui modes and a separate `acp` subcommand. Older binaries must pass the isolation flag checks before any task. There is no inferred HTTP API on the running OMP port.

OMP documents `PI_CODING_AGENT_DIR`, default `~/.omp/agent`, and JSONL session files below `sessions`. I observed 11 session directories by count only. `config.yml`, `models.yml`, `mcp.json`, `RULES.md`, `agent.db`, `models.db`, `transcripts.db`, `extensions` and `skills` exist. No file contents were read. In the clean scratch profile, print and RPC both exited 1 with the diagnostic fragment `No default model` (`NO_MODEL`) and zero stdout. A separate `--mode acp` initialize request returned JSON-RPC 2.0, protocol version 1 and an agent capabilities object. No ACP task was submitted. The probes never fell back to the live provider configuration.

There was no `pi` command in PATH, local bin, npm shim or WindowsApps. `%APPDATA%\npm\node_modules\@oh-my-pi\pi-coding-agent` exists with nested `node_modules`, but its `package.json` is absent. The usual npm `@mariozechner` and `@earendil-works` package entry points were absent. An empty package shell is insufficient to run Pi. `~/.pi/agent` contains `models-store.json`, `extensions/alma-live.ts` and `skills`. Its `sessions` directory was absent. Neither that profile nor the native modules embedded in OMP establish a separate Pi CLI. `hc --help` describes persistent terminals, `connect` over stdio and `schema`. No terminal was queried or attached. The Pi adapter reports `INTERFACE_UNVERIFIED`.

## Hermes

`Get-Command hermes,hermes*` found no application. Process/service name checks, Appx and uninstall display names had no Hermes match. Six python.exe entries had no matching executable path. The following installation indicators were absent.

- `~/.hermes`, `~/.config/hermes`, `~/.local/share/hermes` and `~/hermes-agent`
- `~/.local/bin/hermes` and `~/.local/bin/hermes.exe`
- `~/.local/share/uv/tools/hermes-agent` and `~/.local/share/pipx/venvs/hermes-agent`
- `%LOCALAPPDATA%\Programs\Hermes`, `%APPDATA%\Hermes`, `%ProgramFiles%\Hermes` and `%LOCALAPPDATA%\Microsoft\WindowsApps\hermes.exe`
- Hermes script and package indicators in `%APPDATA%\Python\Python314` and `%LOCALAPPDATA%\Python\pythoncore-3.14-64`

The adapter reported `NOT_INSTALLED`. Hermes was not installed and was not downloaded. The module provides only read-only detection and the adapter interface. No version, session store, HTTP endpoint, MCP, RPC or ACP connection is verified. This bounded search cannot rule out every private environment or renamed process. No Hermes binary, installer, package manager or downloader ran.

## Flock 0.3.6

`flock.exe --version` returned `flock 0.3.6`. Help for the root, `peers`, `mcp`, `federation`, `apply`, `daemon`, `cloud-bridge` and `rooms cloud-opt-in` was inspected. With an empty private `FLOCK_HOME` and explicit loopback URL, `flock peers` returned HTTP 401 and exit 1 with no stdout. Bare `flock mcp` and `flock federation` each printed usage and exited 2. The real peer list and federation status were not fetched with credentials. `~/.config/flock/peers.toml` exists and was left untouched.

- The daemon advertises HTTP, WebSocket and MCP. The official [0.3.6 hub router](https://github.com/CC19990113/flock/blob/v0.3.6/crates/flock-hub/src/lib.rs) defines `GET /healthz`, `/api/v1/peers`, `/mcp` and the inbound federation routes. Initial `HEAD /health` and `HEAD /healthz` probes yielded 401. Passive `GET /healthz` with `x-flock-passive: 1` returned 200 and the safe fields `{"ok":true,"version":"0.3.6","pid":39992,"paused":false}`. A successful GET establishes liveness only.
- `<flock-install>\adapters\antigravity-flock` contains plugin and MCP configuration, hooks, rules, skills and `scripts/flock-{hook,mcp-bridge}.mjs`. The installed bridge references `127.0.0.1:47200/mcp`. `adapters\dsh-plugin-flock` is package `dsh-plugin-flock` 0.3.6 with `lib/host.js`, `ws-client.js`, `services.js` and `tools.js`. Script identifiers include `/ws/adapter/dsh`, `flock_roster`, `flock_send` and `flock_wait_inbox`.
- `apply --help` supports several targets, including antigravity and dsh-desktop. OMP, Pi and Hermes have no native target in this build. `mcp` offers list, scan, adopt, rollback, toggle, refresh, call and source management. No scan, adoption, apply or tool call ran.
- `federation` offers status, enable/disable, config, identity management, hubs, pairing and discovery. `config --help` offers loopback, external URL, allowed hosts, workspace projection and remote command controls. `cloud-bridge` names gptbots and grok. The [official CloudPull flow](https://github.com/CC19990113/flock/blob/v0.3.6/docs/cloud-bridge.md) supports host-initiated inbox/reply with a limited two-scope grant. [Peer types](https://github.com/CC19990113/flock/blob/v0.3.6/crates/flock-core/src/types.rs) distinguish local, remote and cloud_pull endpoints. No arbitrary subprocess peer type is assumed. No daemon mutation was tested.

## ngrok

The application alias `%LOCALAPPDATA%\Microsoft\WindowsApps\ngrok.exe` returned `ngrok version 3.39.11-msix-stable`. Appx reports `ngrok.ngrok` version `3.39.11.0`, family `ngrok.ngrok_1g87z0zv29zzc`. An automatic service was running. That does not identify which executable or configuration the service uses. `HEAD http://127.0.0.1:4040/api/tunnels` failed with `ECONNREFUSED`. No public domain was inferred, contacted or claimed.

`ngrok config check --help` points at the effective LocalAppData directory. Existence checks were negative for `%LOCALAPPDATA%\ngrok\ngrok.yml`, `%LOCALAPPDATA%\Packages\ngrok.ngrok_1g87z0zv29zzc\LocalCache\Local\ngrok\ngrok.yml`, `%ProgramData%\ngrok\ngrok.yml`, `~/.ngrok2/ngrok.yml` and `~/.config/ngrok/ngrok.yml`. An explicit service path or a different Windows account can differ. No configuration was opened. `ngrok service --help` documents `install --config`, `start`, `stop`, `restart` and `uninstall`, with service behavior equivalent to `start --all`. The [local Agent API](https://ngrok.com/docs/gateway/agent/api) can move or be disabled. A refused connection on 4040 does not prove absence of a tunnel.
