# Verification report

Captured 2026-12-27T19:44:06.466Z with Node v24.19.0 in `adapters/windows-agent-bridge/`. Run `node.exe scripts/verify.mjs --record` from that directory to refresh this report. The verification process uses no live account profile for agent calls and makes no public tunnel request.

## Automated tests

The suite uses built-in Node tests. Synthetic JSON and RPC fixtures exercise success, failures and cancellation. The HTTPS tests inject transport results. Neither is counted as a live model or public HTTPS success.

```text
node.exe --test --test-reporter=tap tests/agents.test.mjs tests/artifacts.test.mjs tests/cli-mcp.test.mjs tests/config.test.mjs tests/ngrok.test.mjs tests/transport.test.mjs
# tests 86
# suites 0
# pass 86
# fail 0
# cancelled 0
# skipped 0
# todo 0
# duration_ms 4152.1381
exit 0
```

## Live command results

| Command | Exit |
| --- | ---: |
| `node.exe src/cli/index.mjs status --json` | 0 |
| `node.exe src/cli/index.mjs doctor --json` | 2 |
| `node.exe src/cli/index.mjs health --json` | 0 |
| `node.exe src/cli/index.mjs ngrok-wizard --dry-run --url https://flock-bridge-check.ngrok-free.app --json` | 0 |
| `node.exe src/cli/index.mjs cloud-bundle --dry-run --url https://flock-bridge-check.ngrok-free.app --json` | 0 |
| `node.exe src/cli/index.mjs rollback-plan --json` | 0 |
| `node.exe src/cli/index.mjs smoke --json` | 2 |

An inventory can succeed while modules are unavailable. Exit 2 on doctor or smoke preserves incomplete or blocked results. The CLI reports only selected metadata and fixed error categories. The following are the exact structured health and smoke outputs. Raw third-party stderr, API bodies, session data and configuration files are excluded.

### Loopback health

```json
{
  "operation": "health",
  "modules": [
    {
      "id": "flock",
      "url": "http://127.0.0.1:47200",
      "pids": [
        39992
      ],
      "listeners": [
        {
          "address": "127.0.0.1",
          "pid": 39992
        }
      ],
      "loopbackOnly": true,
      "cliVersion": "0.3.6",
      "http": 200,
      "status": "healthy",
      "health": {
        "ok": true,
        "version": "0.3.6",
        "pid": 39992,
        "paused": false
      }
    }
  ]
}
```

### Module smoke

```json
{
  "operation": "smoke",
  "modules": [
    {
      "id": "flock",
      "url": "http://127.0.0.1:47200",
      "pids": [
        39992
      ],
      "listeners": [
        {
          "address": "127.0.0.1",
          "pid": 39992
        }
      ],
      "loopbackOnly": true,
      "cliVersion": "0.3.6",
      "http": 200,
      "status": "healthy",
      "health": {
        "ok": true,
        "version": "0.3.6",
        "pid": 39992,
        "paused": false
      },
      "version": "0.3.6",
      "healthProbe": {
        "result": "passed"
      }
    },
    {
      "id": "omp",
      "version": "19.8.15",
      "pids": [
        52996,
        63440,
        63412,
        54480
      ],
      "compatible": true,
      "canResume": true,
      "canAcp": true,
      "mode": "json",
      "status": "blocked",
      "acp": {
        "result": "passed",
        "protocolVersion": 1
      },
      "rpc": {
        "result": "blocked",
        "reason": "NO_MODEL",
        "exitCode": 1,
        "diagnostic": "No default model"
      },
      "prompt": {
        "result": "blocked",
        "reason": "NO_MODEL",
        "exitCode": 1,
        "diagnostic": "No default model"
      },
      "reason": "NO_MODEL"
    },
    {
      "id": "pi",
      "pids": [],
      "shim": false,
      "profile": true,
      "sessions": false,
      "ompPackageDir": true,
      "ompManifest": false,
      "piManifest": false,
      "herdrPids": [
        32960
      ],
      "status": "blocked",
      "reason": "INTERFACE_UNVERIFIED",
      "standalone": false,
      "detection": {
        "result": "blocked"
      },
      "prompt": {
        "result": "skipped",
        "reason": "INTERFACE_UNVERIFIED"
      }
    },
    {
      "id": "hermes",
      "status": "not_installed",
      "reason": "NOT_INSTALLED",
      "command": false,
      "pids": [],
      "service": false,
      "markers": [],
      "locationsChecked": 12,
      "transport": null,
      "detection": {
        "result": "not_installed"
      },
      "prompt": {
        "result": "skipped",
        "reason": "NOT_INSTALLED"
      }
    },
    {
      "id": "ngrok",
      "service": {
        "state": "Running",
        "startMode": "Auto",
        "pid": 49316
      },
      "pids": [
        49316
      ],
      "listeners": [],
      "cli": true,
      "msix": true,
      "version": "3.39.11-msix-stable",
      "status": "degraded",
      "api": {
        "result": "blocked",
        "reason": "ECONNREFUSED",
        "http": null
      },
      "reason": "ECONNREFUSED",
      "configCheck": {
        "result": "valid",
        "exitCode": 0
      }
    }
  ]
}
```

