# Architecture and operating boundaries

Paths below are relative to `adapters/windows-agent-bridge/`. The bridge runs as short-lived Node.js processes. It owns no network listener, Windows service or background scheduler. Existing Flock, OMP and ngrok processes remain independently managed. The only network actions in the bridge code are local status GETs and an explicitly requested HTTPS health GET.

```text
Windows wrappers / Node CLI                  Optional Flock MCP gateway
           |                                        |
           |                                 stdio JSON-RPC
           +---------------+------------------------+
                           |
               Config validation and registry
                           |
              Restricted Windows metadata
                           |
        +----------+-------+--------+------------+
        |          |       |        |            |
      Flock       OMP     Pi      Hermes       ngrok
    GET health    JSON   native   metadata    API status
    owner check   RPC    checks   only        v3 config check
                  ACP                        service and peer plans
        |          |       |        |            |
        +----------+-------+--------+------------+
                           |
                Sanitized runtime snapshot
```

## Configuration and dependency boundaries

`src/config/schema.mjs` defines the exact shape and required security values. `src/config/index.mjs` loads the template or a complete local configuration, checks duplicate keys and applies atomic switch edits. No arbitrary executable paths, shell commands, workspace roots, provider secrets or configurable privilege grants are accepted. The ngrok URL may be null or a validated origin. Edits to a disabled module are still validated.

`buildRegistry` in `src/core/app.mjs` validates configuration before inspecting applications. It passes only enabled IDs to `scripts/inspect.ps1`. Disabled modules are excluded from construction. A requested disabled module returns a structured status with no application call. Each instance has one metadata snapshot. Rerun the CLI to refresh an inventory. The MCP server reads configuration again on each tool request.

- Agent modules have no dependency on ngrok. They can be inspected while Flock is disabled.
- Flock local health works independently. Endpoint generation and verification require the Flock and ngrok modules to be enabled.
- The standalone bundle operation only renders the proposed identity and deployment review. It never calls Flock.
- Registration is explicit and manual. No peer file, harness installation, upstream service or shared tool library is modified.

## Agent API

`AgentAdapter` defines the following public contract. `Registry.register` checks all methods for agent modules and a smaller discovery/status contract for infrastructure modules.

| Method | Contract |
| --- | --- |
| `discover()` / `healthCheck()` | Check actual executable support or bounded installation indicators. CLI availability does not establish model readiness. |
| `getStatus()` | Return a copy of status, capabilities and safe metadata. |
| `start()` | Require a compatible interface. Create a fresh working directory, home and local correlation ID. No existing process is attached. |
| `getSessionId()` | Return this adapter's UUID while started, otherwise null. Ephemeral tasks do not claim a durable provider session. |
| `sendTask(text, options)` | Accept one bounded plain-text task. Return a ticket. A second unconsumed task is rejected. |
| `receiveReply(ticket)` | Resolve the corresponding reply once, or throw a structured error. Arbitrary stderr, tool messages and model reasoning are excluded. |
| `handleError(error)` | Map untrusted errors to a fixed diagnostic category. |
| `stop()` | Cancel only a child created by this adapter, wait for closure, clean its private directory and clear the local session. |
| `reconnect()` | Stop and start in a new scratch profile. No live-session reconnect is attempted. |

For direct use in a trusted local Node module, the following sample illustrates ownership and cleanup. Use only an approved non-sensitive prompt. The observed machine reports `NO_MODEL` at the reply stage.

```js
import { loadConfig } from './src/config/index.mjs';
import { buildRegistry } from './src/core/app.mjs';
import { safeError } from './src/core/errors.mjs';

const registry = await buildRegistry(loadConfig(), ['omp']);
try {
  const agent = registry.get('omp');
  await agent.start();
  const ticket = await agent.sendTask('Reply exactly FLOCK_BRIDGE_OK.');
  const reply = await agent.receiveReply(ticket);
  console.log({ matched: reply.text === 'FLOCK_BRIDGE_OK' });
} catch (error) {
  console.error(safeError(error).code);
} finally {
  await registry.stop();
}
```

The default is `session: 'ephemeral'`. For an OMP binary advertising all three session flags, `{session: 'new'}` creates a private UUID session. After a successful first reply, `{session: 'resume'}` can reuse it on that same started adapter. The session directory is the fresh scratch folder. No external ID or path is accepted. Stop and reconnect discard it. MCP tasks are always ephemeral.

## Process and protocol handling

`src/core/child.mjs` uses direct absolute .exe paths, `shell: false`, a new allowlisted environment, bounded execution time and an output limit. Child HOME, USERPROFILE, AppData, temporary storage, Flock home and agent directories point into the per-run sandbox. The metadata scanner alone gets known user path roots and filtered application search directories. It does not collect shell definitions, command lines, account fields or configuration contents. Process discovery uses the real Windows CIM and service APIs.

The work profile limits ordinary application discovery. It is not an OS sandbox. Run only trusted installed binaries. The CLI wrapper rejects file references, leading commands, suspicious private-data labels, control sequences and excessive size. These checks cannot classify every confidential string. Never send sensitive material. Tool permissions are not bypassed.