The OMP test starts the installed executable with separate empty profiles for ACP initialize, RPC get_state and the print task. The task requests exactly `FLOCK_BRIDGE_OK` with no tools. A handshake alone cannot pass the prompt. Pi requires a distinct executable and confinement flags. Hermes only performs metadata checks. No response from either agent is invented.

### Local MCP integration

The verifier sent initialize, notifications/initialized, tools/list and tools/call to the real stdio server. This is a local transport check with no registration in Flock. The response summary follows.

```json
{
  "exitCode": 0,
  "protocol": "2024-11-05",
  "tools": [
    "flock_bridge_health"
  ],
  "returned": [
    {
      "id": "flock",
      "status": "healthy"
    },
    {
      "id": "omp",
      "status": "available"
    },
    {
      "id": "pi",
      "status": "blocked"
    },
    {
      "id": "hermes",
      "status": "not_installed"
    },
    {
      "id": "ngrok",
      "status": "degraded"
    }
  ]
}
```

### ngrok and CloudPull

The config check below uses a disposable v3 YAML file when the ngrok CLI is available. The syntax-only hostname `https://flock-bridge-check.ngrok-free.app` was never contacted and is not an assignment. The plan summary follows.

```json
{
  "configCheck": {
    "status": "valid",
    "exitCode": 0,
    "check": "ngrok config check --config",
    "isolated": true
  },
  "serviceDecision": "preserve_running_service",
  "changesSystem": false,
  "https": "not_checked",
  "cloudPeer": {
    "deployable": false,
    "scopes": [
      "cloud:inbox",
      "cloud:reply"
    ]
  }
}
```

The generic deny policy also received `status: valid` from the ngrok traffic policy validator during development. Neither a running Windows service nor successful syntax validation establishes public connectivity.

## Original verification host

The original Windows 11 host ran Node v24.19.0 and Flock 0.3.6. Hermes was not installed and was not downloaded (`NOT_INSTALLED`). Its module provides read-only detection and the adapter interface only. See the [inventory](inventory.md) for scope.

The following checks were recorded separately during development and are not repeated by the verifier.

- `flock peers` with an empty private configuration returned HTTP 401 and exited 1. No authenticated peer access was attempted.
- The .cmd and PowerShell wrappers disabled and re-enabled the Hermes module. Status returned `disabled` in between. The temporary local file matched the original template after restoration and was removed.
- Interactive preview accepted the test URL and stopped at the private storage gate on Q. No account value was entered.
- A workspace-only write produced the exact endpoint and CloudPull review files. A duplicate write returned `ALREADY_EXISTS`. Only these known test files were removed after exact comparisons.
- Public HTTPS, CloudPull enrollment, room delivery, account setup, provider-backed tasks and service changes remain outside the passing claims. See [limitations and rollback](known-limitations-and-rollback.md).