### OMP

The preferred executable is Tern's installed `omp.exe`. A supported candidate must advertise print, JSON, RPC and the confinement options. The executable's own process environment is independent of the live Tern agent. The default task invocation is equivalent to the following, with Node passing the prompt on stdin and a workspace-generated path.

```text
omp.exe --mode json --no-tools --no-skills --no-extensions --no-context-files -p
        --offline --no-pty --no-rules --no-lsp --no-title --untrusted-project
        --approval-mode always-ask --cwd <private-work> --max-time 29 --no-session
```

`--offline` limits auxiliary activity. It is not a firewall. No existing account credentials are supplied. OMP can discover supported local model servers independently. The [versioned provider guide](https://github.com/can1357/oh-my-pi/blob/v19.8.15/docs/providers.md) describes those engines. No local engine was started as part of this work.

`src/core/protocol.mjs` accepts only assistant text in completed JSON events. RPC starts with a correlated `get_state` and submits a single prompt after the reply. The client waits for successful acknowledgment, a yielded agent reply, the matching `prompt_result` and session settlement. Failed provider turns, aborted requests, incomplete events and oversized output are errors. The protocol targets the [OMP 19.8.15 RPC contract](https://github.com/can1357/oh-my-pi/blob/v19.8.15/docs/rpc.md). The ACP check sends only an initialize request to a separate stdio child. It records protocol version 1 and the presence of capabilities, then closes only that child.

### Pi and Hermes

Pi distinguishes a real native `pi.exe` from shims, old npm directories, `~/.pi/agent`, the OMP bundle and persistent herdr terminals. It uses JSON print mode only after validating the required confinement switches. An installation offering only a script or a different CLI fails closed with the observed evidence.

The Hermes module checks named process and service indicators, application lookup, fixed directories and conventional Python locations. It never launches Hermes, queries unknown network services, downloads software or performs installation. A marker yields `INTERFACE_UNVERIFIED` and no marker yields `NOT_INSTALLED`. Both block task execution.

## Flock integration through local MCP

Flock's native [0.3.6 gateway](https://github.com/CC19990113/flock/blob/v0.3.6/crates/flock-hub/src/mcp_hub.rs) uses MCP `2024-11-05`. [The server template](../config/flock-mcp.template.json) follows its [managed stdio fields](https://github.com/CC19990113/flock/blob/v0.3.6/crates/flock-assets/src/types.rs). The template describes a single server. In a private copy, replace both `<ADAPTER_ROOT>` placeholders with the absolute adapter directory, escaping backslashes for JSON. Resolve `node` from a trusted `PATH`. The stdio server implements [initialization](https://modelcontextprotocol.io/specification/2024-11-05/basic/lifecycle), ping, [tools/list and tools/call](https://modelcontextprotocol.io/specification/2024-11-05/server/tools). It has a 16 KiB line limit, serial request handling and no extra stdout.

1. Run `node.exe scripts/verify.mjs` for a real local stdio exchange without registration.
2. If later approved, add one new stdio server manually in Flock's local managed MCP interface using the template's command, argument and working directory. Do not run global adoption or replace a library file. Confirm there is no ID collision.
3. Start with the health-only tool `flock_bridge_health` and no enabled peers. Assign one reviewed existing local caller only after testing. Administrative contexts without a peer ID may bypass peer filtering in this Flock version. Retain the health-only server unless task access is separately approved.
4. For one reviewed agent, a separate proposed server may append the two arguments `--allow-task` and `omp` or `pi`. That exposes a single named tool, for example `flock_bridge_omp`, accepting exactly `{"text":"Reply with a short greeting."}`. No command, provider, working directory, session selector, file or arbitrary environment input is allowed. The server reloads the bridge switch before each call. Never enable generic task access for an untrusted caller.
5. The installed Flock build has no native OMP, Pi or Hermes peer target. MCP tool access does not create a native roster entry or automatic bidirectional room delivery. CloudPull onboarding is a separate, manually approved path.

## ngrok, state and failure behavior

`src/ngrok/` owns endpoint rendering, strict equality validation, disposable native validation, service planning, explicit HTTPS verification and review-only CloudPull plans. The endpoint forwards only four method/path combinations. No Flock command in a plan is executed. See [ngrok guide](ngrok-guide.md).

`src/core/workspace.mjs` derives its root from the module location. It requires a real, non-reparse directory below a local Windows drive root and checks for both `src/core/workspace.mjs` and `config/flock-bridge.template.json`. UNC paths and drive roots are rejected. It refuses path traversal, links, device names, data streams and multiply linked files. State updates use same-directory temporary files and rename. Review documents use create-if-absent publication on NTFS. A runtime snapshot keeps only fixed outcomes, versions, counts and bounded metadata. The [development checkpoint](../state/dev-checkpoint.json) also records timestamped discovery, safe exit evidence and verification totals. No task transcript is stored by the bridge. Temporary child artifacts are deleted after closure. See [limitations](known-limitations-and-rollback.md) for interrupted runs.
